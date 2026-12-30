//! Selector parsing and matching (Selectors Level 3 subset, plus `:not()`,
//! `:is()`/`:where()`, `:nth-child()` and attribute operators).

use super::tokenizer::Token;
use std::sync::Arc;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::marker::PhantomData;
use rabbithole_dom::{Document, NodeData, NodeId};

#[derive(Debug, Clone, PartialEq)]
pub enum AttrOp {
    Exists,
    Equals,
    Includes,   // ~=
    /// Selectors 5 `.foo-*`. Match a dash-delimited prefix of a class
    /// token. Reuse attribute dependencies for class changes.
    ClassPrefix,
    DashMatch,  // |=
    Prefix,     // ^=
    Suffix,     // $=
    Substring,  // *=
}

#[derive(Debug, Clone, PartialEq)]
pub struct AttrSelector {
    pub any_namespace: bool,
    pub namespace: Option<Arc<str>>,
    /// The attribute name, ASCII-lowercased (what an HTML element in an HTML
    /// document is matched with).
    pub name: String,
    /// The name as written when it has uppercase letters: any other element
    /// (SVG, XML documents) is matched case-sensitively with it.
    pub exact_name: Option<Box<str>>,
    pub op: AttrOp,
    pub value: String,
    pub case_insensitive: bool,
    /// No `i`/`s` flag and an attribute whose value HTML compares without
    /// ASCII case on HTML elements in HTML documents (HTML "case-sensitivity
    /// of selectors").
    pub html_case_insensitive: bool,
}

/// Attributes whose values selectors match ASCII case-insensitively on
/// HTML elements in HTML documents.
const HTML_CASE_INSENSITIVE_ATTRS: &[&str] = &[
    "accept", "accept-charset", "align", "alink", "axis", "bgcolor", "charset", "checked", "clear", "codetype",
    "color", "compact", "declare", "defer", "dir", "direction", "disabled", "enctype", "face", "frame",
    "hreflang", "http-equiv", "lang", "language", "link", "media", "method", "multiple", "nohref", "noresize",
    "noshade", "nowrap", "readonly", "rel", "rev", "rules", "scope", "scrolling", "selected", "shape",
    "target", "text", "type", "valign", "valuetype", "vlink",
];

#[derive(Debug, Clone, PartialEq)]
pub enum Pseudo {
    Root,
    FirstChild,
    LastChild,
    OnlyChild,
    FirstOfType,
    LastOfType,
    OnlyOfType,
    Empty,
    Link,
    AnyLink,
    NthChild(i32, i32),
    NthLastChild(i32, i32),
    NthChildOf(i32, i32, Vec<Selector>),
    NthLastChildOf(i32, i32, Vec<Selector>),
    NthOfType(i32, i32),
    Not(Vec<Selector>),
    Is(Vec<Selector>),
    /// Shared nesting parent: avoid exponential expansion of repeated `&`.
    Nesting(Arc<Vec<Selector>>),
    Where(Vec<Selector>),
    NthLastOfType(i32, i32),
    /// `:has(> a, b)` relative selectors.
    Has(Vec<(Combinator, Selector)>),
    /// `:lang()` language ranges (lower case; extended filtering).
    Lang(Vec<String>),
    /// `:dir(rtl)` (true) / `:dir(ltr)`.
    Dir(bool),
    /// `:heading` (empty: any level) / `:heading(levels)`: the HTML h1–h6
    /// elements (Selectors 5).
    Heading(Vec<i32>),
    Enabled,
    Disabled,
    Checked,
    /// Form-control states (HTML "Selectors" section).
    Indeterminate,
    PlaceholderShown,
    Required,
    Optional,
    ReadOnly,
    ReadWrite,
    Valid,
    Invalid,
    /// `:user-valid` / `:user-invalid`: `:valid` / `:invalid` controls
    /// whose user validity is set (the user interacted with them or tried
    /// to submit their form).
    UserValid,
    UserInvalid,
    /// `:state(<ident>)`: a custom state of a custom element.
    State(String),
    InRange,
    OutOfRange,
    Default,
    /// `:open` (open `<details>` / `<dialog>`).
    Open,
    /// A modal dialog in the top layer.
    Modal,
    /// `:active-view-transition`: the root element while a view transition is active.
    ActiveViewTransition,
    /// `:active-view-transition-type(a, b)`: the root element while an active
    /// view transition has one of these types (`*` is not allowed).
    ActiveViewTransitionType(Vec<String>),
    PopoverOpen,
    Fullscreen,
    /// `:fullscreen`, `:autofill`, ... states
    /// we are never in, but which are valid selectors.
    NeverState,
    /// `:target-current`, `:target-before` or `:target-after` (a
    /// `carousel_state` bit): the states of a scroll marker (CSS Overflow 5
    /// §3.4), matched against `MatchState::scroll_markers`.
    ScrollMarker(u16),
    /// `:scope` outside scoped contexts is `:root`.
    Scope,
    /// Dynamic states; matched against `MatchState` (never when unset).
    Hover,
    Active,
    /// `:focus`: the focused element only.
    Focus,
    /// `:focus-visible`: the focused element when the focus should be
    /// indicated (keyboard focus, text-entry controls).
    FocusVisible,
    /// `:focus-within`: the focused element and its ancestors.
    FocusWithin,
    Visited,
    Target,
    /// `:host` / `:host(<compound>)`: matches a shadow host (from rules of
    /// its shadow tree). An empty list is the bare `:host`.
    Host(Vec<Selector>),
    /// `:host-context(<compound>)`: a shadow host with a (shadow-including)
    /// inclusive ancestor matching the argument.
    HostContext(Vec<Selector>),
    /// `::slotted(<compound>)` on the compound that selects the slot. The
    /// cascade matches these rules against slotted elements; ordinary
    /// matching never matches them.
    Slotted(Vec<Selector>),
    /// `::part(<ident>+)` on the compound that selects the shadow host. The
    /// cascade matches these rules against elements of the host's shadow
    /// tree whose `part` attribute holds every name.
    Part(Vec<String>),
    /// `:defined` (custom elements once upgraded; every other element).
    Defined,
    /// Something we never match (unknown pseudo-classes/elements).
    Never,
}

/// Result of parsing one `:`/`::` suffix.
enum PseudoParse {
    Class(Pseudo),
    Element(PseudoElement),
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Compound {
    /// A required namespace URI. The empty URI selects unnamespaced elements.
    pub namespace: Option<Arc<str>>,
    pub tag: Option<Arc<str>>,
    pub id: Option<Box<str>>,
    pub classes: Box<[Arc<str>]>,
    pub attrs: Box<[AttrSelector]>,
    pub pseudos: Box<[Pseudo]>,
    /// Set while parsing when a pseudo-element follows this compound; moved
    /// to `Selector::pseudo_element` (only valid on the last compound).
    pub pseudo_element: Option<PseudoElement>,
    /// Filter bits of `classes` (computed on first use; ignored by `==`).
    pub class_mask: ClassMask,
}

/// Lazily computed class filter bits of a compound (see
/// [`Compound::class_bits`]). Equal for any two compounds.
#[derive(Debug, Default)]
pub struct ClassMask(std::sync::atomic::AtomicU64);

impl Clone for ClassMask {
    fn clone(&self) -> Self {
        ClassMask(std::sync::atomic::AtomicU64::new(self.0.load(std::sync::atomic::Ordering::Relaxed)))
    }
}

impl PartialEq for ClassMask {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

rabbithole_tls::thread_local! {
    static INTERN: std::cell::RefCell<Option<std::collections::HashSet<Arc<str>>>> = const { std::cell::RefCell::new(None) };
}

/// While alive, class names and type names parsed on this thread are shared
/// between selectors (a page repeats a few thousand names tens of
/// thousands of times). Cleared when the outermost scope ends.
pub(crate) struct InternScope(bool);

impl InternScope {
    pub(crate) fn new() -> Self {
        INTERN.with(|i| {
            let mut i = i.borrow_mut();
            if i.is_some() {
                InternScope(false)
            } else {
                *i = Some(Default::default());
                InternScope(true)
            }
        })
    }
}

impl Drop for InternScope {
    fn drop(&mut self) {
        if self.0 {
            INTERN.with(|i| *i.borrow_mut() = None);
        }
    }
}

fn intern(s: &str) -> Arc<str> {
    INTERN.with(|i| match i.borrow_mut().as_mut() {
        Some(set) => match set.get(s) {
            Some(a) => a.clone(),
            None => {
                let a: Arc<str> = Arc::from(s);
                set.insert(a.clone());
                a
            }
        },
        None => Arc::from(s),
    })
}

impl Compound {
    /// The filter bits of the compound's classes (bit 63 marks them
    /// computed).
    fn class_bits(&self) -> u64 {
        use std::sync::atomic::Ordering::Relaxed;
        let m = self.class_mask.0.load(Relaxed);
        if m != 0 {
            return m;
        }
        let m = self.classes.iter().fold(CLASS_BITS_DONE, |bits, c| bits | class_bit(c));
        self.class_mask.0.store(m, Relaxed);
        m
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Combinator {
    Descendant,
    Child,
    NextSibling,
    SubsequentSibling,
}

/// [`SelectorParser::control`] values.
const CONTROL_ICON: u8 = 1;
const CONTROL_PICKER: u8 = 2;

/// Pseudo-elements a selector can target. `matches()` only checks the
/// element part; the cascade applies rules with a pseudo-element to that
/// pseudo-element's style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PseudoElement {
    Before,
    After,
    Marker,
    FirstLine,
    FirstLetter,
    Placeholder,
    Selection,
    Backdrop,
    /// `::-webkit-slider-thumb` / `::-moz-range-thumb`.
    SliderThumb,
    /// `::-webkit-progress-value` / `::-moz-progress-bar`.
    ProgressValue,
    /// `::file-selector-button` / `::-webkit-file-upload-button`.
    FileSelectorButton,
    /// `::highlight(name)` (CSS Custom Highlight API), by name atom (see
    /// [`highlight_atom`]).
    Highlight(u16),
    /// A view transition pseudo-element (`::view-transition` and its
    /// functional parts, CSS View Transitions 1 §3), by the atom of its
    /// [`VtPseudo`] description (see [`vt_atom`]).
    ViewTransition(u16),
    SpellingError,
    GrammarError,
    TargetText,
    /// Find-in-page matches (`::search-text`), a highlight pseudo-element.
    SearchText,
    /// Anonymous details summary box, with no author-facing selector.
    DetailsSummary,
    /// A CSS carousel pseudo-element (CSS Overflow 5 §3): `::scroll-marker`,
    /// `::scroll-marker-group`, `::scroll-button()`, `::column`.
    Carousel(CarouselPseudo),
}

/// Which carousel pseudo-element.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CarouselPart {
    /// `::scroll-marker-group`
    Group,
    /// `::scroll-marker`
    Marker,
    /// `::column`
    Column,
    /// `::column::scroll-marker`
    ColumnMarker,
    /// `::scroll-button(<direction> | *)`
    Button(ButtonDirection),
}

/// The argument of `::scroll-button()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ButtonDirection {
    Up,
    Down,
    Left,
    Right,
    BlockStart,
    BlockEnd,
    InlineStart,
    InlineEnd,
    Any,
}

impl ButtonDirection {
    pub fn parse(name: &str) -> Option<ButtonDirection> {
        use ButtonDirection::*;
        [("up", Up), ("down", Down), ("left", Left), ("right", Right), ("block-start", BlockStart), ("block-end", BlockEnd), ("inline-start", InlineStart), ("inline-end", InlineEnd), ("*", Any)]
            .into_iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, d)| d)
    }
}

/// The pseudo-classes a carousel pseudo-element selector asks for, as bits
/// of [`CarouselPseudo::states`].
pub mod carousel_state {
    pub const HOVER: u16 = 1;
    pub const ACTIVE: u16 = 2;
    pub const FOCUS: u16 = 4;
    pub const FOCUS_VISIBLE: u16 = 8;
    pub const FOCUS_WITHIN: u16 = 16;
    pub const DISABLED: u16 = 32;
    pub const ENABLED: u16 = 64;
    pub const TARGET_CURRENT: u16 = 128;
    pub const TARGET_BEFORE: u16 = 256;
    pub const TARGET_AFTER: u16 = 512;
}

/// A carousel pseudo-element selector: the part and the states it requires
/// of the pseudo-element (not of its originating element).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CarouselPseudo {
    pub part: CarouselPart,
    pub states: u16,
}

impl PseudoElement {
    const fn carousel(part: CarouselPart) -> PseudoElement {
        PseudoElement::Carousel(CarouselPseudo { part, states: 0 })
    }

    /// The carousel pseudo-element a `getComputedStyle` argument names.
    pub fn parse_carousel(text: &str) -> Option<PseudoElement> {
        let text = text.trim();
        if !text.starts_with("::") {
            return None;
        }
        let tokens = crate::Tokenizer::tokenize(text);
        let mut list = SelectorParser::new(&tokens).parse_list_strict()?;
        let sel = (list.len() == 1).then(|| list.remove(0))?;
        let plain = sel.compounds.len() == 1 && sel.compounds[0].tag.is_none() && sel.compounds[0].pseudos.is_empty();
        match sel.pseudo_element {
            // (`::scroll-button(*)` names no single box.)
            Some(e @ PseudoElement::Carousel(c)) if plain && c.states == 0 && c.part != CarouselPart::Button(ButtonDirection::Any) => Some(e),
            _ => None,
        }
    }
}

/// The kind of a view transition pseudo-element.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VtKind {
    /// `::view-transition`
    Root,
    /// `::view-transition-group(...)`
    Group,
    /// `::view-transition-image-pair(...)`
    ImagePair,
    /// `::view-transition-group-children(...)`
    Children,
    /// `::view-transition-old(...)`
    Old,
    /// `::view-transition-new(...)`
    New,
}

/// What a view transition pseudo-element selector names: the part, the
/// `view-transition-name` it selects (`None`: any, `*`), the
/// `view-transition-class`es the element must all have, and whether it has
/// to be an only child.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VtPseudo {
    pub kind: VtKind,
    pub name: Option<String>,
    pub classes: Vec<String>,
    pub only_child: bool,
}

static VT_PSEUDOS: std::sync::Mutex<Vec<VtPseudo>> = std::sync::Mutex::new(Vec::new());

/// The atom of a view transition pseudo-element description: equal
/// descriptions get equal atoms.
pub fn vt_atom(p: VtPseudo) -> u16 {
    let mut all = VT_PSEUDOS.lock().unwrap_or_else(|e| e.into_inner());
    match all.iter().position(|x| *x == p) {
        Some(i) => i as u16,
        None if all.len() >= u16::MAX as usize => u16::MAX,
        None => {
            all.push(p);
            (all.len() - 1) as u16
        }
    }
}

/// The description behind a [`PseudoElement::ViewTransition`] atom.
pub fn vt_pseudo_text(atom: u16) -> &'static str {
    static TEXTS: std::sync::Mutex<Vec<(u16, &'static str)>> = std::sync::Mutex::new(Vec::new());
    let mut texts = TEXTS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(t) = texts.iter().find(|t| t.0 == atom) {
        return t.1;
    }
    let d = vt_pseudo(atom);
    let part = match d.kind {
        VtKind::Root => "",
        VtKind::Group => "-group",
        VtKind::Children => "-group-children",
        VtKind::ImagePair => "-image-pair",
        VtKind::Old => "-old",
        VtKind::New => "-new",
    };
    let mut text = format!("::view-transition{part}");
    if d.kind != VtKind::Root {
        let name = d.name.as_deref().map_or_else(|| "*".into(), crate::media::escape_ident);
        text.push_str(&format!("({name})"));
    }
    // (Atoms are never freed, so neither are their texts.)
    let text: &'static str = Box::leak(text.into_boxed_str());
    texts.push((atom, text));
    text
}

/// The description behind a [`PseudoElement::ViewTransition`] atom.
pub fn vt_pseudo(atom: u16) -> VtPseudo {
    let all = VT_PSEUDOS.lock().unwrap_or_else(|e| e.into_inner());
    all.get(atom as usize).cloned().unwrap_or(VtPseudo { kind: VtKind::Root, name: None, classes: Vec::new(), only_child: false })
}

/// The view transition pseudo-element a `getComputedStyle` argument names
/// (`::view-transition-group(name)`, ...), as its [`PseudoElement`].
pub fn parse_view_transition_pseudo(text: &str) -> Option<PseudoElement> {
    let text = text.trim();
    if !text.starts_with("::view-transition") {
        return None;
    }
    let tokens = crate::Tokenizer::tokenize(text);
    // getComputedStyle() takes a named part: the `*` wildcard of selectors does
    // not parse there (CSSOM, "getComputedStyle" pseudo-element argument).
    let wildcard = tokens.windows(2).any(|w| matches!(&w[0], Token::Function(_)) && matches!(&w[1], Token::Delim('*')))
        || tokens.windows(3).any(|w| matches!(&w[0], Token::Function(_)) && matches!(&w[1], Token::Whitespace) && matches!(&w[2], Token::Delim('*')));
    if wildcard {
        return None;
    }
    let mut list = SelectorParser::new(&tokens).parse_list_strict()?;
    let sel = (list.len() == 1).then(|| list.remove(0))?;
    let plain = sel.compounds.len() == 1 && sel.compounds[0].tag.is_none() && sel.compounds[0].pseudos.is_empty();
    match sel.pseudo_element {
        Some(e @ PseudoElement::ViewTransition(_)) if plain => Some(e),
        _ => None,
    }
}

static HIGHLIGHT_NAMES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// The atom of a custom highlight name (`::highlight(name)`,
/// `CSS.highlights` keys): equal names get equal atoms.
pub fn highlight_atom(name: &str) -> u16 {
    let mut names = HIGHLIGHT_NAMES.lock().unwrap_or_else(|e| e.into_inner());
    match names.iter().position(|n| n == name) {
        Some(i) => i as u16,
        // (Past the table's capacity, names share the last atom.)
        None if names.len() >= u16::MAX as usize => u16::MAX,
        None => {
            names.push(name.to_string());
            (names.len() - 1) as u16
        }
    }
}

/// The name of a highlight atom.
pub fn highlight_name(atom: u16) -> Option<String> {
    HIGHLIGHT_NAMES.lock().unwrap_or_else(|e| e.into_inner()).get(atom as usize).cloned()
}

#[derive(Debug, Clone, PartialEq)]
pub struct Selector {
    /// Left-to-right: compounds[0] is leftmost. combinators[i] links
    /// compounds[i] and compounds[i+1].
    pub compounds: Vec<Compound>,
    pub combinators: Vec<Combinator>,
    /// `::before`, `::after`, ... attached to the rightmost compound.
    pub pseudo_element: Option<PseudoElement>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Specificity(pub u32, pub u32, pub u32);

impl Selector {
    /// Bound work across the shared nesting DAG, including repeated `&`.
    pub(crate) fn fits_nesting_budget(&self, budget: &mut usize) -> bool {
        for c in &self.compounds {
            if *budget == 0 { return false; }
            *budget -= 1;
            for p in &c.pseudos {
                let valid = match p {
                    Pseudo::Nesting(list) => list.iter().all(|s| s.fits_nesting_budget(budget)),
                    Pseudo::Is(list) | Pseudo::Where(list) | Pseudo::Not(list)
                    | Pseudo::NthChildOf(_, _, list) | Pseudo::NthLastChildOf(_, _, list)
                    | Pseudo::Host(list) | Pseudo::HostContext(list) | Pseudo::Slotted(list) => list.iter().all(|s| s.fits_nesting_budget(budget)),
                    Pseudo::Has(list) => list.iter().all(|(_, s)| s.fits_nesting_budget(budget)),
                    _ => true,
                };
                if !valid { return false; }
            }
        }
        true
    }
    /// :has() cannot be nested, including through an implicit :is(parent).
    fn contains_has(&self) -> bool {
        self.compounds.iter().any(|c| c.pseudos.iter().any(|p| match p {
            Pseudo::Has(_) => true,
            Pseudo::Nesting(list) => list.iter().any(Selector::contains_has),
            Pseudo::Is(list) | Pseudo::Where(list) | Pseudo::Not(list)
            | Pseudo::Host(list) | Pseudo::HostContext(list) | Pseudo::Slotted(list)
            | Pseudo::NthChildOf(_, _, list) | Pseudo::NthLastChildOf(_, _, list) => list.iter().any(Selector::contains_has),
            _ => false,
        }))
    }

    /// Apply :has()'s contextual restrictions to an implicit :is() parent.
    /// Logical forgiving lists can retain their other valid alternatives;
    /// strict argument lists invalidate their containing selector instead.
    fn in_has_context(&self) -> Option<Self> {
        if self.pseudo_element.is_some() { return None; }
        let mut selector = self.clone();
        for compound in &mut selector.compounds {
            for pseudo in &mut compound.pseudos {
                match pseudo {
                    Pseudo::Has(_) => return None,
                    Pseudo::Is(list) | Pseudo::Where(list) => {
                        *list = list.iter().filter_map(Selector::in_has_context).collect();
                    }
                    Pseudo::Nesting(list) => {
                        *list = Arc::new(list.iter().filter_map(Selector::in_has_context).collect());
                    }
                    Pseudo::Not(list) | Pseudo::Host(list) | Pseudo::HostContext(list) | Pseudo::Slotted(list)
                    | Pseudo::NthChildOf(_, _, list) | Pseudo::NthLastChildOf(_, _, list) => {
                        *list = list.iter().map(Selector::in_has_context).collect::<Option<Vec<_>>>()?;
                    }
                    _ => {}
                }
            }
        }
        Some(selector)
    }

    pub fn specificity(&self) -> Specificity {
        let mut s = Specificity(0, 0, 0);
        for c in &self.compounds {
            add_compound_specificity(c, &mut s);
        }
        if let Some(e) = self.pseudo_element {
            s.2 += 1;
            if let PseudoElement::Carousel(c) = e {
                s.1 += c.states.count_ones();
                // (`::column::scroll-marker` names two pseudo-elements.)
                s.2 += (c.part == CarouselPart::ColumnMarker) as u32;
            }
            if let PseudoElement::ViewTransition(a) = e {
                // A name, or a list of classes however long, counts as
                // one type selector and `*` alone as none (CSS View
                // Transitions 2 §selecting view transition pseudo-elements).
                let v = vt_pseudo(a);
                if v.name.is_some() || !v.classes.is_empty() { s.2 += 1; }
                s.1 += v.only_child as u32;
            }
        }
        s
    }
}

fn add_compound_specificity(c: &Compound, s: &mut Specificity) {
    if c.id.is_some() {
        s.0 += 1;
    }
    s.1 += c.classes.len() as u32 + c.attrs.len() as u32;
    if let Some(t) = &c.tag {
        if &**t != "*" {
            s.2 += 1;
        }
    }
    for p in &c.pseudos {
        match p {
            Pseudo::Has(list) => {
                if let Some(m) = list.iter().map(|(_, x)| x.specificity()).max() {
                    s.0 += m.0;
                    s.1 += m.1;
                    s.2 += m.2;
                }
            }
            Pseudo::Not(list) | Pseudo::Is(list) | Pseudo::Host(list) | Pseudo::HostContext(list) | Pseudo::Slotted(list) => {
                if !matches!(p, Pseudo::Not(_) | Pseudo::Is(_)) {
                    // :host / ::slotted count as a pseudo-class / -element.
                    if matches!(p, Pseudo::Slotted(_)) {
                        s.2 += 1;
                    } else {
                        s.1 += 1;
                    }
                }
                if let Some(m) = list.iter().map(|x| x.specificity()).max() {
                    s.0 += m.0;
                    s.1 += m.1;
                    s.2 += m.2;
                }
            }
            Pseudo::NthChildOf(_, _, list) | Pseudo::NthLastChildOf(_, _, list) => {
                s.1 += 1;
                if let Some(m) = list.iter().map(Selector::specificity).max() {
                    s.0 += m.0; s.1 += m.1; s.2 += m.2;
                }
            }
            Pseudo::Nesting(list) => {
                if let Some(m) = list.iter().filter(|s| s.pseudo_element.is_none()).map(Selector::specificity).max() {
                    s.0 += m.0; s.1 += m.1; s.2 += m.2;
                }
            }
            Pseudo::Where(_) => {}
            Pseudo::Part(_) => s.2 += 1,
            Pseudo::Never => s.1 += 1,
            _ => s.1 += 1,
        }
    }
}

// ---------------------------------------------------------------- parsing

pub(crate) type Namespaces = Option<Arc<HashMap<String, Arc<str>>>>;

pub struct SelectorParser<'a> {
    pub(crate) namespaces: Namespaces,
    parent: Option<Arc<Vec<Selector>>>,
    implicit_parent: bool,
    in_has: bool,
    /// Feature queries must detect invalid branches even inside :is() and :where().
    pub(crate) support_query: bool,
    /// Inside `:host()` or `::slotted()`: only a compound selector (no
    /// combinators), also within nested `:is()`, `:where()` and `:not()`.
    compound_only: bool,
    toks: &'a [Token],
    pos: usize,
    /// An unknown pseudo-class was read (it never matches; the rule does
    /// not count as valid for `@import` placement).
    pub(crate) unknown_pseudo: bool,
    /// A view transition pseudo-element was just parsed: 1 `::view-transition`,
    /// 2 one of its functional parts (CSS View Transitions 1 §3).
    vt_pseudo: u8,
    /// The list contains a view transition pseudo-element.
    vt_seen: bool,
    /// The last compound parsed has a view transition pseudo-element.
    vt_last: bool,
    /// The last pseudo parsed was a part of a form control (`::checkmark`,
    /// `::picker-icon`: [`CONTROL_ICON`]; `::picker(select)`:
    /// [`CONTROL_PICKER`]).
    control: u8,
    /// The end of the input closes open attribute selectors (a whole
    /// selector string, as `querySelector` parses it; not a rule prelude,
    /// which ends at its block).
    eof_closes: bool,
}

impl<'a> SelectorParser<'a> {
    pub fn new(toks: &'a [Token]) -> Self {
        SelectorParser { namespaces: None, toks, pos: 0, parent: None, implicit_parent: false, in_has: false, support_query: false, compound_only: false, unknown_pseudo: false, eof_closes: false, vt_pseudo: 0, vt_seen: false, vt_last: false, control: 0 }
    }

    pub(crate) fn nested(toks: &'a [Token], parent: Arc<Vec<Selector>>) -> Self {
        Self { namespaces: None, toks, pos: 0, parent: Some(parent), implicit_parent: true, in_has: false, support_query: false, compound_only: false, unknown_pseudo: false, eof_closes: false, vt_pseudo: 0, vt_seen: false, vt_last: false, control: 0 }
    }

    pub(crate) fn scoped(toks: &'a [Token], parent: Arc<Vec<Selector>>) -> Self {
        Self { implicit_parent: false, ..Self::nested(toks, parent) }
    }

    fn subparser(&self, toks: &'a [Token]) -> Self {
        Self { namespaces: self.namespaces.clone(), toks, pos: 0, parent: self.parent.clone(), implicit_parent: false, in_has: self.in_has, support_query: self.support_query, compound_only: self.compound_only, unknown_pseudo: false, eof_closes: self.eof_closes, vt_pseudo: 0, vt_seen: false, vt_last: false, control: 0 }
    }

    fn nesting(&self) -> Pseudo {
        self.parent.as_ref().map(|parent| {
            // The nesting parent acts as a forgiving :is() list: contextual
            // restrictions on :has() flow through &, discarding only invalid
            // alternatives, not the other valid parent selectors.
            if self.in_has && parent.iter().any(Selector::contains_has) {
                Pseudo::Nesting(Arc::new(parent.iter().filter_map(Selector::in_has_context).collect()))
            } else { Pseudo::Nesting(parent.clone()) }
        })
            .unwrap_or_else(|| Pseudo::Where(vec![Selector { compounds: vec![Compound { pseudos: Box::new([Pseudo::Scope]), ..Compound::default() }], combinators: vec![], pseudo_element: None }]))
    }

    fn peek(&self) -> Option<&Token> {
        self.toks.get(self.pos)
    }

    fn bump(&mut self) -> Option<&Token> {
        let t = self.toks.get(self.pos);
        self.pos += 1;
        t
    }

    fn skip_ws(&mut self) -> bool {
        let mut saw = false;
        while self.peek() == Some(&Token::Whitespace) {
            self.pos += 1;
            saw = true;
        }
        saw
    }

    /// Parse a comma separated selector list. Returns None if any selector
    /// is invalid (the whole rule is then dropped, as the spec requires).
    /// Parse a selector string for the DOM selector APIs ("parse a
    /// selector"): unknown pseudo-classes and pseudo-elements make it
    /// invalid, and the end of the string closes open blocks.
    pub fn parse_list_strict(&mut self) -> Option<Vec<Selector>> {
        self.eof_closes = true;
        let list = self.parse_list()?;
        if self.unknown_pseudo {
            return None;
        }
        Some(list)
    }

    pub fn parse_list(&mut self) -> Option<Vec<Selector>> {
        let mut list = Vec::new();
        loop {
            self.skip_ws();
            let start = self.pos;
            let leading = self.implicit_parent && matches!(self.peek(), Some(Token::Delim('>' | '+' | '~')));
            let mut sel = self.parse_complex()?;
            if self.implicit_parent && !leading && !self.toks[start..self.pos].contains(&Token::Delim('&')) {
                sel.compounds.insert(0, Compound { pseudos: Box::new([self.nesting()]), ..Compound::default() });
                sel.combinators.insert(0, Combinator::Descendant);
            }
            list.push(sel);
            self.skip_ws();
            match self.peek() {
                Some(Token::Comma) => {
                    self.pos += 1;
                }
                None => {
                    list.shrink_to_fit();
                    return Some(list);
                }
                _ => return None,
            }
        }
    }

    fn parse_complex(&mut self) -> Option<Selector> {
        let leading = self.implicit_parent && matches!(self.peek(), Some(Token::Delim('>' | '+' | '~')));
        let mut compounds = vec![if leading { Compound { pseudos: Box::new([self.nesting()]), ..Compound::default() } } else { self.parse_compound()? }];
        let mut combinators = Vec::new();
        loop {
            let saw_ws = self.skip_ws();
            let comb = match self.peek() {
                Some(Token::Delim('>')) => {
                    self.pos += 1;
                    Combinator::Child
                }
                Some(Token::Delim('+')) => {
                    self.pos += 1;
                    Combinator::NextSibling
                }
                Some(Token::Delim('~')) => {
                    self.pos += 1;
                    Combinator::SubsequentSibling
                }
                Some(Token::Comma) | Some(Token::CloseParen) | None => break,
                Some(_) if saw_ws => Combinator::Descendant,
                _ => return None,
            };
            self.skip_ws();
            // (A view transition pseudo-element ends the selector.)
            if self.vt_last {
                return None;
            }
            if self.compound_only {
                return None;
            }
            let c = self.parse_compound()?;
            compounds.push(c);
            combinators.push(comb);
        }
        // A pseudo-element (`::part()` too) is only allowed on the
        // rightmost compound; after `::part()`, `:has()` is invalid.
        let n = compounds.len();
        for (i, c) in compounds.iter().enumerate() {
            if c.pseudo_element.is_some() && i != n - 1 {
                return None;
            }
            // `::slotted()` ends the selector, except for pseudo-elements
            // (`::slotted(a)::before`).
            if let Some(at) = c.pseudos.iter().position(|p| matches!(p, Pseudo::Slotted(_))) {
                if i != n - 1 || c.pseudos[at + 1..].iter().any(|p| !matches!(p, Pseudo::Never | Pseudo::Is(_) | Pseudo::Where(_))) {
                    return None;
                }
            }
            if let Some(at) = c.pseudos.iter().position(|p| matches!(p, Pseudo::Part(_))) {
                if i != n - 1 || c.pseudos[at + 1..].iter().any(|p| !allowed_after_part(p, false)) {
                    return None;
                }
            }
        }
        let pseudo_element = compounds.last_mut().and_then(|c| c.pseudo_element.take());
        compounds.shrink_to_fit();
        combinators.shrink_to_fit();
        Some(Selector {
            compounds,
            combinators,
            pseudo_element,
        })
    }

    fn parse_compound(&mut self) -> Option<Compound> {
        // The form-control pseudo-element this compound ends with, if any.
        let mut control = 0u8;
        let mut c = Compound::default();
        let (mut classes, mut attrs, mut pseudos) = (Vec::new(), Vec::new(), Vec::new());
        let mut any = false;
        let prefix_start = self.pos;
        // Type / universal
        match self.peek() {
            Some(Token::Ident(name)) => {
                c.tag = Some(intern(&name.to_ascii_lowercase()));
                self.pos += 1;
                any = true;
            }
            Some(Token::Delim('*')) => {
                c.tag = Some(intern("*"));
                self.pos += 1;
                any = true;
            }
            _ => {}
        }
        // Resolve prefixes in the stylesheet that contains this selector.
        if self.peek() == Some(&Token::Delim('|')) {
            c.namespace = match &self.toks[prefix_start] {
                Token::Ident(prefix) => Some(self.namespaces.as_ref()?.get(prefix)?.clone()),
                Token::Delim('*') => None,
                _ => Some(Arc::from("")),
            };
            any = true;
            self.pos += 1;
            match self.bump() {
                Some(Token::Ident(name)) => c.tag = Some(intern(&name.to_ascii_lowercase())),
                Some(Token::Delim('*')) => c.tag = Some(intern("*")),
                _ => return None,
            }
        } else {
            c.namespace = self.namespaces.as_ref().and_then(|names| names.get("")).cloned();
        }
        // After a view transition pseudo-element only `:only-child`
        // (of a functional one) may follow.
        let mut vt = 0u8;
        loop {
            // Only pseudo-classes may follow a pseudo-element (`::slotted()`
            // included).
            if (c.pseudo_element.is_some() || control != 0 || pseudos.iter().any(|p| matches!(p, Pseudo::Slotted(_))))
                && matches!(self.peek(), Some(Token::Delim('&' | '.') | Token::Hash(_) | Token::OpenBracket)) {
                return None;
            }
            if vt != 0 {
                match (self.peek(), self.toks.get(self.pos + 1)) {
                    (Some(Token::Colon), Some(Token::Ident(n))) if vt == 2 && n.eq_ignore_ascii_case("only-child") => {}
                    (Some(Token::Delim('&' | '.') | Token::Hash(_) | Token::OpenBracket | Token::Colon), _) => return None,
                    _ => {}
                }
            }
            match self.peek() {
                Some(Token::Delim('&')) => {
                    pseudos.push(self.nesting());
                    self.pos += 1;
                }
                Some(Token::Hash(id)) => {
                    c.id = Some(id.as_str().into());
                    self.pos += 1;
                }
                Some(Token::Delim('.')) => {
                    self.pos += 1;
                    let Some(Token::Ident(cls)) = self.bump().cloned() else { return None };
                    if cls.ends_with('-') && self.peek() == Some(&Token::Delim('*')) {
                        self.pos += 1;
                        attrs.push(AttrSelector {
                            any_namespace: false, namespace: None, name: "class".into(), exact_name: None,
                            op: AttrOp::ClassPrefix, value: cls, case_insensitive: false, html_case_insensitive: false,
                        });
                    } else {
                        classes.push(intern(&cls));
                    }
                }
                Some(Token::OpenBracket) => {
                    self.pos += 1;
                    attrs.push(self.parse_attr()?);
                }
                Some(Token::Colon) => {
                    self.pos += 1;
                    let mut pseudo_element = false;
                    if self.peek() == Some(&Token::Colon) {
                        self.pos += 1;
                        pseudo_element = true;
                    }
                    let parsed = self.parse_pseudo(pseudo_element)?;
                    if self.vt_pseudo != 0 {
                        if vt != 0 {
                            return None;
                        }
                        vt = std::mem::take(&mut self.vt_pseudo);
                        self.vt_seen = true;
                    }
                    let part = std::mem::take(&mut self.control);
                    if pseudo_element {
                        // A control's icons take no pseudo-element, and follow
                        // none; its picker may be followed by others.
                        if control == CONTROL_ICON || (part != 0 && control == 0 && c.pseudo_element.is_some()) {
                            return None;
                        }
                        if part != 0 {
                            control = part;
                        }
                    }
                    match parsed {
                        // A carousel pseudo-element's pseudo-classes are
                        // its own, not the originating element's.
                        PseudoParse::Class(p) if matches!(c.pseudo_element, Some(PseudoElement::Carousel(_))) => {
                            let Some(PseudoElement::Carousel(mut x)) = c.pseudo_element else { return None };
                            use carousel_state as s;
                            let state = match p {
                                Pseudo::Hover => s::HOVER,
                                Pseudo::Active => s::ACTIVE,
                                Pseudo::Focus => s::FOCUS,
                                Pseudo::FocusVisible => s::FOCUS_VISIBLE,
                                Pseudo::FocusWithin => s::FOCUS_WITHIN,
                                Pseudo::Disabled => s::DISABLED,
                                Pseudo::Enabled => s::ENABLED,
                                Pseudo::ScrollMarker(state) => state,
                                _ => return None,
                            };
                            if x.part == CarouselPart::Column {
                                return None;
                            }
                            x.states |= state;
                            c.pseudo_element = Some(PseudoElement::Carousel(x));
                        }
                        PseudoParse::Class(p) => {
                            // `:host` is the shadow host itself, not a state
                            // of one of its pseudo-elements.
                            if c.pseudo_element.is_some() && matches!(p, Pseudo::Host(_) | Pseudo::HostContext(_)) {
                                return None;
                            }
                            // `:state()` follows `::part()`, not another pseudo-element.
                            if c.pseudo_element.is_some() && matches!(p, Pseudo::State(_)) {
                                return None;
                            }
                            // Highlight pseudo-elements take no user-action
                            // pseudo-classes (CSS Pseudo-Elements 4 §3.2).
                            if matches!(c.pseudo_element, Some(PseudoElement::Selection | PseudoElement::TargetText | PseudoElement::SpellingError | PseudoElement::GrammarError | PseudoElement::SearchText | PseudoElement::Highlight(_)))
                                && matches!(p, Pseudo::Hover | Pseudo::Active | Pseudo::Focus | Pseudo::FocusVisible | Pseudo::FocusWithin) {
                                return None;
                            }
                            // `::search-text` takes only `:current`, plain or
                            // negated (CSS Pseudo-Elements 4 §3.3).
                            if c.pseudo_element == Some(PseudoElement::SearchText) {
                                let current = |at: usize| matches!(self.toks.get(at), Some(Token::Ident(n)) if n.eq_ignore_ascii_case("current"));
                                let plain = matches!(p, Pseudo::NeverState) && current(self.pos - 1);
                                let negated = matches!(p, Pseudo::Not(_)) && self.pos >= 3 && current(self.pos - 2) && self.toks.get(self.pos - 3) == Some(&Token::Colon);
                                if !plain && !negated {
                                    return None;
                                }
                            }
                            // `:only-child` of a functional view transition
                            // pseudo-element is part of what it selects.
                            if let (2, Some(PseudoElement::ViewTransition(a)), Pseudo::OnlyChild) = (vt, c.pseudo_element, &p) {
                                let mut d = vt_pseudo(a);
                                d.only_child = true;
                                c.pseudo_element = Some(PseudoElement::ViewTransition(vt_atom(d)));
                            } else {
                                pseudos.push(p);
                            }
                        }
                        PseudoParse::Element(e) => {
                            // The text-styling pseudo-elements do not apply to
                            // slotted elements.
                            if pseudos.iter().any(|p| matches!(p, Pseudo::Slotted(_)))
                                && matches!(e, PseudoElement::FirstLine | PseudoElement::FirstLetter | PseudoElement::Selection | PseudoElement::TargetText
                                    | PseudoElement::SpellingError | PseudoElement::GrammarError | PseudoElement::SearchText | PseudoElement::Highlight(_)) {
                                return None;
                            }
                            let column = PseudoElement::carousel(CarouselPart::Column);
                            // (`::before::marker` is valid; no box for it is
                            // made yet, so it selects nothing.)
                            if e == PseudoElement::Marker && matches!(c.pseudo_element, Some(PseudoElement::Before | PseudoElement::After)) {
                                pseudos.push(Pseudo::Never);
                            } else if c.pseudo_element == Some(column) && e == PseudoElement::carousel(CarouselPart::Marker) {
                                c.pseudo_element = Some(PseudoElement::carousel(CarouselPart::ColumnMarker));
                            } else if c.pseudo_element.is_some() {
                                return None;
                            } else {
                                c.pseudo_element = Some(e);
                            }
                        }
                    }
                }
                _ => break,
            }
            any = true;
        }
        if !any {
            return None;
        }
        // (Nothing is inside these: no combinator may follow.)
        self.vt_last = vt != 0 || control != 0;
        c.classes = classes.into_boxed_slice();
        c.attrs = attrs.into_boxed_slice();
        c.pseudos = pseudos.into_boxed_slice();
        Some(c)
    }

    fn parse_attr(&mut self) -> Option<AttrSelector> {
        self.skip_ws();
        let mut any_namespace = false;
        let mut namespace = None;
        match self.toks.get(self.pos..) {
            Some([Token::Delim('*'), Token::Delim('|'), ..]) => { any_namespace = true; self.pos += 2; }
            Some([Token::Ident(prefix), Token::Delim('|'), Token::Ident(_), ..]) => {
                namespace = Some(self.namespaces.as_ref()?.get(prefix)?.clone());
                self.pos += 2;
            }
            Some([Token::Delim('|'), ..]) => self.pos += 1,
            _ => {}
        }
        let (name, exact_name) = match self.bump() {
            Some(Token::Ident(n)) => (n.to_ascii_lowercase(), n.bytes().any(|b| b.is_ascii_uppercase()).then(|| n.as_str().into())),
            _ => return None,
        };
        self.skip_ws();
        let op = match self.peek() {
            None if self.eof_closes => {
                return Some(AttrSelector { any_namespace, namespace, name, exact_name, op: AttrOp::Exists, value: String::new(), case_insensitive: false, html_case_insensitive: false });
            }
            Some(Token::CloseBracket) => {
                self.pos += 1;
                return Some(AttrSelector {
                    any_namespace, namespace,
                    name,
                    exact_name,
                    op: AttrOp::Exists,
                    value: String::new(),
                    case_insensitive: false,
                    html_case_insensitive: false,
                });
            }
            Some(Token::Delim('=')) => {
                self.pos += 1;
                AttrOp::Equals
            }
            Some(Token::Delim(ch)) => {
                let ch = *ch;
                self.pos += 1;
                if self.bump() != Some(&Token::Delim('=')) {
                    return None;
                }
                match ch {
                    '~' => AttrOp::Includes,
                    '|' => AttrOp::DashMatch,
                    '^' => AttrOp::Prefix,
                    '$' => AttrOp::Suffix,
                    '*' => AttrOp::Substring,
                    _ => return None,
                }
            }
            _ => return None,
        };
        self.skip_ws();
        let value = match self.bump() {
            Some(Token::Ident(v)) | Some(Token::String(v)) => v.clone(),
            _ => return None,
        };
        self.skip_ws();
        let mut ci = false;
        let mut flag_given = false;
        if let Some(Token::Ident(flag)) = self.peek() {
            flag_given = true;
            ci = flag.eq_ignore_ascii_case("i");
            if !ci && !flag.eq_ignore_ascii_case("s") { return None; }
            self.pos += 1;
            self.skip_ws();
        }
        let eof_closes = self.eof_closes;
        match self.bump() {
            Some(Token::CloseBracket) => {}
            None if eof_closes => {}
            _ => return None,
        }
        let html_case_insensitive = !flag_given && namespace.is_none() && HTML_CASE_INSENSITIVE_ATTRS.iter().any(|a| a.eq_ignore_ascii_case(&name));
        Some(AttrSelector {
            any_namespace, namespace,
            name,
            exact_name,
            op,
            html_case_insensitive,
            value,
            case_insensitive: ci,
        })
    }

    fn parse_pseudo(&mut self, pseudo_element: bool) -> Option<PseudoParse> {
        match self.bump().cloned() {
            Some(Token::Ident(name)) => {
                let lname = name.to_ascii_lowercase();
                let element = match lname.as_str() {
                    "before" => Some(PseudoElement::Before),
                    "after" => Some(PseudoElement::After),
                    "marker" => Some(PseudoElement::Marker),
                    "first-line" => Some(PseudoElement::FirstLine),
                    "first-letter" => Some(PseudoElement::FirstLetter),
                    "placeholder" | "-webkit-input-placeholder" | "-moz-placeholder" => Some(PseudoElement::Placeholder),
                    "selection" | "-moz-selection" => Some(PseudoElement::Selection),
                    "backdrop" => Some(PseudoElement::Backdrop),
                    "-webkit-slider-thumb" | "-moz-range-thumb" => Some(PseudoElement::SliderThumb),
                    "-webkit-progress-value" | "-moz-progress-bar" => Some(PseudoElement::ProgressValue),
                    "file-selector-button" | "-webkit-file-upload-button" => Some(PseudoElement::FileSelectorButton),
                    "spelling-error" if pseudo_element => Some(PseudoElement::SpellingError),
                    "grammar-error" if pseudo_element => Some(PseudoElement::GrammarError),
                    "target-text" if pseudo_element => Some(PseudoElement::TargetText),
                    "search-text" if pseudo_element => Some(PseudoElement::SearchText),
                    "scroll-marker" if pseudo_element => Some(PseudoElement::carousel(CarouselPart::Marker)),
                    "scroll-marker-group" if pseudo_element => Some(PseudoElement::carousel(CarouselPart::Group)),
                    "column" if pseudo_element => Some(PseudoElement::carousel(CarouselPart::Column)),
                    _ => None,
                };
                if self.in_has && (pseudo_element || element.is_some()) { return None; }
                if let Some(e) = element {
                    // `:before`/`:after` (single colon) are accepted for compatibility.
                    return Some(PseudoParse::Element(e));
                }
                if pseudo_element && lname == "view-transition" {
                    self.vt_pseudo = 1;
                    return Some(PseudoParse::Element(PseudoElement::ViewTransition(vt_atom(VtPseudo { kind: VtKind::Root, name: None, classes: Vec::new(), only_child: false }))));
                }
                if pseudo_element {
                    // Pseudo-elements without styling here (::-webkit-scrollbar,
                    // ::cue, ...) never match; other names are invalid.
                    // Only the `-webkit-` prefix is accepted for compatibility.
                    let valid = lname.starts_with("-webkit-")
                        || matches!(lname.as_str(), "cue" | "cue-region" | "view-transition" | "details-content" | "checkmark" | "picker-icon"
                            | "slider-thumb" | "slider-track" | "slider-fill" | "first-letter" | "first-line" | "spelling-error"
                            | "grammar-error" | "target-text");
                    if !valid {
                        self.unknown_pseudo = true;
                        // (A view transition pseudo-element missing its argument.)
                        if lname.starts_with("view-transition") {
                            self.vt_seen = true;
                        }
                    }
                    if matches!(lname.as_str(), "checkmark" | "picker-icon") {
                        self.control = CONTROL_ICON;
                    }
                    return Some(PseudoParse::Class(Pseudo::Never));
                }
                Some(PseudoParse::Class(match lname.as_str() {
                    "root" => Pseudo::Root,
                    "first-child" => Pseudo::FirstChild,
                    "last-child" => Pseudo::LastChild,
                    "only-child" => Pseudo::OnlyChild,
                    "first-of-type" => Pseudo::FirstOfType,
                    "last-of-type" => Pseudo::LastOfType,
                    "only-of-type" => Pseudo::OnlyOfType,
                    "empty" => Pseudo::Empty,
                    "link" => Pseudo::Link,
                    "any-link" => Pseudo::AnyLink,
                    "enabled" => Pseudo::Enabled,
                    "disabled" => Pseudo::Disabled,
                    "checked" => Pseudo::Checked,
                    "indeterminate" => Pseudo::Indeterminate,
                    "placeholder-shown" | "-moz-placeholder-shown" => Pseudo::PlaceholderShown,
                    "required" => Pseudo::Required,
                    "optional" => Pseudo::Optional,
                    "read-only" | "-moz-read-only" => Pseudo::ReadOnly,
                    "read-write" | "-moz-read-write" => Pseudo::ReadWrite,
                    "valid" => Pseudo::Valid,
                    "invalid" => Pseudo::Invalid,
                    "user-valid" => Pseudo::UserValid,
                    "user-invalid" => Pseudo::UserInvalid,
                    "in-range" => Pseudo::InRange,
                    "out-of-range" => Pseudo::OutOfRange,
                    "default" => Pseudo::Default,
                    "open" => Pseudo::Open,
                    "scope" => Pseudo::Scope,
                    "modal" => Pseudo::Modal,
                    "active-view-transition" => Pseudo::ActiveViewTransition,
                    "popover-open" => Pseudo::PopoverOpen,
                    "fullscreen" | "-webkit-full-screen" => Pseudo::Fullscreen,
                    "picture-in-picture" | "autofill" | "-webkit-autofill"
                    | "-moz-ui-invalid" | "-moz-ui-valid" | "blank" | "closed" | "playing" | "paused" | "seeking" | "buffering" | "stalled" | "muted"
                    | "volume-locked" | "target-within" | "local-link" | "current" | "past" | "future" | "-moz-focusring" | "has-slotted"
                    | "filtered" | "interest-source" | "interest-target" | "xr-overlay" => Pseudo::NeverState,
                    "-webkit-any-link" | "-moz-any-link" => Pseudo::AnyLink,
                    "hover" => Pseudo::Hover,
                    "active" => Pseudo::Active,
                    "focus" => Pseudo::Focus,
                    "focus-visible" => Pseudo::FocusVisible,
                    "focus-within" => Pseudo::FocusWithin,
                    "visited" => Pseudo::Visited,
                    "target" => Pseudo::Target,
                    "target-current" => Pseudo::ScrollMarker(carousel_state::TARGET_CURRENT),
                    "target-before" => Pseudo::ScrollMarker(carousel_state::TARGET_BEFORE),
                    "target-after" => Pseudo::ScrollMarker(carousel_state::TARGET_AFTER),
                    "host" => Pseudo::Host(Vec::new()),
                    "defined" => Pseudo::Defined,
                    "heading" => Pseudo::Heading(Vec::new()),
                    _ => {
                        self.unknown_pseudo = true;
                        Pseudo::Never
                    }
                }))
            }
            Some(Token::Function(name)) => {
                let lname = name.to_ascii_lowercase();
                // Collect tokens until the matching close paren.
                let start = self.pos;
                let mut depth = 1;
                while let Some(t) = self.peek() {
                    match t {
                        Token::Function(_) | Token::OpenParen => depth += 1,
                        Token::CloseParen => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    self.pos += 1;
                }
                let inner = &self.toks[start..self.pos];
                if self.peek() == Some(&Token::CloseParen) {
                    self.pos += 1;
                }
                if self.in_has && (pseudo_element || lname == "has") { return None; }
                if pseudo_element {
                    if lname == "highlight" {
                        let toks: Vec<&Token> = inner.iter().filter(|t| !matches!(t, Token::Whitespace)).collect();
                        return match toks.as_slice() {
                            [Token::Ident(n)] => Some(PseudoParse::Element(PseudoElement::Highlight(highlight_atom(n)))),
                            _ => None,
                        };
                    }
                    if lname == "slotted" {
                        // `::slotted( <compound-selector> )` (CSS Scoping 1 §3.2.2).
                        let mut sub = self.subparser(inner);
                        sub.compound_only = true;
                        let list = sub.parse_list()?;
                        if list.len() != 1 || list[0].pseudo_element.is_some() || sub.unknown_pseudo {
                            return None;
                        }
                        return Some(PseudoParse::Class(Pseudo::Slotted(list)));
                    }
                    if lname == "view-transition" {
                        return None;
                    }
                    if lname == "scroll-button" {
                        let toks: Vec<&Token> = inner.iter().filter(|t| !matches!(t, Token::Whitespace)).collect();
                        let direction = match toks.as_slice() {
                            [Token::Ident(n)] => ButtonDirection::parse(n),
                            [Token::Delim('*')] => Some(ButtonDirection::Any),
                            _ => None,
                        };
                        // (An unterminated argument list is not accepted.)
                        return direction
                            .filter(|_| self.toks.get(self.pos.wrapping_sub(1)) == Some(&Token::CloseParen))
                            .map(|d| PseudoParse::Element(PseudoElement::carousel(CarouselPart::Button(d))));
                    }
                    if matches!(lname.as_str(), "view-transition-group" | "view-transition-group-children" | "view-transition-image-pair" | "view-transition-old" | "view-transition-new") {
                        // `<pt-name-selector> <pt-class-selector>? | <pt-class-selector>`:
                        // `*` or a <custom-ident>, then `.class`es (no spaces).
                        let toks: &[Token] = {
                            let mut t = inner;
                            while let [Token::Whitespace, rest @ ..] = t { t = rest; }
                            while let [rest @ .., Token::Whitespace] = t { t = rest; }
                            t
                        };
                        let mut i = 0;
                        match toks.first() {
                            Some(Token::Delim('*')) => i = 1,
                            Some(Token::Ident(n)) => {
                                let l = n.to_ascii_lowercase();
                                if matches!(l.as_str(), "default" | "initial" | "inherit" | "unset" | "revert" | "revert-layer" | "revert-rule") {
                                    return None;
                                }
                                i = 1;
                            }
                            _ => {}
                        }
                        while i < toks.len() {
                            match (&toks[i], toks.get(i + 1)) {
                                (Token::Delim('.'), Some(Token::Ident(_))) => i += 2,
                                _ => return None,
                            }
                        }
                        if toks.is_empty() {
                            return None;
                        }
                        self.vt_pseudo = 2;
                        let kind = match lname.as_str() {
                            "view-transition-group" => VtKind::Group,
                            "view-transition-group-children" => VtKind::Children,
                            "view-transition-image-pair" => VtKind::ImagePair,
                            "view-transition-old" => VtKind::Old,
                            _ => VtKind::New,
                        };
                        let (mut j, mut name) = (0, None);
                        match toks.first() {
                            Some(Token::Delim('*')) => j = 1,
                            Some(Token::Ident(n)) => { name = Some(n.to_string()); j = 1; }
                            _ => {}
                        }
                        let mut classes = Vec::new();
                        while let (Some(Token::Delim('.')), Some(Token::Ident(c))) = (toks.get(j), toks.get(j + 1)) {
                            classes.push(c.to_string());
                            j += 2;
                        }
                        return Some(PseudoParse::Element(PseudoElement::ViewTransition(vt_atom(VtPseudo { kind, name, classes, only_child: false }))));
                    }
                    if lname == "part" {
                        let mut names = Vec::new();
                        for t in inner {
                            match t {
                                Token::Ident(n) => names.push(n.to_string()),
                                Token::Whitespace => {}
                                _ => return None,
                            }
                        }
                        return (!names.is_empty()).then_some(PseudoParse::Class(Pseudo::Part(names)));
                    }
                    if lname == "picker" {
                        let mut words = inner.iter().filter(|t| !matches!(t, Token::Whitespace));
                        if !matches!((words.next(), words.next()), (Some(Token::Ident(n)), None) if n.eq_ignore_ascii_case("select")) {
                            return None;
                        }
                        self.control = CONTROL_PICKER;
                    } else if !(matches!(lname.as_str(), "cue" | "cue-region") || lname.starts_with("-webkit-")) {
                        self.unknown_pseudo = true;
                    }
                    return Some(PseudoParse::Class(Pseudo::Never));
                }
                Some(PseudoParse::Class(match lname.as_str() {
                    "host" | "host-context" => {
                        // `:host( <compound-selector> )` (CSS Scoping 1 §3.1).
                        let mut sub = self.subparser(inner);
                        sub.compound_only = true;
                        let list = sub.parse_list()?;
                        // (One compound selector, not a list.)
                        if list.len() != 1 {
                            return None;
                        }
                        if lname == "host" {
                            Pseudo::Host(list)
                        } else {
                            Pseudo::HostContext(list)
                        }
                    }
                    "not" | "is" | "where" | "matches" | "-webkit-any" | "-moz-any" => {
                        let mut sub = self.subparser(inner);
                        // Forgiving selector list: drop invalid parts.
                        let mut list = if lname == "not" || self.support_query { sub.parse_list()? } else { sub.parse_list_forgiving() };
                        if self.support_query && (sub.unknown_pseudo || list.iter().any(|s| s.pseudo_element.is_some())) {
                            return None;
                        }
                        if sub.vt_seen {
                            return None;
                        }
                        // (:not() takes a plain selector list: an unknown
                        // pseudo-class makes the whole selector invalid.)
                        if lname == "not" && sub.unknown_pseudo {
                            self.unknown_pseudo = true;
                        }
                        // The default namespace applies to the subject of a logical
                        // combination only when it has an explicit type or universal.
                        for selector in &mut list {
                            if let Some(subject) = selector.compounds.last_mut() {
                                if subject.tag.is_none() { subject.namespace = None; }
                            }
                        }
                        // (Pseudo-elements cannot be negated.)
                        if lname == "not" && list.iter().any(|s| s.pseudo_element.is_some()) {
                            return None;
                        }
                        if lname != "not" { list.retain(|s| s.pseudo_element.is_none()); }
                        match lname.as_str() {
                            "not" => Pseudo::Not(list),
                            "where" => Pseudo::Where(list),
                            _ => Pseudo::Is(list),
                        }
                    }
                    "nth-child" | "nth-last-child" | "nth-of-type" | "nth-last-of-type" => {
                        let mut depth = 0usize;
                        let mut of = None;
                        for (i, token) in inner.iter().enumerate() {
                            match token {
                                Token::Function(_) | Token::OpenParen | Token::OpenBracket => depth += 1,
                                Token::CloseParen | Token::CloseBracket => depth = depth.saturating_sub(1),
                                Token::Ident(n) if depth == 0 && n.eq_ignore_ascii_case("of") => { of = Some(i); break; }
                                _ => {}
                            }
                        }
                        if let Some(i) = of {
                            if lname != "nth-child" && lname != "nth-last-child" { return None; }
                            let (a, b) = parse_nth(&inner[..i])?;
                            let mut sub = self.subparser(&inner[i + 1..]);
                            sub.compound_only = false;
                            let list = sub.parse_list()?;
                            if list.iter().any(|s| s.pseudo_element.is_some() || s.compounds.iter().any(|c| c.pseudos.iter().any(|p| matches!(p, Pseudo::Never | Pseudo::Slotted(_))))) { return None; }
                            return Some(PseudoParse::Class(if lname == "nth-child" { Pseudo::NthChildOf(a, b, list) } else { Pseudo::NthLastChildOf(a, b, list) }));
                        }
                        let (a, b) = parse_nth(inner)?;
                        match lname.as_str() {
                            "nth-child" => Pseudo::NthChild(a, b),
                            "nth-last-child" => Pseudo::NthLastChild(a, b),
                            "nth-of-type" => Pseudo::NthOfType(a, b),
                            _ => Pseudo::NthLastOfType(a, b),
                        }
                    }
                    "has" => {
                        let mut sub = self.subparser(inner);
                        sub.in_has = true;
                        sub.compound_only = false;
                        Pseudo::Has(sub.parse_relative_list()?)
                    }
                    "lang" => {
                        // A comma-separated list of language ranges
                        // (identifiers or strings).
                        let mut ranges = Vec::new();
                        for part in inner.split(|t| *t == Token::Comma) {
                            let toks: Vec<&Token> = part.iter().filter(|t| !matches!(t, Token::Whitespace)).collect();
                            match toks.as_slice() {
                                [Token::Ident(s)] | [Token::String(s)] => ranges.push(s.to_ascii_lowercase()),
                                _ => return None,
                            }
                        }
                        if ranges.is_empty() {
                            return None;
                        }
                        Pseudo::Lang(ranges)
                    }
                    "active-view-transition-type" => {
                        // A comma-separated list of <custom-ident>s.
                        let mut types = Vec::new();
                        for part in inner.split(|t| *t == Token::Comma) {
                            let toks: Vec<&Token> = part.iter().filter(|t| !matches!(t, Token::Whitespace)).collect();
                            match toks.as_slice() {
                                [Token::Ident(s)] if !matches!(s.to_ascii_lowercase().as_str(), "initial" | "inherit" | "unset" | "default" | "revert" | "revert-layer") => types.push(s.clone()),
                                _ => return None,
                            }
                        }
                        Pseudo::ActiveViewTransitionType(types)
                    }
                    "heading" => {
                        // A comma-separated list of integers.
                        let mut levels = Vec::new();
                        let mut want_number = true;
                        for t in inner.iter().filter(|t| !matches!(t, Token::Whitespace)) {
                            match t {
                                Token::Number(value, crate::NumberType::Integer) if want_number => { levels.push(*value as i32); want_number = false; }
                                Token::Comma if !want_number => want_number = true,
                                _ => return None,
                            }
                        }
                        if want_number {
                            return None;
                        }
                        Pseudo::Heading(levels)
                    }
                    "state" => {
                        // `:state( <ident> )` (HTML "custom state pseudo-class").
                        let toks: Vec<&Token> = inner.iter().filter(|t| !matches!(t, Token::Whitespace)).collect();
                        match toks.as_slice() {
                            [Token::Ident(name)] => {
                                if pseudo_element { return None; }
                                Pseudo::State(name.clone())
                            }
                            _ => return None,
                        }
                    }
                    "dir" => {
                        let toks: Vec<&Token> = inner.iter().filter(|t| !matches!(t, Token::Whitespace)).collect();
                        match toks.as_slice() {
                            [Token::Ident(d)] if d.eq_ignore_ascii_case("rtl") => Pseudo::Dir(true),
                            [Token::Ident(d)] if d.eq_ignore_ascii_case("ltr") => Pseudo::Dir(false),
                            // Other directions are valid but match nothing.
                            [Token::Ident(_)] => Pseudo::NeverState,
                            _ => return None,
                        }
                    }
                    // `:link-to()` (CSS Navigation 1 §4.3) is valid but matches
                    // nothing until link targets are modelled.
                    "link-to" => {
                        link_to_argument(inner)?;
                        Pseudo::Never
                    }
                    _ if self.in_has => return None,
                    // An unknown functional pseudo-class is invalid, like an
                    // unknown identifier one.
                    _ => {
                        self.unknown_pseudo = true;
                        Pseudo::Never
                    }
                }))
            }
            _ => None,
        }
    }

    /// `:has()` takes an unforgiving list. A nested `:is()` or `:where()`
    /// can still discard its own invalid alternatives.
    fn parse_relative_list(&mut self) -> Option<Vec<(Combinator, Selector)>> {
        let mut list = Vec::new();
        loop {
            self.skip_ws();
            let comb = match self.peek() {
                Some(Token::Delim('>')) => {
                    self.pos += 1;
                    Combinator::Child
                }
                Some(Token::Delim('+')) => {
                    self.pos += 1;
                    Combinator::NextSibling
                }
                Some(Token::Delim('~')) => {
                    self.pos += 1;
                    Combinator::SubsequentSibling
                }
                _ => Combinator::Descendant,
            };
            self.skip_ws();
            let selector = self.parse_complex()?;
            if self.unknown_pseudo || self.vt_seen || selector.pseudo_element.is_some() {
                return None;
            }
            list.push((comb, selector));
            self.skip_ws();
            match self.peek() {
                Some(Token::Comma) => self.pos += 1,
                None => return Some(list),
                _ => return None,
            }
        }
    }

    fn parse_list_forgiving(&mut self) -> Vec<Selector> {
        let mut list = Vec::new();
        loop {
            self.skip_ws();
            if self.peek().is_none() {
                break;
            }
            let entry_start = self.pos;
            match self.parse_complex() {
                Some(s) => list.push(s),
                None => {
                    // Skip to the next comma outside of any block (a comma
                    // inside `[...]` or `(...)` does not separate entries).
                    self.pos = entry_start;
                    let mut depth = 0usize;
                    while let Some(t) = self.peek() {
                        match t {
                            Token::Comma if depth == 0 => break,
                            Token::Function(_) | Token::OpenParen | Token::OpenBracket | Token::OpenBrace => depth += 1,
                            Token::CloseParen | Token::CloseBracket | Token::CloseBrace => depth = depth.saturating_sub(1),
                            _ => {}
                        }
                        self.pos += 1;
                    }
                }
            }
            self.skip_ws();
            if self.peek() == Some(&Token::Comma) {
                self.pos += 1;
            } else {
                break;
            }
        }
        list
    }
}

/// Validate a selector list in CSSOM's style-rule context. Forgiving
/// functional pseudo-classes can contain unsupported alternatives.
pub fn valid_rule_selector(tokens: &[Token], nested: bool) -> bool {
    valid_rule_selector_with_namespaces(tokens, nested, &[])
}

pub fn valid_rule_selector_with_namespaces(tokens: &[Token], nested: bool, declarations: &[Token]) -> bool {
    fn valid(sel: &Selector) -> bool {
        sel.compounds.iter().all(|c| c.pseudos.iter().all(|p| match p {
            Pseudo::Never => false,
            Pseudo::Not(list) | Pseudo::Host(list) | Pseudo::HostContext(list) |
            Pseudo::Slotted(list) | Pseudo::NthChildOf(_, _, list) | Pseudo::NthLastChildOf(_, _, list) =>
                list.iter().all(valid),
            Pseudo::Has(list) => list.iter().all(|(_, s)| valid(s)),
            _ => true,
        }))
    }
    let mut parser = if nested { SelectorParser::nested(tokens, Arc::new(Vec::new())) } else { SelectorParser::new(tokens) };
    for declaration in declarations.split(|t| *t == Token::Semicolon) {
        if let Some((prefix, uri)) = crate::parse_namespace(declaration) {
            let names = parser.namespaces.get_or_insert_with(Default::default);
            Arc::make_mut(names).insert(prefix.to_owned(), Arc::from(uri));
        }
    }
    parser.parse_list().is_some_and(|list| list.iter().all(valid))
}

/// Whether a top-level style rule's selector list parses (`insertRule()`):
/// as for a style sheet, pseudo-elements kept for compatibility are fine,
/// unknown ones are not.
pub fn valid_top_level_selector(tokens: &[Token], declarations: &[Token]) -> bool {
    let mut parser = SelectorParser::new(tokens);
    for declaration in declarations.split(|t| *t == Token::Semicolon) {
        if let Some((prefix, uri)) = crate::parse_namespace(declaration) {
            let names = parser.namespaces.get_or_insert_with(Default::default);
            Arc::make_mut(names).insert(prefix.to_owned(), Arc::from(uri));
        }
    }
    parser.parse_list().is_some() && !parser.unknown_pseudo
}

/// Omit redundant universal type selectors and namespace qualifiers. Keep
/// source slices for significant tokens so CSS escapes and strings survive
/// serialization. Attribute selectors have different namespace defaults.
pub fn serialize_type_selectors(source: &str, declarations: &[Token]) -> String {
    let names: std::collections::HashMap<_, _> = declarations.split(|t| *t == Token::Semicolon)
        .filter_map(crate::parse_namespace).collect();
    let default = names.get("");
    let mut lexer = crate::Tokenizer::new(source);
    let mut tokens = Vec::new();
    let mut start = 0;
    while let Some(token) = lexer.next_token() {
        let end = lexer.position();
        tokens.push((token, &source[start..end]));
        start = end;
    }
    let mut result = String::new();
    let mut contexts = Vec::new();
    let (mut selector, mut compound) = (true, true);
    let token = |i| tokens.get(i).map(|(token, _): &(Token, &str)| token);
    let mut i = 0;
    while i < tokens.len() {
        if selector && compound {
            let mut qualified = false;
            if matches!(token(i), Some(Token::Ident(_) | Token::Delim('*'))) && token(i+1) == Some(&Token::Delim('|')) {
                let redundant = match token(i) {
                    Some(Token::Ident(prefix)) => default.is_some() && names.get(prefix.as_str()) == default,
                    _ => default.is_none(),
                };
                if redundant { i += 2; } else { qualified = true; }
            }
            // Without an explicit type, logical pseudo-class subjects can
            // match any namespace. Preserve an explicit default there.
            let removable = !qualified && (contexts.is_empty() || default.is_none());
            if removable && token(i) == Some(&Token::Delim('*')) &&
                matches!(token(i+1), Some(Token::Delim('.') | Token::Hash(_) | Token::Colon | Token::OpenBracket)) {
                i += 1;
            }
            compound = false;
            if i == tokens.len() { break; }
        }
        let (t, raw) = &tokens[i];
        match t {
            Token::Function(name) => {
                contexts.push(selector);
                selector = selector && ["is","not","has","where","host","host-context","slotted","matches","-webkit-any","-moz-any"]
                    .iter().any(|n| name.eq_ignore_ascii_case(n));
                compound = selector;
            }
            Token::OpenBracket | Token::OpenParen => { contexts.push(selector); selector = false; }
            Token::CloseBracket | Token::CloseParen => { selector = contexts.pop().unwrap_or(false); compound = false; }
            Token::Whitespace | Token::Comma | Token::Delim('>' | '+' | '~') => compound = selector,
            _ => compound = false,
        }
        match t {
            Token::Whitespace => result.push(' '),
            // A comment immediately before an attribute case flag lives in
            // the flag token's raw slice, but CSSOM separates it with a space.
            Token::Ident(flag)
                if raw.starts_with("/*")
                    && (flag.eq_ignore_ascii_case("i") || flag.eq_ignore_ascii_case("s"))
                    && matches!(i.checked_sub(1).and_then(token), Some(Token::Ident(_) | Token::String(_)))
                    && matches!(
                        (token(i + 1), token(i + 2)),
                        (Some(Token::CloseBracket), _) | (Some(Token::Whitespace), Some(Token::CloseBracket))
                    ) =>
            {
                result.push(' ');
                result.push_str(flag);
            }
            Token::CloseBracket => result.push(']'),
            _ => result.push_str(raw),
        }
        i += 1;
    }
    result.trim().to_owned()
}

/// Canonical text of the `:link-to()` argument: a dashed ident, a `url()` or
/// `url-pattern(<string>)`. Anything else is invalid.
fn link_to_argument(inner: &[Token]) -> Option<String> {
    let quote = |v: &str| {
        let mut q = String::from("\"");
        for c in v.chars() {
            match c {
                '"' | '\\' => {
                    q.push('\\');
                    q.push(c);
                }
                c if (c as u32) < 0x20 || c as u32 == 0x7f => q.push_str(&format!("\\{:x} ", c as u32)),
                c => q.push(c),
            }
        }
        q.push('"');
        q
    };
    let toks: Vec<&Token> = inner.iter().filter(|t| !matches!(t, Token::Whitespace)).collect();
    match toks.as_slice() {
        [Token::Ident(s)] if s.starts_with("--") && s.len() > 2 => Some(s.clone()),
        [Token::Url(u)] => Some(format!("url({})", quote(u))),
        [Token::Function(f), Token::String(u), Token::CloseParen] if f.eq_ignore_ascii_case("url") => Some(format!("url({})", quote(u))),
        [Token::Function(f), Token::String(u), Token::CloseParen] if f.eq_ignore_ascii_case("url-pattern") => {
            Some(format!("url-pattern({})", quote(u)))
        }
        _ => None,
    }
}

/// CSSOM "serialize a selector" spacing (Selectors 4 §19): a single space
/// for a descendant combinator, a space on both sides of `>`, `+` and `~`,
/// `, ` between list entries, no space inside the parentheses of the
/// selector-taking pseudo-classes, and attribute selectors with a quoted
/// value (`[att="val" i]`). Arguments of other functions (`:nth-child()`,
/// `:lang()`, ...) keep their source text.
pub fn canonical_selector_spacing(source: &str) -> String {
    // A selector with an invalid alternative inside a forgiving `:is()` or
    // `:where()` is serialized as written (the invalid part is kept as-is).
    let tokens = crate::Tokenizer::tokenize(source);
    // The text comes from a rule that parsed with its sheet's `@namespace`
    // rules, which are not known here: declare every prefix it uses.
    let prefixes: HashMap<String, Arc<str>> = tokens.windows(2).filter_map(|w| match (&w[0], &w[1]) {
        (Token::Ident(p), Token::Delim('|')) => Some((p.clone(), Arc::from(""))),
        _ => None,
    }).collect();
    let namespaces: Namespaces = (!prefixes.is_empty()).then(|| Arc::new(prefixes));
    let strict_ok = |mut parser: SelectorParser| {
        parser.support_query = true;
        if parser.namespaces.is_none() {
            parser.namespaces = namespaces.clone();
        }
        let Some(list) = parser.parse_list() else { return false };
        // After `::part()` the nested logical lists take compounds of
        // pseudo-classes only.
        let part_ok = list.iter().all(|sel| {
            sel.compounds.iter().all(|c| match c.pseudos.iter().position(|p| matches!(p, Pseudo::Part(_))) {
                Some(at) => c.pseudos[at + 1..].iter().all(|p| allowed_after_part(p, true)),
                None => true,
            })
        });
        part_ok && !parser.unknown_pseudo
    };
    // Only the spacing of the list entries is normalized then.
    let minimal = !(strict_ok(SelectorParser::new(&tokens)) || strict_ok(SelectorParser::nested(&tokens, Arc::new(Vec::new()))));
    #[derive(PartialEq, Clone, Copy)]
    enum Ctx {
        Sel,
        Raw,
    }
    let mut lexer = crate::Tokenizer::new(source);
    let mut tokens: Vec<(Token, &str)> = Vec::new();
    let mut start = 0;
    while let Some(token) = lexer.next_token() {
        let end = lexer.position();
        tokens.push((token, &source[start..end]));
        start = end;
    }
    let quote = |v: &str| {
        let mut q = String::from("\"");
        for c in v.chars() {
            match c {
                '"' | '\\' => {
                    q.push('\\');
                    q.push(c);
                }
                c if (c as u32) < 0x20 || c as u32 == 0x7f => q.push_str(&format!("\\{:x} ", c as u32)),
                c => q.push(c),
            }
        }
        q.push('"');
        q
    };
    let mut out = String::with_capacity(source.len() + 8);
    let mut stack = vec![Ctx::Sel];
    let mut pending_ws = false;
    let mut i = 0;
    while i < tokens.len() {
        let (t, raw) = &tokens[i];
        let ctx = *stack.last().unwrap_or(&Ctx::Sel);
        if ctx == Ctx::Raw {
            match t {
                Token::Function(_) | Token::OpenParen | Token::OpenBracket => stack.push(Ctx::Raw),
                Token::CloseParen | Token::CloseBracket => {
                    stack.pop();
                }
                _ => {}
            }
            match t {
                Token::Whitespace => out.push(' '),
                _ => out.push_str(raw),
            }
            i += 1;
            continue;
        }
        match t {
            Token::Whitespace => {
                pending_ws = true;
                i += 1;
                continue;
            }
            Token::Comma => {
                out.push_str(", ");
                pending_ws = false;
                i += 1;
                continue;
            }
            Token::Delim(c @ ('>' | '+' | '~')) if !minimal => {
                if !(out.is_empty() || out.ends_with(' ') || out.ends_with('(')) {
                    out.push(' ');
                }
                out.push(*c);
                out.push(' ');
                pending_ws = false;
                i += 1;
                continue;
            }
            Token::CloseParen => {
                pending_ws = false;
                stack.pop();
                out.push(')');
                i += 1;
                continue;
            }
            _ => {}
        }
        if pending_ws && !out.is_empty() && !out.ends_with(' ') && !out.ends_with('(') {
            out.push(' ');
        }
        pending_ws = false;
        match t {
            Token::Function(name) if name.eq_ignore_ascii_case("link-to") && !minimal => {
                // Find the matching close paren and rebuild the argument.
                let mut depth = 1;
                let close = tokens[i + 1..].iter().position(|(t, _)| {
                    match t {
                        Token::Function(_) | Token::OpenParen => depth += 1,
                        Token::CloseParen => depth -= 1,
                        _ => {}
                    }
                    depth == 0
                });
                let rebuilt = close.and_then(|k| {
                    let inner: Vec<Token> = tokens[i + 1..i + 1 + k].iter().map(|(t, _)| t.clone()).collect();
                    link_to_argument(&inner)
                });
                match (rebuilt, close) {
                    (Some(text), Some(k)) => {
                        out.push_str("link-to(");
                        out.push_str(&text);
                        out.push(')');
                        i += k + 2;
                        continue;
                    }
                    _ => {
                        stack.push(Ctx::Raw);
                        out.push_str(raw);
                    }
                }
            }
            Token::Function(name) if name.eq_ignore_ascii_case("scroll-button") && !minimal => {
                // The argument is one keyword or `*`: drop the space.
                out.push_str(raw);
                i += 1;
                while let Some((t, raw)) = tokens.get(i) {
                    if *t == Token::CloseParen {
                        break;
                    }
                    if *t != Token::Whitespace {
                        out.push_str(raw);
                    }
                    i += 1;
                }
                out.push(')');
                i += 1;
                continue;
            }
            Token::Function(name) => {
                let selector_args = ["is", "not", "has", "where", "host", "host-context", "slotted", "matches", "-webkit-any", "-moz-any"]
                    .iter()
                    .any(|n| name.eq_ignore_ascii_case(n));
                stack.push(if selector_args { Ctx::Sel } else { Ctx::Raw });
                out.push_str(raw);
            }
            Token::OpenParen => {
                stack.push(Ctx::Raw);
                out.push_str(raw);
            }
            Token::OpenBracket => {
                // An attribute selector: find its end and rebuild it.
                let close = tokens[i..].iter().position(|(t, _)| matches!(t, Token::CloseBracket)).map(|k| k + i);
                let rebuilt = close.filter(|_| !minimal).and_then(|close| {
                    let inner: Vec<&(Token, &str)> = tokens[i + 1..close].iter().filter(|(t, _)| *t != Token::Whitespace).collect();
                    if inner.iter().any(|(_, r)| r.starts_with("/*")) {
                        return None;
                    }
                    let eq = inner.iter().position(|(t, _)| *t == Token::Delim('='));
                    let Some(eq) = eq else {
                        return Some(inner.iter().map(|(_, r)| *r).collect::<String>());
                    };
                    let mut name_end = eq;
                    if eq > 0 && matches!(inner[eq - 1].0, Token::Delim('~' | '|' | '^' | '$' | '*')) && eq > 1 {
                        name_end = eq - 1;
                    }
                    let name: String = inner[..name_end].iter().map(|(_, r)| *r).collect();
                    let op: String = inner[name_end..=eq].iter().map(|(_, r)| *r).collect();
                    let value = match inner.get(eq + 1).map(|(t, _)| t) {
                        Some(Token::Ident(v) | Token::String(v)) => quote(v),
                        _ => return None,
                    };
                    let flag = match inner.get(eq + 2).map(|(t, _)| t) {
                        None => String::new(),
                        Some(Token::Ident(f)) if inner.len() == eq + 3 => format!(" {f}"),
                        _ => return None,
                    };
                    Some(format!("{name}{op}{value}{flag}"))
                });
                match (rebuilt, close) {
                    (Some(text), Some(close)) => {
                        out.push('[');
                        out.push_str(&text);
                        out.push(']');
                        i = close + 1;
                        continue;
                    }
                    _ => {
                        stack.push(Ctx::Raw);
                        out.push_str(raw);
                    }
                }
            }
            _ => out.push_str(raw),
        }
        i += 1;
    }
    out
}

/// CSSOM exposes the implicit nesting selector in each alternative.
pub fn serialize_nested_selectors(source: &str) -> String {
    let mut lexer = crate::Tokenizer::new(source);
    let mut nesting = crate::Nesting::default();
    let mut out = String::new();
    let mut start = 0;
    let mut end = 0;
    let mut first = true;
    let mut leading_combinator = false;
    let mut has_parent = false;
    let mut append = |text: &str, implicit: bool| {
        if !out.is_empty() {
            out.push_str(", ");
        }
        if implicit {
            out.push_str("& ");
        }
        out.push_str(text.trim());
    };
    while let Some(token) = lexer.next_token() {
        if token == Token::Comma && nesting.is_empty() {
            append(&source[start..end], leading_combinator || !has_parent);
            start = lexer.position();
            first = true;
            leading_combinator = false;
            has_parent = false;
        } else {
            if first && token != Token::Whitespace {
                leading_combinator = matches!(token, Token::Delim('>' | '+' | '~'));
                first = false;
            }
            has_parent |= token == Token::Delim('&');
            nesting.feed(&token);
        }
        end = lexer.position();
    }
    append(&source[start..], leading_combinator || !has_parent);
    out
}

/// Parse `an+b` micro-syntax from tokens.
fn parse_nth(toks: &[Token]) -> Option<(i32, i32)> {
    // CSS Syntax 3 §6.2 `<an+b>`, from tokens.
    let mut t: &[Token] = toks;
    while let [Token::Whitespace, rest @ ..] = t { t = rest; }
    while let [rest @ .., Token::Whitespace] = t { t = rest; }
    // Integers beyond the 32-bit range are clamped (CSS Syntax 3 §4.3.12 and
    // the engines' behavior), not rejected.
    let int = |n: f64| (n.is_finite() && n.fract() == 0.0).then(|| n.clamp(-f64::from(i32::MAX), f64::from(i32::MAX)) as i32);
    let digits = |s: &str| (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse::<i32>().unwrap_or(i32::MAX));
    // The `A` part and what follows the `n` in the same token.
    let (a, rest, after): (i32, String, &[Token]) = match t {
        [Token::Ident(k)] if k.eq_ignore_ascii_case("odd") => return Some((2, 1)),
        [Token::Ident(k)] if k.eq_ignore_ascii_case("even") => return Some((2, 0)),
        [Token::Number(n, crate::NumberType::Integer)] => return Some((0, int(*n)?)),
        [Token::Dimension(n, u), after @ ..] if u.as_bytes().first().is_some_and(|c| c.eq_ignore_ascii_case(&b'n')) => (int(f64::from(*n))?, u[1..].to_ascii_lowercase(), after),
        [Token::Delim('+'), Token::Ident(k), after @ ..] | [Token::Ident(k), after @ ..] if k.as_bytes().first().is_some_and(|c| c.eq_ignore_ascii_case(&b'n')) => {
            if matches!(t.first(), Some(Token::Delim('+'))) && k.starts_with('-') { return None; }
            (1, k[1..].to_ascii_lowercase(), after)
        }
        [Token::Ident(k), after @ ..] if k.len() >= 2 && k.starts_with('-') && k.as_bytes()[1].eq_ignore_ascii_case(&b'n') => (-1, k[2..].to_ascii_lowercase(), after),
        _ => return None,
    };
    let mut after = after;
    let signless_gap = matches!(after, [Token::Whitespace, ..]);
    while let [Token::Whitespace, r @ ..] = after { after = r; }
    match rest.as_str() {
        "" => match after {
            [] => Some((a, 0)),
            [Token::Delim(sign @ ('+' | '-')), r @ ..] => {
                let mut r = r;
                while let [Token::Whitespace, x @ ..] = r { r = x; }
                match r {
                    [Token::Number(n, crate::NumberType::Integer)] if *n >= 0.0 => {
                        let b = int(*n)?;
                        Some((a, if *sign == '-' { -b } else { b }))
                    }
                    _ => None,
                }
            }
            // (A signed number token: `n +5`, `n -5`.)
            [Token::Number(n, crate::NumberType::Integer)] => Some((a, int(*n)?)),
            _ => None,
        },
        // `n-` then an unsigned integer after whitespace (`n-+1` is invalid:
        // without the whitespace the number can only carry a sign).
        "-" => match after {
            [Token::Number(n, crate::NumberType::Integer)] if *n >= 0.0 && signless_gap => Some((a, -int(*n)?)),
            _ => None,
        },
        r if r.starts_with('-') => {
            if !after.is_empty() { return None; }
            Some((a, -digits(&r[1..])?))
        }
        _ => None,
    }
}

/// The canonical serialization of `<an+b>` (CSSOM §6.7.1).
pub fn nth_css(a: i32, b: i32) -> String {
    let a_part = match a {
        0 => return b.to_string(),
        1 => "n".to_string(),
        -1 => "-n".to_string(),
        a => format!("{a}n"),
    };
    match b {
        0 => a_part,
        b if b > 0 => format!("{a_part}+{b}"),
        b => format!("{a_part}{b}"),
    }
}

/// Rewrite the `<an+b>` arguments of `:nth-*()` pseudo-classes in a
/// serialized selector to their canonical form.
pub fn canonical_nth(selector: &str) -> String {
    let lower = selector.to_ascii_lowercase();
    if !lower.contains(":nth-") {
        return selector.to_string();
    }
    let mut out = String::with_capacity(selector.len());
    let mut i = 0;
    while let Some(at) = lower[i..].find(":nth-").map(|p| p + i) {
        let Some(open) = lower[at..].find('(').map(|p| p + at) else { break };
        let name = &lower[at + 1..open];
        if !matches!(name, "nth-child" | "nth-last-child" | "nth-of-type" | "nth-last-of-type") {
            out.push_str(&selector[i..open + 1]);
            i = open + 1;
            continue;
        }
        // The argument ends at the matching parenthesis, or at ` of `.
        let mut depth = 0;
        let mut end = None;
        for (k, c) in selector[open + 1..].char_indices() {
            match c {
                '(' => depth += 1,
                ')' if depth == 0 => { end = Some(open + 1 + k); break; }
                ')' => depth -= 1,
                _ => {}
            }
        }
        let Some(end) = end else { break };
        let inner = &selector[open + 1..end];
        let (anb, of) = match inner.to_ascii_lowercase().find(" of ") {
            Some(k) => (&inner[..k], Some(&inner[k..])),
            None => (inner, None),
        };
        out.push_str(&selector[i..open + 1]);
        match parse_nth(&crate::Tokenizer::tokenize(anb)) {
            Some((a, b)) => out.push_str(&nth_css(a, b)),
            None => out.push_str(anb),
        }
        if let Some(of) = of {
            out.push_str(of);
        }
        i = end;
    }
    out.push_str(&selector[i..]);
    out
}

fn nth_matches(a: i32, b: i32, index: i32) -> bool {
    if a == 0 {
        return index == b;
    }
    let diff = i64::from(index) - i64::from(b);
    let a = i64::from(a);
    diff % a == 0 && diff / a >= 0
}

// --------------------------------------------------------------- matching

/// Dynamic document state used by `:hover`, `:active`, `:focus` and
/// `:target`. With the default (empty) state those pseudo-classes never
/// match.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MatchState {
    /// The element under the pointer; `:hover` matches it and its ancestors.
    pub hovered: Option<NodeId>,
    /// The focused element: `:focus` matches it, `:focus-within` matches
    /// it and its ancestors.
    pub focused: Option<NodeId>,
    /// The focused element also matches `:focus-visible` (it was focused
    /// from the keyboard, or it is a text-entry control).
    pub focus_visible: bool,
    /// The element being activated (mouse button down); matches it and its
    /// ancestors.
    pub active: Option<NodeId>,
    /// The id named by the URL fragment, for `:target`. (Shared: every query
    /// of a script copies this state.)
    pub target_id: Option<std::sync::Arc<str>>,
    /// The links of `scroll-target-group` containers that are current,
    /// before or after the current one (`carousel_state` bits).
    pub scroll_markers: std::sync::Arc<std::collections::HashMap<NodeId, u16>>,
    /// Links (`<a>` / `<area>` with `href`) whose destination was visited:
    /// they match `:visited` instead of `:link`.
    pub visited: std::sync::Arc<std::collections::HashSet<NodeId>>,
    /// Query containers measured by the last layout (`@container`, `cq*`
    /// units).
    pub containers: std::sync::Arc<std::collections::HashMap<NodeId, crate::container::ContainerInfo>>,
    /// The `content-visibility: auto` elements that are relevant to the
    /// user (CSS Contain 2 §4.1); the others skip their contents.
    pub content_relevant: std::sync::Arc<std::collections::HashSet<NodeId>>,
    /// The scoping root `:scope` matches: the element `querySelector(All)`,
    /// `matches` or `closest` was called on. None: the root element.
    pub scope: Option<NodeId>,
}

impl MatchState {
    /// Is `node` `ancestor` or one of its flat tree ancestors (a shadow
    /// host contains what its shadow tree contains, a slot the nodes
    /// assigned to it)?
    fn is_or_contains(doc: &Document, ancestor: Option<NodeId>, node: NodeId) -> bool {
        let Some(mut cur) = ancestor else { return false };
        loop {
            if cur == node {
                return true;
            }
            if !doc.shadow_roots.is_empty() {
                if let Some(slot) = doc.assigned_slot(cur) {
                    cur = slot;
                    continue;
                }
            }
            match doc.parent(cur) {
                Some(p) if doc.shadow_roots.is_empty() => cur = p,
                Some(p) => cur = doc.shadow_host(p).unwrap_or(p),
                None => return false,
            }
        }
    }
}

/// Matching state for one immutable document/state pass. The selector
/// lifetime prevents pointer-key reuse after a temporary AST is dropped.
/// Drop this context before mutating the DOM or changing dynamic state.
/// Temporary selector storage cannot be dropped and reused during a pass:
/// ```compile_fail
/// use rabbithole_css::selector::{Compound, Selector, SelectorMatcher};
/// use rabbithole_css::MatchState;
/// let doc = rabbithole_dom::Document::new();
/// let state = MatchState::default();
/// let matcher = SelectorMatcher::new(&doc, &state);
/// {
///     let temporary = Selector { compounds: vec![Compound::default()], combinators: vec![], pseudo_element: None };
///     matcher.matches(&temporary, 0);
/// }
/// let next = Selector { compounds: vec![Compound::default()], combinators: vec![], pseudo_element: None };
/// matcher.matches(&next, 0);
/// ```
pub struct SelectorMatcher<'d, 's> {
    doc: &'d Document,
    state: &'d MatchState,
    nth: RefCell<HashMap<(usize, NodeId), Arc<NthRanks>>>,
    cached_nodes: Cell<usize>,
    selectors: PhantomData<Cell<&'s Selector>>,
    /// Per element checked: a 63-bit filter of its class names (bit 63 set).
    /// The document cannot change while the matcher borrows it. Only
    /// matchers that style many elements use it (see
    /// [`SelectorMatcher::with_class_filter`]).
    class_bits: Option<RefCell<HashMap<NodeId, ClassNames, BuildNodeHasher>>>,
    /// Inside `:not()` / `:has()`: every link counts as unvisited, so
    /// these cannot reveal the history (Selectors 4 §10.2).
    unvisited: Cell<bool>,
    /// Matching the host part of a `::part()` rule: `::part()` itself
    /// holds (its names were checked on the part).
    part_host: Cell<bool>,
    #[cfg(test)]
    rank_builds: Cell<usize>,
}

/// A multiplicative hasher for node ids (class filter cache).
#[derive(Default, Clone, Copy)]
pub struct BuildNodeHasher;

pub struct NodeHasher(u64);

impl std::hash::BuildHasher for BuildNodeHasher {
    type Hasher = NodeHasher;
    fn build_hasher(&self) -> NodeHasher {
        NodeHasher(0)
    }
}

impl std::hash::Hasher for NodeHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(8) ^ b as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        }
    }
    fn write_usize(&mut self, n: usize) {
        self.0 = (n as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
}

fn class_hash(name: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in name.bytes() {
        h = (h ^ b as u32).wrapping_mul(0x0100_0193);
    }
    h
}

/// The filter bit of a class name.
fn class_bit(name: &str) -> u64 {
    1u64 << (class_hash(name) % 63)
}

/// The class names of an element, for the checks of many selectors.
struct ClassNames {
    /// One bit per name (see [`class_bit`]).
    bits: u64,
    /// Hash and place in the attribute of each name, by hash, when they are more than
    /// [`ClassNames::FEW`]: pages with a class per declaration put dozens on an element, the
    /// filter has all its bits set then, and each rule read the whole attribute.
    sorted: Box<[(u32, u32, u32)]>,
}

impl ClassNames {
    const FEW: usize = 6;

    fn new(attr: &str) -> ClassNames {
        let mut bits = CLASS_BITS_DONE;
        let mut names = Vec::new();
        for c in attr.split_ascii_whitespace() {
            let h = class_hash(c);
            bits |= 1u64 << (h % 63);
            names.push((h, (c.as_ptr() as usize - attr.as_ptr() as usize) as u32, c.len() as u32));
        }
        if names.len() <= Self::FEW || attr.len() > u32::MAX as usize {
            names = Vec::new();
        }
        names.sort_unstable();
        ClassNames { bits, sorted: names.into() }
    }

    fn has(&self, attr: &str, name: &str) -> bool {
        if self.sorted.is_empty() {
            return attr.split_ascii_whitespace().any(|x| x == name);
        }
        let h = class_hash(name);
        let at = self.sorted.partition_point(|t| t.0 < h);
        self.sorted[at..].iter().take_while(|t| t.0 == h).any(|t| attr.as_bytes()[t.1 as usize..(t.1 + t.2) as usize] == *name.as_bytes())
    }
}

const CLASS_BITS_DONE: u64 = 1 << 63;

struct NthRanks { indices: HashMap<NodeId, i32>, count: i32 }

impl<'d, 's> SelectorMatcher<'d, 's> {
    pub fn new(doc: &'d Document, state: &'d MatchState) -> Self {
        Self { doc, state, nth: RefCell::new(HashMap::new()), cached_nodes: Cell::new(0), selectors: PhantomData,
            class_bits: None, unvisited: Cell::new(false), part_host: Cell::new(false),
            #[cfg(test)] rank_builds: Cell::new(0) }
    }

    /// Keep per-element class filters: for matchers that match many
    /// selectors against the same elements (styling a document).
    pub fn with_class_filter(mut self) -> Self {
        self.class_bits = Some(RefCell::new(HashMap::default()));
        self
    }

    /// Does `node`, whose `class` attribute is `attr`, have every class of `c`?
    fn has_classes(&self, node: NodeId, attr: &str, c: &Compound) -> bool {
        let Some(cache) = &self.class_bits else {
            return c.classes.iter().all(|cls| attr.split_ascii_whitespace().any(|x| x == &**cls));
        };
        let mut cache = cache.borrow_mut();
        let names = cache.entry(node).or_insert_with(|| ClassNames::new(attr));
        // Most checks fail: the filter rejects them without scanning.
        let want = c.class_bits();
        names.bits & want == want && c.classes.iter().all(|cls| names.has(attr, cls))
    }

    pub fn matches(&self, selector: &'s Selector, node: NodeId) -> bool {
        match_from(selector, selector.compounds.len() - 1, self.doc, node, self.state, self)
    }

    /// [`matches_host_rule`] with this matcher's caches.
    pub fn matches_host_rule(&self, selector: &'s Selector, host: NodeId) -> bool {
        selector.compounds.len() == 1 && match_featureless_host(&selector.compounds[0], self.doc, host, self.state, self)
    }

    fn nth_index(&self, list: &'s [Selector], node: NodeId, backwards: bool) -> Option<i32> {
        let parent = self.doc.parent(node)?;
        let key = (list.as_ptr() as usize, parent);
        let existing = self.nth.borrow().get(&key).cloned();
        let ranks = if let Some(ranks) = existing { ranks } else {
            #[cfg(test)] self.rank_builds.set(self.rank_builds.get() + 1);
            let mut indices = HashMap::new();
            let mut count = 0;
            for sibling in self.doc.child_elements(parent) {
                if list.iter().any(|selector| self.matches(selector, sibling)) {
                    count += 1; indices.insert(sibling, count);
                }
            }
            let ranks = Arc::new(NthRanks { indices, count });
            // Bound auxiliary memory on pages with many unrelated filters.
            // Exceeding this budget falls back to uncached matching, preserving
            // results; no state or pointers survive this matching pass.
            if self.cached_nodes.get() + ranks.indices.len() <= 1_000_000 && self.nth.borrow().len() < 4096 {
                self.cached_nodes.set(self.cached_nodes.get() + ranks.indices.len());
                self.nth.borrow_mut().insert(key, ranks.clone());
            }
            ranks
        };
        ranks.indices.get(&node).map(|&i| if backwards { ranks.count - i + 1 } else { i })
    }
}

/// Match a selector against an element without dynamic state.
pub fn matches(sel: &Selector, doc: &Document, node: NodeId) -> bool {
    matches_with(sel, doc, node, &MatchState::default())
}

/// Match a selector against an element with the given dynamic state. Only
/// the element part of the selector is considered; a pseudo-element on the
/// selector is the caller's business.
pub fn matches_with(sel: &Selector, doc: &Document, node: NodeId, state: &MatchState) -> bool {
    SelectorMatcher::new(doc, state).matches(sel, node)
}

fn match_from<'s>(sel: &'s Selector, idx: usize, doc: &Document, node: NodeId, state: &MatchState, matcher: &SelectorMatcher<'_, 's>) -> bool {
    if !match_compound_cached(&sel.compounds[idx], doc, node, state, matcher) {
        return false;
    }
    if idx == 0 {
        return true;
    }
    let comb = sel.combinators[idx - 1];
    match comb {
        Combinator::Child => match element_parent(doc, node) {
            // Crossing from a shadow tree to its host: only `:host`
            // compounds can match the (featureless) host.
            Some((p, true)) => idx == 1 && match_featureless_host(&sel.compounds[0], doc, p, state, matcher),
            Some((p, false)) => match_from(sel, idx - 1, doc, p, state, matcher),
            None => false,
        },
        Combinator::Descendant => {
            let mut cur = element_parent(doc, node);
            while let Some((p, crossed)) = cur {
                if crossed {
                    return idx == 1 && match_featureless_host(&sel.compounds[0], doc, p, state, matcher);
                }
                if match_from(sel, idx - 1, doc, p, state, matcher) {
                    return true;
                }
                cur = element_parent(doc, p);
            }
            false
        }
        Combinator::NextSibling => match prev_element_sibling(doc, node) {
            Some(s) => match_from(sel, idx - 1, doc, s, state, matcher),
            None => false,
        },
        Combinator::SubsequentSibling => {
            let mut cur = prev_element_sibling(doc, node);
            while let Some(s) = cur {
                if match_from(sel, idx - 1, doc, s, state, matcher) {
                    return true;
                }
                cur = prev_element_sibling(doc, s);
            }
            false
        }
    }
}

/// The parent element for combinator matching, and whether it is reached
/// by crossing from a shadow tree to its host. Fragments stop the walk.
fn element_parent(doc: &Document, node: NodeId) -> Option<(NodeId, bool)> {
    let p = doc.parent(node)?;
    let el = doc.element(p)?;
    if el.tag.starts_with('#') {
        return doc.shadow_host(p).map(|h| (h, true));
    }
    Some((p, false))
}

fn compound_is_host(c: &Compound) -> bool {
    let has_host = |list: &[Selector]| list.iter().any(|s| s.compounds.len() == 1 && s.pseudo_element.is_none() && compound_is_host(&s.compounds[0]));
    c.pseudos.iter().any(|p| match p {
        Pseudo::Host(_) | Pseudo::HostContext(_) => true,
        Pseudo::Is(l) | Pseudo::Where(l) | Pseudo::Not(l) => has_host(l),
        Pseudo::Nesting(l) => has_host(l),
        _ => false,
    })
}

/// Does a compound of a shadow tree's rule match its host, which is
/// featureless there (Selectors 4 §3.6.1)? Only `:host`, `:host()`,
/// `:host-context()`, logical combinations of them and `:has()` beside
/// them can match it.
fn match_featureless_host<'s>(c: &'s Compound, doc: &Document, host: NodeId, state: &MatchState, matcher: &SelectorMatcher<'_, 's>) -> bool {
    doc.shadow_root(host).is_some() && featureless_compound(c, doc, host, state, matcher) == Some(true)
}

/// `:host-context()`: an inclusive shadow-including ancestor of the host
/// matches one of the arguments.
fn host_context_matches<'s>(list: &'s [Selector], doc: &Document, host: NodeId, matcher: &SelectorMatcher<'_, 's>) -> bool {
    let mut cur = Some(host);
    while let Some(n) = cur {
        if doc.element(n).map(|e| !e.tag.starts_with('#')).unwrap_or(false) && list.iter().any(|s| matcher.matches(s, n)) {
            return true;
        }
        cur = doc.shadow_including_parent(n);
    }
    false
}

/// `featureless_compound` of a selector argument: complex selectors need
/// the host's tree, which a shadow tree's rules cannot see.
fn featureless_selector<'s>(sel: &'s Selector, doc: &Document, host: NodeId, state: &MatchState, matcher: &SelectorMatcher<'_, 's>) -> Option<bool> {
    if sel.compounds.len() != 1 || sel.pseudo_element.is_some() {
        return None;
    }
    featureless_compound(&sel.compounds[0], doc, host, state, matcher)
}

/// Whether the featureless host matches the compound; `None` when the
/// compound cannot match a featureless element at all (it has features
/// such as a type, class or attribute, or nothing that selects a host),
/// which no negation turns into a match.
fn featureless_compound<'s>(c: &'s Compound, doc: &Document, host: NodeId, state: &MatchState, matcher: &SelectorMatcher<'_, 's>) -> Option<bool> {
    if c.tag.is_some() || c.id.is_some() || !c.classes.is_empty() || !c.attrs.is_empty() {
        return None;
    }
    // A default namespace supplies an implicit universal selector. The
    // host pseudo-classes themselves match without that type selector.
    if c.namespace.is_some() && c.pseudos.iter().any(|p| !matches!(p, Pseudo::Host(_) | Pseudo::HostContext(_))) {
        return None;
    }
    let mut hostish = false;
    let mut ok = true;
    let match_one = |list: &'s [Selector]| list.iter().filter_map(|s| featureless_selector(s, doc, host, state, matcher)).max();
    for p in &c.pseudos {
        // (What follows `::part()` is the part's: see `matches_part`.)
        if matcher.part_host.get() && matches!(p, Pseudo::Part(_)) {
            break;
        }
        match p {
            Pseudo::Host(list) => {
                hostish = true;
                ok &= list.is_empty() || list.iter().any(|s| matcher.matches(s, host));
            }
            Pseudo::HostContext(list) => {
                hostish = true;
                ok &= host_context_matches(list, doc, host, matcher);
            }
            Pseudo::Is(list) | Pseudo::Where(list) => {
                ok &= match_one(list)?;
                hostish = true;
            }
            Pseudo::Nesting(list) => {
                ok &= match_one(list)?;
                hostish = true;
            }
            Pseudo::Not(list) => {
                let rs: Vec<Option<bool>> = list.iter().map(|s| featureless_selector(s, doc, host, state, matcher)).collect();
                if rs.contains(&None) {
                    return None;
                }
                ok &= !rs.contains(&Some(true));
                hostish = true;
            }
            Pseudo::Has(list) => {
                // Relative to the host, the shadow tree holds its descendants.
                let root = doc.shadow_root(host)?;
                ok &= relative_list_matches(list, root, matcher);
            }
            _ => return None,
        }
    }
    hostish.then_some(ok)
}

/// Does `sel` (a rule of a shadow tree whose last compound carries
/// `::slotted(...)`) match `node`, slotted into `slot`?
pub fn matches_slotted(sel: &Selector, doc: &Document, node: NodeId, slot: NodeId, state: &MatchState) -> bool {
    let Some(last) = sel.compounds.last() else { return false };
    let Some(arg) = last.pseudos.iter().find_map(|p| match p {
        Pseudo::Slotted(l) => Some(l),
        _ => None,
    }) else {
        return false;
    };
    if !arg.iter().any(|s| matches_with(s, doc, node, state)) {
        return false;
    }
    // Alone (`::slotted(a)`), it asks nothing of the slot.
    if sel.compounds.len() == 1 && last.pseudos.len() == 1 && last.tag.is_none() && last.namespace.is_none()
        && last.id.is_none() && last.classes.is_empty() && last.attrs.is_empty() {
        return true;
    }
    let mut host_part = sel.clone();
    if let Some(c) = host_part.compounds.last_mut() {
        c.pseudos = c.pseudos.iter().filter(|p| !matches!(p, Pseudo::Slotted(_))).cloned().collect();
    }
    host_part.pseudo_element = None;
    matches_with(&host_part, doc, slot, state)
}

/// Is this selector's subject a shadow host (`:host...` in its last
/// compound)?
pub fn is_host_selector(sel: &Selector) -> bool {
    sel.compounds.last().is_some_and(|c| c.pseudos.iter().any(|p| matches!(p, Pseudo::Host(_) | Pseudo::HostContext(_))))
}

/// A logical or nesting selector can have both host and ordinary branches.
pub fn may_match_host(sel: &Selector) -> bool {
    sel.compounds.len() == 1 && compound_is_host(&sel.compounds[0])
}

/// Does a `:host` rule of `host`'s shadow tree (see [`is_host_selector`])
/// match the host? There the host is featureless and has no ancestors.
pub fn matches_host_rule(sel: &Selector, doc: &Document, host: NodeId, state: &MatchState) -> bool {
    SelectorMatcher::new(doc, state).matches_host_rule(sel, host)
}

/// Does a selector use, after `::part()`, a logical combination whose
/// arguments are not pseudo-classes alone (`::part(x):is(ul)`)? Those
/// arguments cannot match the part: forgiving lists drop them, and
/// `@supports selector()` reports the selector unsupported.
pub fn has_invalid_after_part(sel: &Selector) -> bool {
    sel.compounds.iter().any(|c| {
        let Some(at) = c.pseudos.iter().position(|p| matches!(p, Pseudo::Part(_))) else { return false };
        c.pseudos[at + 1..].iter().any(|p| !allowed_after_part(p, true))
    })
}

/// May a pseudo-class follow `::part()`? Not the structural ones nor those
/// matching on tree information (CSS Shadow Parts §4.2); `:not()` takes
/// only allowed arguments. `strict`: the arguments of the forgiving
/// `:is()` / `:where()` too.
fn allowed_after_part(p: &Pseudo, strict: bool) -> bool {
    let compound_ok = |sel: &Selector| {
        sel.compounds.len() == 1
            && sel.pseudo_element.is_none()
            && sel.compounds.iter().all(|k| k.tag.is_none() && k.id.is_none() && k.classes.is_empty() && k.attrs.is_empty() && k.pseudos.iter().all(|q| allowed_after_part(q, strict)))
    };
    match p {
        Pseudo::Root | Pseudo::FirstChild | Pseudo::LastChild | Pseudo::OnlyChild | Pseudo::FirstOfType | Pseudo::LastOfType | Pseudo::OnlyOfType
        | Pseudo::Empty | Pseudo::NthChild(..) | Pseudo::NthLastChild(..) | Pseudo::NthChildOf(..) | Pseudo::NthLastChildOf(..)
        | Pseudo::NthOfType(..) | Pseudo::NthLastOfType(..) | Pseudo::Has(_) | Pseudo::Scope | Pseudo::Host(_) | Pseudo::HostContext(_)
        | Pseudo::Slotted(_) | Pseudo::Part(_) => false,
        Pseudo::Not(l) => l.iter().all(compound_ok),
        Pseudo::Is(l) | Pseudo::Where(l) => !strict || l.iter().all(compound_ok),
        _ => true,
    }
}

/// Is this a `::part()` selector (in its last compound)?
pub fn is_part_selector(sel: &Selector) -> bool {
    sel.compounds.last().is_some_and(|c| c.pseudos.iter().any(|p| matches!(p, Pseudo::Part(_))))
}

#[cold]
fn matches_modal(doc: &Document, node: NodeId) -> bool {
    doc.is_modal(node) || doc.is_fullscreen(node)
}

/// The names under which `host` exports the parts its shadow tree knows as
/// `names` (the `exportparts` attribute, CSS Shadow Parts §3.2).
pub fn exported_parts<'a>(exportparts: &'a str, names: &[&str]) -> Vec<&'a str> {
    let mut out = Vec::new();
    for entry in exportparts.split(',') {
        let mut sides = entry.split(':').map(|s| s.trim_matches(|c: char| c.is_ascii_whitespace()));
        let (Some(inner), outer, None) = (sides.next(), sides.next(), sides.next()) else { continue };
        let outer = outer.unwrap_or(inner);
        if !outer.is_empty() && names.contains(&inner) && !out.contains(&outer) {
            out.push(outer);
        }
    }
    out
}

/// Does a `::part()` rule (see [`is_part_selector`]) match `node`, which
/// `host` knows by the part names `parts`? Every name of the selector must
/// be among them, what precedes `::part()` must match the host and what
/// follows it the element.
pub fn matches_part<'s>(matcher: &SelectorMatcher<'_, 's>, sel: &'s Selector, doc: &Document, node: NodeId, parts: &[&str], host: NodeId, own_tree: bool) -> bool {
    let Some((at, names)) = sel.compounds.last().and_then(|c| c.pseudos.iter().enumerate().find_map(|(at, p)| match p {
        Pseudo::Part(n) => Some((at, n)),
        _ => None,
    })) else {
        return false;
    };
    if !names.iter().all(|n| parts.contains(&n.as_str())) {
        return false;
    }
    let after = &sel.compounds[sel.compounds.len() - 1].pseudos[at + 1..];
    if !after.is_empty() {
        let own = Compound { pseudos: after.into(), ..Default::default() };
        if !match_compound_with(&own, doc, node, matcher.state) {
            return false;
        }
    }
    // `:host::part()` selects the parts of the rule's own host, from its
    // shadow tree (where the host is featureless); from the host's tree,
    // `:host` cannot match the host.
    let host_rule = sel.compounds.last().is_some_and(compound_is_host);
    if host_rule != own_tree {
        return false;
    }
    let saved = matcher.part_host.replace(true);
    let r = if own_tree {
        sel.compounds.len() == 1 && match_featureless_host(&sel.compounds[0], doc, host, matcher.state, matcher)
    } else {
        match_from(sel, sel.compounds.len() - 1, doc, host, matcher.state, matcher)
    };
    matcher.part_host.set(saved);
    r
}

/// Is this a `::slotted()` selector?
pub fn is_slotted_selector(sel: &Selector) -> bool {
    sel.compounds.last().map(|c| c.pseudos.iter().any(|p| matches!(p, Pseudo::Slotted(_)))).unwrap_or(false)
}

fn prev_element_sibling(doc: &Document, node: NodeId) -> Option<NodeId> {
    let mut cur = doc.node(node).prev_sibling;
    while let Some(s) = cur {
        if doc.element(s).is_some() {
            return Some(s);
        }
        cur = doc.node(s).prev_sibling;
    }
    None
}

fn next_element_sibling(doc: &Document, node: NodeId) -> Option<NodeId> {
    let mut cur = doc.node(node).next_sibling;
    while let Some(s) = cur {
        if doc.element(s).is_some() {
            return Some(s);
        }
        cur = doc.node(s).next_sibling;
    }
    None
}

fn child_index(doc: &Document, node: NodeId, of_type: bool, from_end: bool) -> i32 {
    let tag = doc.tag(node);
    // (An element type is a local name in a namespace.)
    let ns = doc.element(node).map(|e| &e.ns);
    let mut i = 1;
    let mut cur = if from_end { next_element_sibling(doc, node) } else { prev_element_sibling(doc, node) };
    while let Some(s) = cur {
        if !of_type || (doc.tag(s) == tag && doc.element(s).map(|e| &e.ns) == ns) {
            i += 1;
        }
        cur = if from_end { next_element_sibling(doc, s) } else { prev_element_sibling(doc, s) };
    }
    i
}

/// Does an attribute selector (without namespace) match the value `v`
/// (`None` = attribute absent)? For incremental restyle: comparing the
/// match of an attribute's old and new values.
pub fn attr_value_matches(a: &AttrSelector, v: Option<&str>) -> bool {
    let Some(v) = v else { return false };
    a.op == AttrOp::Exists
        || if a.case_insensitive || a.html_case_insensitive {
            attr_op_matches_ci(&a.op, v, &a.value)
        } else {
            attr_op_matches(&a.op, v, &a.value)
        }
}

/// Compare an attribute value `v` with a selector's `want` by `op`.
/// [`attr_op_matches`] ignoring ASCII case, without lower-cased copies.
fn attr_op_matches_ci(op: &AttrOp, v: &str, want: &str) -> bool {
    let (vb, wb) = (v.as_bytes(), want.as_bytes());
    let starts = |s: &[u8]| s.len() >= wb.len() && s[..wb.len()].eq_ignore_ascii_case(wb);
    match op {
        AttrOp::Exists => true,
        AttrOp::Equals => vb.eq_ignore_ascii_case(wb),
        AttrOp::Includes => v.split_ascii_whitespace().any(|x| x.eq_ignore_ascii_case(want)),
        AttrOp::ClassPrefix => v.split_ascii_whitespace().any(|x| {
            let bytes = x.as_bytes();
            starts(bytes) && bytes.get(wb.len()).is_some_and(|&ch| ch != b'-')
        }),
        AttrOp::DashMatch => vb.eq_ignore_ascii_case(wb) || (starts(vb) && vb.get(wb.len()) == Some(&b'-')),
        AttrOp::Prefix => !wb.is_empty() && starts(vb),
        AttrOp::Suffix => !wb.is_empty() && vb.len() >= wb.len() && vb[vb.len() - wb.len()..].eq_ignore_ascii_case(wb),
        AttrOp::Substring => !wb.is_empty() && vb.len() >= wb.len() && vb.windows(wb.len()).any(|w| w.eq_ignore_ascii_case(wb)),
    }
}

fn attr_op_matches(op: &AttrOp, v: &str, want: &str) -> bool {
    match op {
        AttrOp::Exists => true,
        AttrOp::Equals => v == want,
        AttrOp::Includes => v.split_ascii_whitespace().any(|x| x == want),
        AttrOp::ClassPrefix => v.split_ascii_whitespace().any(|x| {
            x.strip_prefix(want).is_some_and(|tail| !tail.is_empty() && !tail.starts_with('-'))
        }),
        AttrOp::DashMatch => v == want || (v.starts_with(want) && v[want.len()..].starts_with('-')),
        AttrOp::Prefix => !want.is_empty() && v.starts_with(want),
        AttrOp::Suffix => !want.is_empty() && v.ends_with(want),
        AttrOp::Substring => !want.is_empty() && v.contains(want),
    }
}

pub fn match_compound(c: &Compound, doc: &Document, node: NodeId) -> bool {
    match_compound_with(c, doc, node, &MatchState::default())
}

pub fn match_compound_with(c: &Compound, doc: &Document, node: NodeId, state: &MatchState) -> bool {
    match_compound_cached(c, doc, node, state, &SelectorMatcher::new(doc, state))
}

fn match_compound_cached<'s>(c: &'s Compound, doc: &Document, node: NodeId, state: &MatchState, matcher: &SelectorMatcher<'_, 's>) -> bool {
    let el = match doc.element(node) {
        Some(e) => e,
        None => return false,
    };
    if c.namespace.as_deref().is_some_and(|uri| el.ns.uri().unwrap_or("") != uri) { return false; }
    if let Some(t) = &c.tag {
        // Selectors are lower-cased; SVG / XML elements keep their case
        // (`linearGradient`, `Foo`), so compare without ASCII case.
        if &**t != "*" && **t != *el.tag && !el.tag.eq_ignore_ascii_case(t) {
            return false;
        }
    }
    if let Some(id) = &c.id {
        if el.id() != Some(&**id) {
            return false;
        }
    }
    if !c.classes.is_empty() {
        let class_attr = match el.attr("class") {
            Some(v) => v,
            None => return false,
        };
        if !matcher.has_classes(node, class_attr, c) {
            return false;
        }
    }
    for a in &c.attrs {
        // The name of an attribute selector is lowercased only for an HTML
        // element in an HTML document (Selectors 4 §6.3).
        let html_el = doc.is_html && el.ns == rabbithole_dom::Namespace::Html;
        let sel_name: &str = match &a.exact_name {
            Some(exact) if !html_el => exact,
            _ => &a.name,
        };
        // The HTML list of case-insensitive values applies to attributes
        // without a namespace only.
        let value_ci = |no_ns: bool| a.case_insensitive || (a.html_case_insensitive && html_el && no_ns);
        let matches_value = |v: &str, ci: bool| a.op == AttrOp::Exists || if ci {
            attr_op_matches_ci(&a.op, v, &a.value)
        } else {
            attr_op_matches(&a.op, v, &a.value)
        };
        let ok = if a.any_namespace || a.namespace.is_some() {
            el.attrs.iter().any(|(name, value)| {
                let ns = doc.attr_namespace(node, name);
                if !a.any_namespace && ns.unwrap_or("") != a.namespace.as_deref().unwrap_or("") { return false; }
                let local = if ns.is_some() { name.rsplit(':').next().unwrap_or(name) } else { name };
                local == sel_name && matches_value(value, value_ci(ns.is_none()))
            })
        } else {
            el.attr(sel_name).is_some_and(|v| matches_value(v, value_ci(true)) && doc.attr_namespace(node, sel_name).is_none())
        };
        if !ok {
            return false;
        }
    }
    // Structural pseudo-classes count siblings whether or not there is a
    // parent element: the root element is its only child (Selectors 4).
    for p in &c.pseudos {
        // (What follows `::part()` is the part's: see `matches_part`.)
        if matcher.part_host.get() && matches!(p, Pseudo::Part(_)) {
            break;
        }
        let ok = match p {
            Pseudo::Root => doc.parent(node).map(|p| matches!(doc.node(p).data, NodeData::Document)).unwrap_or(false),
            Pseudo::FirstChild => prev_element_sibling(doc, node).is_none(),
            Pseudo::LastChild => next_element_sibling(doc, node).is_none(),
            Pseudo::OnlyChild => prev_element_sibling(doc, node).is_none() && next_element_sibling(doc, node).is_none(),
            Pseudo::FirstOfType => child_index(doc, node, true, false) == 1,
            Pseudo::LastOfType => child_index(doc, node, true, true) == 1,
            Pseudo::OnlyOfType => child_index(doc, node, true, false) == 1 && child_index(doc, node, true, true) == 1,
            // No element children and no text (empty text nodes don't count).
            Pseudo::Empty => doc.children(node).all(|ch| match &doc.node(ch).data {
                NodeData::Comment(_) => true,
                NodeData::Text(t) => t.is_empty(),
                _ => false,
            }),
            Pseudo::AnyLink => matches!(el.tag.as_str(), "a" | "area") && el.attr("href").is_some(),
            Pseudo::Link => matches!(el.tag.as_str(), "a" | "area") && el.attr("href").is_some() && (matcher.unvisited.get() || !state.visited.contains(&node)),
            Pseudo::NthChild(a, b) => nth_matches(*a, *b, child_index(doc, node, false, false)),
            Pseudo::NthLastChild(a, b) => nth_matches(*a, *b, child_index(doc, node, false, true)),
            Pseudo::NthChildOf(a, b, list) | Pseudo::NthLastChildOf(a, b, list) => {
                if *a == 1 && *b <= 1 {
                    // Every positive filtered rank matches n / n+1. This
                    // common nested filter needs no sibling scan at all.
                    list.iter().any(|selector| matcher.matches(selector, node))
                } else if *a == 0 && *b <= 0 { false } else {
                    matcher.nth_index(list, node, matches!(p, Pseudo::NthLastChildOf(..)))
                        .is_some_and(|index| nth_matches(*a, *b, index))
                }
            }
            Pseudo::NthOfType(a, b) => nth_matches(*a, *b, child_index(doc, node, true, false)),
            Pseudo::Not(list) => {
                let saved = matcher.unvisited.replace(true);
                let r = !list.iter().any(|s| matcher.matches(s, node));
                matcher.unvisited.set(saved);
                r
            }
            Pseudo::Is(list) | Pseudo::Where(list) => list.iter().any(|s| matcher.matches(s, node)),
            Pseudo::Nesting(list) => list.iter().any(|s| s.pseudo_element.is_none() && matcher.matches(s, node)),
            Pseudo::NthLastOfType(a, b) => nth_matches(*a, *b, child_index(doc, node, true, true)),
            Pseudo::Has(list) => relative_list_matches(list, node, matcher),
            Pseudo::Lang(ranges) => match element_language(doc, node) {
                Some(tag) => ranges.iter().any(|r| lang_range_matches(r, &tag)),
                None => false,
            },
            Pseudo::Dir(rtl) => is_rtl(doc, node) == *rtl,
            Pseudo::Heading(levels) => match doc.element(node) {
                Some(e) if e.ns == rabbithole_dom::Namespace::Html && e.tag.len() == 2 && e.tag.starts_with('h') && (b'1'..=b'6').contains(&e.tag.as_bytes()[1]) => {
                    levels.is_empty() || levels.contains(&heading_level(doc, node, (e.tag.as_bytes()[1] - b'0') as i32))
                }
                _ => false,
            },
            Pseudo::Enabled | Pseudo::Disabled => {
                let disabled = match el.tag.as_str() {
                    "input" | "button" | "select" | "textarea" | "fieldset" => Some(is_disabled_control(doc, node)),
                    // An option or optgroup is also disabled by a disabled
                    // select ancestor or a disabled fieldset (HTML
                    // "selector-disabled").
                    "optgroup" => Some(el.attr("disabled").is_some() || in_disabled_select(doc, node)),
                    "option" => Some(el.attr("disabled").is_some()
                        || doc.parent(node).is_some_and(|p| doc.is_element(p, "optgroup") && doc.attr(p, "disabled").is_some())
                        || in_disabled_select(doc, node)),
                    _ => None,
                };
                disabled == Some(matches!(p, Pseudo::Disabled))
            }
            // Checkboxes and radio buttons by checkedness; options by
            // selectedness.
            Pseudo::Checked => match el.tag.as_str() {
                "input" => el.attr("type").map(|t| t.eq_ignore_ascii_case("checkbox") || t.eq_ignore_ascii_case("radio")).unwrap_or(false) && doc.is_checked(node),
                "option" => doc.is_option_selected(node),
                _ => false,
            },
            Pseudo::Indeterminate => match el.tag.as_str() {
                "input" => {
                    let t = input_type(el);
                    (t == "checkbox" && el.attr("data-rh-indeterminate").is_some()) || (t == "radio" && radio_group_unchecked(doc, node))
                }
                "progress" => parse_num(el.attr("value")).is_none(),
                _ => false,
            },
            Pseudo::PlaceholderShown => {
                matches!(el.tag.as_str(), "input" | "textarea")
                    && el.attr("placeholder").is_some()
                    && (el.tag == "textarea" || is_text_input(&input_type(el)))
                    && control_value_of(doc, node).is_empty()
            }
            Pseudo::Required => is_requirable(el) && el.attr("required").is_some(),
            Pseudo::Optional => is_requirable(el) && el.attr("required").is_none(),
            Pseudo::ReadWrite => is_read_write(doc, node),
            Pseudo::ReadOnly => !is_read_write(doc, node),
            Pseudo::Valid | Pseudo::Invalid => {
                let (candidate, invalid) = match el.tag.as_str() {
                    "form" | "fieldset" => (true, doc.descendants(node).skip(1).any(|d| is_invalid_control(doc, d))),
                    _ => (is_validation_candidate(doc, node), is_invalid_control(doc, node)),
                };
                candidate && (invalid == matches!(p, Pseudo::Invalid))
            }
            Pseudo::State(name) => el.attr(STATES_ATTR).is_some_and(|v| v.split('\u{1f}').any(|s| s == name)),
            Pseudo::UserValid | Pseudo::UserInvalid => {
                el.attr(USER_VALIDITY_ATTR).is_some()
                    && matches!(el.tag.as_str(), "input" | "textarea" | "select")
                    && is_validation_candidate(doc, node)
                    && (is_invalid_control(doc, node) == matches!(p, Pseudo::UserInvalid))
            }
            Pseudo::InRange | Pseudo::OutOfRange => match range_state(doc, node) {
                Some(out) => out == matches!(p, Pseudo::OutOfRange),
                None => false,
            },
            Pseudo::Default => match el.tag.as_str() {
                "input" => {
                    let t = input_type(el);
                    (matches!(t.as_str(), "checkbox" | "radio") && el.attr("checked").is_some()) || (matches!(t.as_str(), "submit" | "image") && is_default_button(doc, node))
                }
                "button" => is_default_button(doc, node),
                "option" => el.attr("selected").is_some(),
                _ => false,
            },
            Pseudo::Open => matches!(el.tag.as_str(), "details" | "dialog") && el.attr("open").is_some(),
            // (A fullscreen element matches too: HTML §4.16.3.)
            Pseudo::Modal => !doc.top_layer.is_empty() && matches_modal(doc, node),
            Pseudo::PopoverOpen => doc.popover_open(node),
            Pseudo::Fullscreen => doc.is_fullscreen(node),
            Pseudo::NeverState => false,
            Pseudo::ScrollMarker(bit) => state.scroll_markers.get(&node).is_some_and(|s| s & bit != 0),
            Pseudo::ActiveViewTransition => doc.view_transition_types().is_some() && doc.html_element() == Some(node),
            Pseudo::ActiveViewTransitionType(types) => {
                doc.html_element() == Some(node)
                    // (`none` and `-ua-` types are reserved: they never
                    // match, CSS View Transitions 2 §types.)
                    && doc.view_transition_types().is_some_and(|active| types.iter()
                        .filter(|t| !t.eq_ignore_ascii_case("none") && !t.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("-ua-")))
                        .any(|t| active.contains(t)))
            }
            Pseudo::Scope => match state.scope {
                Some(scope) => node == scope,
                None => doc.parent(node).map(|p| matches!(doc.node(p).data, NodeData::Document)).unwrap_or(false),
            },
            Pseudo::Hover => MatchState::is_or_contains(doc, state.hovered, node),
            Pseudo::Active => MatchState::is_or_contains(doc, state.active, node),
            Pseudo::Focus => state.focused.is_some_and(|focused| {
                focused == node || doc.shadow_root(node).is_some_and(|root| doc.is_shadow_including_inclusive_ancestor(root, focused))
            }),
            Pseudo::FocusVisible => state.focus_visible && state.focused == Some(node),
            Pseudo::FocusWithin => MatchState::is_or_contains(doc, state.focused, node),
            Pseudo::Target => match (&state.target_id, el.id()) {
                // (The document's: no element out of it or in a shadow tree.)
                (Some(t), Some(id)) => **t == *id && doc.is_connected(node) && doc.containing_shadow_root(node).is_none(),
                _ => false,
            },
            Pseudo::Visited => !matcher.unvisited.get() && matches!(el.tag.as_str(), "a" | "area") && el.attr("href").is_some() && state.visited.contains(&node),
            // Only the featureless host of the stylesheet's shadow tree
            // matches these, never an ordinary candidate in that tree.
            Pseudo::Host(_) | Pseudo::HostContext(_) => false,
            Pseudo::Slotted(_) => false,
            Pseudo::Part(_) => matcher.part_host.get(),
            Pseudo::Defined => doc.is_defined(node),
            Pseudo::Never => false,
        };
        if !ok {
            return false;
        }
    }
    true
}

fn input_type(el: &rabbithole_dom::ElementData) -> String {
    el.attr("type").map(|t| t.trim().to_ascii_lowercase()).unwrap_or_else(|| "text".into())
}

const KNOWN_INPUT_TYPES: &[&str] = &[
    "hidden", "text", "search", "tel", "url", "email", "password", "date", "month", "week", "time", "datetime-local", "number", "range", "color", "checkbox", "radio", "file",
    "submit", "image", "reset", "button",
];

/// Text-entry input types (an unknown type is `text`).
fn is_text_input(t: &str) -> bool {
    matches!(t, "text" | "search" | "url" | "tel" | "email" | "password" | "number") || !KNOWN_INPUT_TYPES.contains(&t)
}

fn control_value_of(doc: &Document, node: NodeId) -> String {
    if doc.is_element(node, "textarea") {
        return doc.control_value(node).map(str::to_string).unwrap_or_else(|| doc.text_content(node));
    }
    doc.control_value(node).unwrap_or("").to_string()
}

/// Elements `required` applies to.
fn is_requirable(el: &rabbithole_dom::ElementData) -> bool {
    match el.tag.as_str() {
        "select" | "textarea" => true,
        "input" => !matches!(input_type(el).as_str(), "hidden" | "range" | "color" | "submit" | "image" | "reset" | "button"),
        _ => false,
    }
}

fn is_disabled_control(doc: &Document, node: NodeId) -> bool {
    if doc.attr(node, "disabled").is_some() {
        return true;
    }
    // Inside a disabled fieldset (but not inside its first legend).
    let mut child = node;
    let mut cur = doc.parent(node);
    while let Some(p) = cur {
        if doc.is_element(p, "fieldset") && doc.attr(p, "disabled").is_some() {
            let first_legend = doc.child_elements(p).find(|&c| doc.is_element(c, "legend"));
            if first_legend != Some(child) {
                return true;
            }
        }
        child = p;
        cur = doc.parent(p);
    }
    false
}

/// Is the nearest `select` ancestor of an option or optgroup disabled
/// (itself or by a disabled fieldset)?
fn in_disabled_select(doc: &Document, node: NodeId) -> bool {
    let mut cur = doc.parent(node);
    while let Some(p) = cur {
        if doc.is_element(p, "select") {
            return is_disabled_control(doc, p);
        }
        cur = doc.parent(p);
    }
    false
}

fn is_read_write(doc: &Document, node: NodeId) -> bool {
    let Some(el) = doc.element(node) else { return false };
    match el.tag.as_str() {
        "textarea" => el.attr("readonly").is_none() && !is_disabled_control(doc, node),
        "input" => {
            let t = input_type(el);
            let mutable = is_text_input(&t) || matches!(t.as_str(), "date" | "month" | "week" | "time" | "datetime-local");
            mutable && el.attr("readonly").is_none() && !is_disabled_control(doc, node)
        }
        _ => doc.editing_host(node).is_some(),
    }
}

/// Submittable elements that take part in constraint validation.
fn is_validation_candidate(doc: &Document, node: NodeId) -> bool {
    let Some(el) = doc.element(node) else { return false };
    let ok = match el.tag.as_str() {
        "select" | "textarea" => true,
        "button" => !matches!(el.attr("type").map(|t| t.trim().to_ascii_lowercase()).as_deref(), Some("button" | "reset")),
        "input" => !matches!(input_type(el).as_str(), "hidden" | "reset" | "button"),
        _ => false,
    };
    if !ok || is_disabled_control(doc, node) {
        return false;
    }
    if matches!(el.tag.as_str(), "input" | "textarea") && el.attr("readonly").is_some() {
        return false;
    }
    let mut cur = doc.parent(node);
    while let Some(p) = cur {
        if doc.is_element(p, "datalist") {
            return false;
        }
        cur = doc.parent(p);
    }
    true
}

fn parse_num(v: Option<&str>) -> Option<f64> {
    v.and_then(|v| v.trim().parse::<f64>().ok()).filter(|v| v.is_finite())
}

/// `Some(out_of_range)` for inputs with a range limitation.
/// `:in-range` (`Some(false)`) / `:out-of-range` (`Some(true)`): inputs
/// whose type has a range limitation (a minimum or maximum) and that are
/// candidates for constraint validation; out of range when suffering from
/// an underflow or overflow (time inputs with min > max have a reversed
/// range).
fn range_state(doc: &Document, node: NodeId) -> Option<bool> {
    use rabbithole_dom::input_value as iv;
    let el = doc.element(node)?;
    if el.tag != "input" || el.ns != rabbithole_dom::Namespace::Html {
        return None;
    }
    let t = iv::input_type_keyword(el.attr("type"));
    if !iv::has_numeric_value(t) {
        return None;
    }
    let attr = |name: &str| el.attr(name).map(str::to_string);
    let (min, max) = (iv::minimum(t, &attr), iv::maximum(t, &attr));
    if min.is_none() && max.is_none() {
        return None;
    }
    if !is_validation_candidate(doc, node) {
        return None;
    }
    let value = iv::sanitize(t, doc.control_value(node).unwrap_or(""), &attr);
    let Some(v) = iv::string_to_number(t, &value) else { return Some(false) };
    if let (Some(lo), Some(hi)) = (min, max) {
        if t == "time" && lo > hi {
            return Some(v > hi && v < lo);
        }
    }
    Some(min.is_some_and(|m| v < m) || max.is_some_and(|m| v > m))
}

/// The internal attribute marking a control's user validity as set.
pub const USER_VALIDITY_ATTR: &str = "data-rh-user-validity";
/// A text control the user edited and has not left yet: its user validity
/// is set on blur.
pub const USER_EDITED_ATTR: &str = "data-rh-user-edited";
/// The custom states of a custom element (`ElementInternals.states`),
/// separated by U+001F; read by `:state()`.
pub const STATES_ATTR: &str = "data-rh-states";

/// Does the control suffer from a constraint violation (a validation
/// candidate that is not valid)?
pub fn control_is_invalid(doc: &Document, node: NodeId) -> bool {
    is_validation_candidate(doc, node) && is_invalid_control(doc, node)
}

fn is_invalid_control(doc: &Document, node: NodeId) -> bool {
    if !is_validation_candidate(doc, node) {
        return false;
    }
    let Some(el) = doc.element(node) else { return false };
    if el.attr("data-rh-custom-validity").is_some_and(|m| !m.is_empty()) {
        return true;
    }
    match el.tag.as_str() {
        "textarea" => el.attr("required").is_some() && control_value_of(doc, node).is_empty(),
        "select" => {
            if el.attr("required").is_none() || el.attr("multiple").is_some() {
                return el.attr("required").is_some() && !doc.select_options(node).into_iter().any(|o| doc.is_option_selected(o));
            }
            // A required single select showing its placeholder option
            // (first option, empty value) is invalid.
            let options = doc.select_options(node);
            let shown = options.iter().copied().find(|&o| doc.is_option_selected(o));
            let size = parse_num(el.attr("size")).unwrap_or(1.0);
            match shown {
                None => true,
                Some(o) => {
                    size <= 1.0
                        && Some(o) == options.first().copied()
                        && doc.attr(o, "value").map(|v| v.is_empty()).unwrap_or_else(|| doc.text_content(o).trim().is_empty())
                }
            }
        }
        "input" => {
            let t = input_type(el);
            let required = el.attr("required").is_some();
            if t == "checkbox" {
                return required && !doc.is_checked(node);
            }
            if t == "radio" {
                return required && radio_group_unchecked(doc, node);
            }
            let v = doc.control_value(node).unwrap_or("");
            if v.is_empty() {
                return required && !matches!(t.as_str(), "range" | "color" | "submit" | "image");
            }
            match t.as_str() {
                "email" => {
                    let check = |a: &str| {
                        let a = a.trim();
                        let (local, domain) = a.split_once('@').unwrap_or(("", ""));
                        !local.is_empty() && !domain.is_empty() && !domain.contains('@') && !domain.starts_with('.') && !domain.ends_with('.') && !a.contains(char::is_whitespace)
                    };
                    if el.attr("multiple").is_some() {
                        !v.split(',').all(check)
                    } else {
                        !check(v)
                    }
                }
                "url" => !v
                    .split_once(':')
                    .is_some_and(|(scheme, _)| scheme.starts_with(|c: char| c.is_ascii_alphabetic()) && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))),
                "number" | "range" | "date" | "month" | "week" | "time" | "datetime-local" => range_state(doc, node) == Some(true),
                _ => false,
            }
        }
        _ => false,
    }
}

/// A radio button whose group (same name, same form or tree) has no
/// checked button.
fn radio_group_unchecked(doc: &Document, node: NodeId) -> bool {
    if doc.is_checked(node) {
        return false;
    }
    let Some(name) = doc.attr(node, "name").filter(|n| !n.is_empty()) else { return true };
    let mut root = node;
    while let Some(p) = doc.parent(root) {
        root = p;
        if doc.is_element(p, "form") {
            break;
        }
    }
    !doc.descendants(root).any(|d| {
        doc.is_element(d, "input") && doc.attr(d, "type").is_some_and(|t| t.trim().eq_ignore_ascii_case("radio")) && doc.attr(d, "name") == Some(name) && doc.is_checked(d)
    })
}

/// The form's default button: its first submit button in tree order.
fn is_default_button(doc: &Document, node: NodeId) -> bool {
    let mut form = doc.parent(node);
    while let Some(f) = form {
        if doc.is_element(f, "form") {
            break;
        }
        form = doc.parent(f);
    }
    let Some(form) = form else { return false };
    let first = doc.descendants(form).find(|&d| match doc.element(d) {
        Some(e) if e.tag == "button" => !matches!(e.attr("type").map(|t| t.trim().to_ascii_lowercase()).as_deref(), Some("button" | "reset")),
        Some(e) if e.tag == "input" => matches!(input_type(e).as_str(), "submit" | "image"),
        _ => false,
    });
    first == Some(node)
}

/// Does the argument list of a `:has()` match at `node` (for incremental
/// restyle: re-evaluating a `:has()` after a mutation)?
pub fn has_list_matches(list: &[(Combinator, Selector)], doc: &Document, node: NodeId, state: &MatchState) -> bool {
    relative_list_matches(list, node, &SelectorMatcher::new(doc, state))
}

fn relative_list_matches<'s>(list: &'s [(Combinator, Selector)], anchor: NodeId, matcher: &SelectorMatcher<'_, 's>) -> bool {
    let saved = matcher.unvisited.replace(true);
    let result = list.iter().any(|(comb, sel)| has_matches(*comb, sel, anchor, matcher));
    matcher.unvisited.set(saved);
    result
}

/// Walk the combinators from the anchor. In `:has(+ aside .flag)` it is
/// the aside, not the flag, that must be the immediate next sibling.
/// Keep the matches for one compound at a time so overlapping paths do
/// not multiply. Single-compound arguments allocate nothing.
fn has_matches<'s>(first: Combinator, sel: &'s Selector, anchor: NodeId, matcher: &SelectorMatcher<'_, 's>) -> bool {
    let doc = matcher.doc;
    let mut current = Vec::new();
    let mut next = Vec::new();
    let mut seen = std::collections::HashSet::with_hasher(BuildNodeHasher);
    let steps = std::iter::once(first).chain(sel.combinators.iter().copied());
    for (i, (comb, compound)) in steps.zip(&sel.compounds).enumerate() {
        let last = i + 1 == sel.compounds.len();
        let roots = if i == 0 { std::slice::from_ref(&anchor) } else { &current[..] };
        let overlap = roots.len() > 1 && matches!(comb, Combinator::Descendant | Combinator::SubsequentSibling);
        seen.clear();
        for &root in roots {
            // Once we visit a descendant or a following sibling, its own
            // descendants or following siblings are already covered.
            if overlap && seen.contains(&root) { continue; }
            let mut visit = |candidate| {
                if overlap && !seen.insert(candidate) { return false; }
                if !match_compound_cached(compound, doc, candidate, matcher.state, matcher) { return false; }
                if last { return true; }
                next.push(candidate);
                false
            };
            let matched = match comb {
                Combinator::Child => doc.child_elements(root).any(visit),
                Combinator::Descendant => doc.descendants(root).skip(1).any(visit),
                Combinator::NextSibling => next_element_sibling(doc, root).is_some_and(visit),
                Combinator::SubsequentSibling => {
                    let mut cur = next_element_sibling(doc, root);
                    while let Some(s) = cur {
                        if visit(s) { return true; }
                        cur = next_element_sibling(doc, s);
                    }
                    false
                }
            };
            if matched { return true; }
        }
        if next.is_empty() { return false; }
        std::mem::swap(&mut current, &mut next);
        next.clear();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tokenizer::Tokenizer;

    #[test]
    fn directional_marks_are_strong_for_dir_auto() {
        assert_eq!(first_strong_rtl("\u{200F}TES"), Some(true));
        assert_eq!(first_strong_rtl("\u{061C}1"), Some(true));
        assert_eq!(first_strong_rtl("\u{200E}\u{05D0}"), Some(false));
        assert_eq!(first_strong_rtl("123"), None);
    }

    fn parse(s: &str) -> Vec<Selector> {
        let toks = Tokenizer::tokenize(s);
        SelectorParser::new(&toks).parse_list().expect("valid selector")
    }

    #[test]
    fn links_count_as_unvisited_inside_not_and_has() {
        let doc = rabbithole_html::parse("<div><a href=x>l</a></div>");
        let a = doc.find_element("a").unwrap();
        let div = doc.find_element("div").unwrap();
        let mut state = MatchState::default();
        state.visited = std::sync::Arc::new([a].into_iter().collect());
        assert!(matches_with(&parse(":visited")[0], &doc, a, &state));
        assert!(!matches_with(&parse(":not(:link)")[0], &doc, a, &state));
        assert!(matches_with(&parse(":has(:link)")[0], &doc, div, &state));
        assert!(!matches_with(&parse(":has(:visited)")[0], &doc, div, &state));
    }

    #[test]
    fn structural_pseudo_classes_match_the_root() {
        let doc = rabbithole_html::parse("<!doctype html><p></p>");
        let html = doc.html_element().unwrap();
        assert!(matches(&parse(":first-child:last-child:only-child:nth-of-type(1):only-of-type")[0], &doc, html));
    }

    #[test]
    fn active_view_transition_pseudo_classes_match_the_root_element() {
        let mut doc = rabbithole_html::parse("<!doctype html><p></p>");
        let html = doc.html_element().unwrap();
        let p = doc.find_element("p").unwrap();
        let (any, typed) = (&parse(":active-view-transition")[0], &parse(":root:active-view-transition-type(a, B)")[0]);
        assert!(!matches(any, &doc, html) && !matches(typed, &doc, html));
        doc.set_view_transition_types(Some(vec!["b".into()]));
        assert!(matches(any, &doc, html) && !matches(any, &doc, p));
        assert!(!matches(typed, &doc, html));
        doc.set_view_transition_types(Some(vec!["B".into()]));
        assert!(matches(typed, &doc, html));
        doc.set_view_transition_types(None);
        assert!(!matches(any, &doc, html));
        for s in [":active-view-transition-type()", ":active-view-transition-type(*)", ":active-view-transition-type(a b)", ":active-view-transition-type(default)"] {
            assert!(SelectorParser::new(&Tokenizer::tokenize(s)).parse_list().is_none(), "{s}");
        }
    }

    #[test]
    fn has_rejects_view_transition_pseudo_elements() {
        for s in [":has(::view-transition-group)", ":has(::view-transition-group(default))", ":has(a, ::view-transition-old())", ":has(::view-transition)"] {
            assert!(SelectorParser::new(&Tokenizer::tokenize(s)).parse_list().is_none(), "{s}");
        }
        parse(":has(a, > b)");
    }

    #[test]
    fn simple_selectors_after_pseudo_element_are_invalid() {
        for s in ["p:first-line[id=a]", "p::before.x", "p::after#a"] {
            assert!(SelectorParser::new(&Tokenizer::tokenize(s)).parse_list().is_none(), "{s}");
        }
        parse("p::before:hover");
    }

    #[test]
    fn view_transition_pseudo_elements_end_the_selector() {
        let ok = |s: &str| SelectorParser::new(&Tokenizer::tokenize(s)).parse_list_strict().is_some();
        for s in ["::view-transition", ".a::view-transition", "div ::view-transition-group(*)", "::view-transition-old(foo.bar.baz):only-child", "::view-transition-new(\\*.c)"] {
            assert!(ok(s), "{s}");
        }
        for s in ["::view-transition.a", "::view-transition div", "::view-transition:only-child", "::view-transition(x)", "::view-transition-group()",
            "::view-transition-group(foo bar)", "::view-transition-group(inherit)", "::view-transition-group(*.*)", ":not(::view-transition)",
            ":has(::view-transition-new(*))", "::view-transition-group(*):hover"] {
            assert!(!ok(s), "{s}");
        }
    }

    #[test]
    fn view_transition_pseudo_elements_carry_their_name_classes_and_only_child() {
        let one = |s: &str| {
            let list = SelectorParser::new(&Tokenizer::tokenize(s)).parse_list_strict().unwrap();
            let sel = list.into_iter().next().unwrap();
            let Some(PseudoElement::ViewTransition(a)) = sel.pseudo_element else { panic!("{s}: not a view transition pseudo-element") };
            (vt_pseudo(a), sel.specificity())
        };
        let (v, spec) = one(":root::view-transition");
        assert_eq!((v.kind, v.name, v.classes.len(), v.only_child), (VtKind::Root, None, 0, false));
        assert_eq!(spec, Specificity(0, 1, 1));
        let (v, spec) = one("html::view-transition-group(foo.a.b)");
        assert_eq!((v.kind, v.name.as_deref(), v.classes, v.only_child), (VtKind::Group, Some("foo"), vec!["a".to_string(), "b".to_string()], false));
        assert_eq!(spec, Specificity(0, 0, 3));
        // Any number of classes weighs as much as a name.
        let (_, classes) = one("::view-transition-old(*.a.b)");
        assert_eq!(classes, one("::view-transition-old(foo)").1);
        let (v, spec) = one("::view-transition-old(*):only-child");
        assert_eq!((v.kind, v.name, v.only_child), (VtKind::Old, None, true));
        assert_eq!(spec, Specificity(0, 1, 1));
        let (v, _) = one("::view-transition-new(\\*)");
        assert_eq!(v.name.as_deref(), Some("*"));
        let (v, _) = one("::view-transition-image-pair(.c)");
        assert_eq!((v.kind, v.name, v.classes), (VtKind::ImagePair, None, vec!["c".to_string()]));
    }

    #[test]
    fn focus_within_and_hover_reach_shadow_hosts() {
        let mut doc = rabbithole_html::parse("<div id=host></div>");
        let host = doc.element_by_id("host").unwrap();
        let root = doc.attach_shadow(host);
        let nested_host = doc.create_element("div", Vec::new());
        doc.append_child(root, nested_host);
        let nested_root = doc.attach_shadow(nested_host);
        let inner = doc.create_element("input", Vec::new());
        doc.append_child(nested_root, inner);
        let state = MatchState { focused: Some(inner), hovered: Some(inner), ..MatchState::default() };
        for node in [host, nested_host, inner] {
            assert!(matches_with(&parse(":focus")[0], &doc, node, &state));
        }
        assert!(matches_with(&parse(":focus-within")[0], &doc, host, &state));
        assert!(matches_with(&parse(":hover")[0], &doc, host, &state));
    }

    #[test]
    fn focus_within_follows_the_flat_tree_through_slots() {
        let mut doc = rabbithole_html::parse("<div id=host><i id=f></i></div>");
        let host = doc.element_by_id("host").unwrap();
        let focused = doc.element_by_id("f").unwrap();
        let root = doc.attach_shadow(host);
        let wrap = doc.create_element("div", Vec::new());
        let other = doc.create_element("div", Vec::new());
        doc.append_child(root, other);
        doc.append_child(root, wrap);
        let slot = doc.create_element("slot", Vec::new());
        doc.append_child(wrap, slot);
        let state = MatchState { focused: Some(focused), ..MatchState::default() };
        assert!(matches_with(&parse(":focus-within")[0], &doc, wrap, &state));
        assert!(!matches_with(&parse(":focus-within")[0], &doc, other, &state));
        assert!(matches_with(&parse(":focus-within")[0], &doc, host, &state));
        assert!(!matches_with(&parse(":focus")[0], &doc, host, &state));
    }

    #[test]
    fn shadow_host_is_featureless_in_its_shadow_tree() {
        let mut doc = rabbithole_html::parse("<div id=host class=host></div>");
        let host = doc.element_by_id("host").unwrap();
        let root = doc.attach_shadow(host);
        let inner = doc.create_element("p", vec![("class".into(), "t".into())]);
        doc.append_child(root, inner);
        let state = MatchState::default();
        let host_rule = |s: &str| matches_host_rule(&parse(s)[0], &doc, host, &state);
        assert!(host_rule(":host") && host_rule(":host:host") && host_rule(":host(.host)") && host_rule(":is(:host)"));
        assert!(!host_rule("div:host") && !host_rule("*:host") && !host_rule(":host.host") && !host_rule(":host:not(body)"));
        assert!(host_rule(":host:has(.t)") && !host_rule(":has(.t)") && !host_rule(":host:has(> div)"));
        let child = doc.create_element("i", vec![]);
        doc.append_child(inner, child);
        assert!(matches_host_rule(&parse(":host:has(> p > i)")[0], &doc, host, &state));
        assert!(!matches_host_rule(&parse(":host:has(> i)")[0], &doc, host, &state));
        let m = |s: &str| matches(&parse(s)[0], &doc, inner);
        assert!(m(":host .t") && m(":host > .t") && m(":is(:host, aside) .t") && m(":not(:not(:host)) .t"));
        assert!(!m("div:host .t") && !m(":not(aside) .t") && !m(":not(.foo:host) .t") && !m(":is(:host.host) .t"));
        assert!(!m("body :host .t") && !m(":not(:host > .foo) .t"));
    }

    #[test]
    fn nesting_preserves_featureless_shadow_host_matching() {
        let mut doc = rabbithole_html::parse("<div id=host></div>");
        let host = doc.element_by_id("host").unwrap();
        let root = doc.attach_shadow(host);
        let child = doc.create_element("div", vec![("class".into(), "nested".into())]);
        doc.append_child(root, child);
        let sheet = crate::parse_stylesheet(":host { .nested { color: green } &::before { content: '' } }");
        let env = crate::MediaEnv { width: 100., height: 100., screen: true, scripting: true };
        let mut rules = Vec::new();
        sheet.active_rules(&env, &mut rules);
        assert!(matches(&rules[0].selectors[0], &doc, child));
        let pseudo = &rules[1].selectors[0];
        assert!(may_match_host(pseudo));
        assert!(matches_host_rule(pseudo, &doc, host, &MatchState::default()));
    }

    #[test]
    fn part_selectors_parse_and_validate() {
        let p = |s: &str| SelectorParser::new(&Tokenizer::tokenize(s)).parse_list();
        assert!(p("::part(a b):hover").is_some() && p(":lang(en)::part(a)").is_some());
        assert!(p("::part(a) + ::part(b)").is_none() && p("::part(a):has(b)").is_none() && p("::part()").is_none());
        assert!(has_invalid_after_part(&p("::part(a):is(ul)").unwrap()[0]));
        assert!(has_invalid_after_part(&p("::part(a):where(:first-child)").unwrap()[0]));
        assert!(p("::part(a):first-child").is_none() && p("::part(a):not(:first-child)").is_none() && p("::part(a):host").is_none());
        assert!(p("::part(a):not(:hover)").is_some());
        assert!(!has_invalid_after_part(&p("::part(a):is(:focus)").unwrap()[0]));
    }

    #[test]
    fn user_valid_and_invalid_need_user_validity() {
        let doc = rabbithole_html::parse("<form><input id=a required><input id=b required data-rh-user-validity><input id=c data-rh-user-validity></form>");
        let m = |sel: &str, id: &str| matches(&parse(sel)[0], &doc, doc.element_by_id(id).unwrap());
        assert!(m(":invalid", "a") && !m(":user-invalid", "a") && !m(":user-valid", "a"));
        assert!(m(":user-invalid", "b") && !m(":user-valid", "b"));
        assert!(m(":user-valid", "c") && !m(":user-invalid", "c"));
    }

    #[test]
    fn dir_and_lang_pseudo_classes() {
        let doc = rabbithole_html::parse(
            "<div id=r dir=rtl><p id=p>x</p><span id=a dir=auto>abc</span><bdi id=b>\u{5d0}</bdi><i id=bad dir=foo></i></div>\
             <div lang=fr-Latn-CH><p id=f></p></div><div lang=de-CH><p id=d></p></div><p id=n></p>",
        );
        let id = |s: &str| doc.element_by_id(s).unwrap();
        let m = |sel: &str, n: &str| matches(&parse(sel)[0], &doc, id(n));
        assert!(m(":dir(rtl)", "r") && m(":dir(rtl)", "p") && m(":dir(rtl)", "bad"));
        assert!(m(":dir(ltr)", "a") && !m(":dir(rtl)", "a"));
        assert!(m(":dir(rtl)", "b"));
        assert!(m(":dir(ltr)", "n"));
        assert!(!m(":dir(foopy)", "n"));
        assert!(m(":lang(fr)", "f") && m(":lang(\"fr-CH\")", "f") && m(":lang(\"*-CH\")", "d"));
        assert!(m(":lang(\"*-Latn\")", "f") && !m(":lang(\"*-Latn\")", "d"));
        assert!(m(":lang(en, de)", "d") && !m(":lang(fr)", "n"));
        assert!(lang_range_matches("de-de", "de-latn-de") && !lang_range_matches("de-de", "de-x-de"));
    }

    #[test]
    fn lang_matching_rejects_overlong_subtags() {
        assert!(lang_range_matches("fr", "fr-standard"));
        assert!(!lang_range_matches("fr", "fr-ninechars"));
        assert!(!lang_range_matches("*-ch", "fr-ninechars-ch"));
    }

    #[test]
    fn parse_and_specificity() {
        let sels = parse("div#main > p.intro.big a[href^='http'], *:not(.x)");
        assert_eq!(sels.len(), 2);
        assert_eq!(sels[0].specificity(), Specificity(1, 3, 3));
        assert_eq!(sels[1].specificity(), Specificity(0, 1, 0));
    }

    #[test]
    fn nth_of_filters_siblings_lists_complex_selectors_and_specificity() {
        let doc = rabbithole_html::parse("<ul class=parent><li class=target id=a></li><li id=gap></li><li class=target id=b></li><li class=target id=c><em></em></li></ul>");
        let a = doc.element_by_id("a").unwrap();
        let b = doc.element_by_id("b").unwrap();
        let c = doc.element_by_id("c").unwrap();
        let gap = doc.element_by_id("gap").unwrap();
        let second = parse(":nth-child(2 of .parent > .target, #absent)");
        assert_eq!(second[0].specificity(), Specificity(1, 1, 0));
        assert!(!matches(&second[0], &doc, a));
        assert!(matches(&second[0], &doc, b));
        assert!(!matches(&second[0], &doc, gap));
        assert!(matches(&parse(":nth-last-child(1 of.target)")[0], &doc, c));
        assert!(matches(&parse(":nth-child(2n+1 of :nth-child(n of .target))")[0], &doc, c));
        assert!(matches(&parse(":nth-child(1 of :has(> em))")[0], &doc, c));
        assert!(!matches(&parse(":nth-child(2 of .target)")[0], &doc, c));
    }

    #[test]
    fn nth_of_is_strict_and_formula_arithmetic_does_not_overflow() {
        for source in [":nth-child(1 of)", ":nth-child(1 of .a,)", ":nth-child(1 of > .a)",
            ":nth-child(1 of ::before)", ":nth-child(1 of .a, :unknown)",
            ":nth-of-type(1 of div)", ":nth-last-of-type(n of div)",
            ":nth-child(1 n)", ":nth-child(1.5 of div)"] {
            let tokens = crate::tokenizer::Tokenizer::tokenize(source);
            assert!(SelectorParser::new(&tokens).parse_list().is_none(), "{source}");
        }
        assert!(nth_matches(1, i32::MIN, 1));
        assert!(!nth_matches(i32::MIN, i32::MAX, 1));
    }

    #[test]
    fn nth_of_nested_ranks_are_built_once_per_filter_and_pass() {
        let mut html = String::from("<ul>");
        for _ in 0..2000 { html.push_str("<li class=item></li>"); }
        html.push_str("</ul>");
        let doc = rabbithole_html::parse(&html);
        let selectors = parse("li:nth-child(odd of :nth-child(odd of .item))");
        let state = MatchState::default();
        let matcher = SelectorMatcher::new(&doc, &state);
        let count = doc.descendants(0).filter(|&n| matcher.matches(&selectors[0], n)).count();
        assert_eq!(count, 500);
        assert_eq!(matcher.rank_builds.get(), 2);
        assert_eq!(matcher.cached_nodes.get(), 3000);
    }

    #[test]
    fn nth_of_pass_caches_do_not_survive_mutation_or_dynamic_state_changes() {
        let mut doc = rabbithole_html::parse("<ul><li id=a class=item></li><li id=b class=item></li><li id=c class=item></li></ul>");
        let selectors = parse("li:nth-child(2 of .item), li:nth-child(1 of :hover)");
        let a = doc.element_by_id("a").unwrap();
        let b = doc.element_by_id("b").unwrap();
        let c = doc.element_by_id("c").unwrap();
        {
            let state = MatchState { hovered: Some(a), ..Default::default() };
            let matcher = SelectorMatcher::new(&doc, &state);
            assert!(matcher.matches(&selectors[0], b));
            assert!(matcher.matches(&selectors[1], a));
            assert!(!matcher.matches(&selectors[1], c));
        }
        doc.set_attr(a, "class", None);
        let state = MatchState { hovered: Some(c), ..Default::default() };
        let matcher = SelectorMatcher::new(&doc, &state);
        assert!(!matcher.matches(&selectors[0], b));
        assert!(matcher.matches(&selectors[0], c));
        assert!(!matcher.matches(&selectors[1], a));
        assert!(matcher.matches(&selectors[1], c));
    }

    #[test]
    fn matching() {
        let doc = rabbithole_html::parse("<div id=main><p class='intro big'><a href='http://x'>l</a></p><p>second</p></div>");
        let a = doc.find_element("a").unwrap();
        let sel = parse("div#main > p.intro.big a[href^='http']");
        assert!(matches(&sel[0], &doc, a));
        let ps: Vec<_> = doc.descendants(0).filter(|&n| doc.is_element(n, "p")).collect();
        assert!(matches(&parse("p:first-child")[0], &doc, ps[0]));
        assert!(!matches(&parse("p:first-child")[0], &doc, ps[1]));
        assert!(matches(&parse("p:nth-child(2n)")[0], &doc, ps[1]));
        assert!(matches(&parse("p + p")[0], &doc, ps[1]));
        assert!(matches(&parse("#main p:not(.intro)")[0], &doc, ps[1]));
        assert!(!matches(&parse("p:hover")[0], &doc, ps[1]));
        let state = MatchState { hovered: Some(a), ..Default::default() };
        assert!(matches_with(&parse("p:hover")[0], &doc, ps[0], &state));
        assert!(matches_with(&parse("a:hover")[0], &doc, a, &state));
        assert!(!matches_with(&parse("p:hover")[0], &doc, ps[1], &state));
        assert!(matches_with(&parse("div:has(> p.intro)")[0], &doc, doc.find_element("div").unwrap(), &state));
        let sel = parse("p::before");
        assert_eq!(sel[0].pseudo_element, Some(PseudoElement::Before));
        assert!(matches(&sel[0], &doc, ps[0]));
    }
}

/// The parent element for inherited properties of the DOM: the parent, or
/// the host of a shadow root.
fn shadow_including_parent(doc: &Document, node: NodeId) -> Option<NodeId> {
    let p = doc.parent(node)?;
    if doc.is_shadow_root(p) {
        return doc.shadow_host(p);
    }
    doc.element(p).map(|_| p)
}

/// The language of an element (HTML "language"): the nearest `lang` /
/// `xml:lang` attribute (shadow-including), else the document's
/// `Content-Language` pragma; lower case.
pub fn element_language(doc: &Document, node: NodeId) -> Option<String> {
    let mut cur = Some(node);
    while let Some(n) = cur {
        if let Some(l) = doc.attr(n, "xml:lang").or_else(|| doc.attr(n, "lang")) {
            return Some(l.trim().to_ascii_lowercase());
        }
        cur = shadow_including_parent(doc, n);
    }
    // `<meta http-equiv="content-language" content="...">`: only a single
    // language counts.
    let html = doc.children(Document::ROOT).find(|&c| doc.is_element(c, "html"))?;
    let head = doc.children(html).find(|&c| doc.is_element(c, "head"))?;
    let meta = doc.children(head).find(|&m| {
        doc.is_element(m, "meta") && doc.attr(m, "http-equiv").is_some_and(|v| v.trim().eq_ignore_ascii_case("content-language"))
    })?;
    let v = doc.attr(meta, "content")?.trim();
    (!v.is_empty() && !v.contains(',')).then(|| v.to_ascii_lowercase())
}

/// RFC 4647 §3.3.2 extended filtering of a language tag by a range
/// (both lower case); `*` matches any subtag sequence.
pub fn lang_range_matches(range: &str, tag: &str) -> bool {
    if range.is_empty() {
        return tag.is_empty();
    }
    if tag.is_empty() {
        return false;
    }
    let t: Vec<&str> = tag.split('-').collect();
    if t.iter().any(|subtag| subtag.len() > 8) {
        return false;
    }
    let r: Vec<&str> = range.split('-').collect();
    if r[0] != "*" && r[0] != t[0] {
        return false;
    }
    let (mut i, mut j) = (1, 1);
    while i < r.len() {
        if r[i] == "*" {
            i += 1;
            continue;
        }
        if j >= t.len() {
            return false;
        }
        if r[i] == t[j] {
            i += 1;
            j += 1;
        } else if t[j].len() == 1 {
            return false;
        } else {
            j += 1;
        }
    }
    true
}

/// First strong directional character of a string: `Some(true)` for RTL.
pub fn first_strong_rtl(s: &str) -> Option<bool> {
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

/// The auto direction of an element's content: its first strong
/// character, skipping `bdi`, `script`, `style`, `textarea` and elements
/// with a valid `dir`.
pub fn auto_direction(doc: &Document, node: NodeId) -> Option<bool> {
    for c in doc.children(node) {
        if let Some(t) = doc.text(c) {
            if let Some(d) = first_strong_rtl(t) {
                return Some(d);
            }
        } else if let Some(e) = doc.element(c) {
            if matches!(e.tag.as_str(), "bdi" | "script" | "style" | "textarea")
                || e.attr("dir").is_some_and(|d| ["ltr", "rtl", "auto"].iter().any(|v| d.trim().eq_ignore_ascii_case(v)))
            {
                continue;
            }
            if let Some(d) = auto_direction(doc, c) {
                return Some(d);
            }
        }
    }
    None
}

/// The heading level of an h1–h6 element: its rank plus the
/// `headingoffset` values of it and its shadow-including ancestors, up to the
/// first `headingreset` (or modal dialog), at most 9 (HTML headingoffset).
fn heading_level(doc: &Document, node: NodeId, rank: i32) -> i32 {
    let offset_of = |n: NodeId| {
        doc.attr(n, "headingoffset").map(|v| {
            let v = v.trim_start_matches(|c: char| c.is_ascii_whitespace());
            let (neg, digits) = match v.as_bytes().first() {
                Some(b'-') => (true, &v[1..]),
                Some(b'+') => (false, &v[1..]),
                _ => (false, v),
            };
            let n: i64 = digits.bytes().take_while(u8::is_ascii_digit).take(4).fold(0, |a, b| a * 10 + (b - b'0') as i64);
            if neg { 0 } else { n.min(9) as i32 }
        }).unwrap_or(0)
    };
    let mut offset = 0;
    let mut cur = Some(node);
    while let Some(n) = cur {
        if doc.element(n).is_some() {
            offset += offset_of(n);
            if offset >= 9 || doc.attr(n, "headingreset").is_some() || (doc.is_element(n, "dialog") && doc.is_modal(n)) {
                break;
            }
        }
        // (The tree of hosts, not the flat tree: slot containers inside a
        // shadow tree do not offset slotted headings.)
        cur = doc.parent(n).or_else(|| doc.shadow_host(n));
    }
    (rank + offset).min(9)
}

/// The directionality of an element (HTML §3.2.6.4): `true` for RTL.
pub fn is_rtl(doc: &Document, node: NodeId) -> bool {
    let mut cur = node;
    loop {
        let Some(el) = doc.element(cur) else { return false };
        let dir = el.attr("dir").map(|d| d.trim().to_ascii_lowercase());
        match dir.as_deref() {
            Some("rtl") => return true,
            Some("ltr") => return false,
            Some("auto") => return auto_rtl(doc, cur),
            _ if el.tag == "bdi" => return auto_rtl(doc, cur),
            // An `input type=tel` without a valid `dir` is left-to-right
            // whatever its parent's direction (HTML "the directionality").
            _ if el.tag == "input" && el.attr("type").is_some_and(|t| t.eq_ignore_ascii_case("tel")) => return false,
            _ => {}
        }
        match shadow_including_parent(doc, cur) {
            Some(p) => cur = p,
            None => return false,
        }
    }
}

fn auto_rtl(doc: &Document, node: NodeId) -> bool {
    let Some(el) = doc.element(node) else { return false };
    // Auto-directionality form-associated elements use their (current) value.
    let value_based = el.tag == "textarea"
        || (el.tag == "input"
            && match el.attr("type").map(str::to_ascii_lowercase) {
                None => true,
                Some(t) => {
                    matches!(t.as_str(), "hidden" | "text" | "search" | "tel" | "url" | "email" | "password" | "submit" | "reset" | "button")
                        || !KNOWN_INPUT_TYPES.contains(&t.as_str())
                }
            });
    if value_based {
        return first_strong_rtl(&control_value_of(doc, node)).unwrap_or(false);
    }
    auto_direction(doc, node).unwrap_or(false)
}

#[cfg(test)]
mod highlight_selector_tests {
    use super::*;
    use crate::tokenizer::Tokenizer;

    fn valid(s: &str) -> bool {
        let toks = Tokenizer::tokenize(s);
        SelectorParser::new(&toks).parse_list().is_some()
    }

    #[test]
    fn highlight_pseudo_elements_reject_user_action_classes_and_negation() {
        assert!(valid("::selection"));
        assert!(valid("p::selection"));
        assert!(!valid("::selection:hover"));
        assert!(!valid("::highlight(x):active"));
        assert!(!valid(":not(::selection)"));
        assert!(valid("::before:hover"));
    }
}

#[cfg(test)]
mod view_transition_argument_tests {
    #[test]
    fn get_computed_style_rejects_the_wildcard_part() {
        assert!(super::parse_view_transition_pseudo("::view-transition-group(*)").is_none());
        assert!(super::parse_view_transition_pseudo("::view-transition-new( *)").is_none());
        assert!(super::parse_view_transition_pseudo("::view-transition-group(root)").is_some());
        assert!(super::parse_view_transition_pseudo("::view-transition").is_some());
    }
}

#[cfg(test)]
mod serialization_spacing_tests {
    use super::canonical_selector_spacing as c;

    #[test]
    fn combinators_and_lists_get_canonical_spacing() {
        assert_eq!(c("div ol>li p"), "div ol > li p");
        assert_eq!(c("a+b~c"), "a + b ~ c");
        assert_eq!(c("a,b ,  c"), "a, b, c");
        assert_eq!(c(":is(ul,ol,.list) > [hidden]"), ":is(ul, ol, .list) > [hidden]");
        assert_eq!(c(":has(>a)"), ":has(> a)");
    }

    #[test]
    fn logical_pseudo_classes_drop_inner_edge_whitespace() {
        assert_eq!(c(":is(div )"), ":is(div)");
        assert_eq!(c(":where( div )"), ":where(div)");
        assert_eq!(c(":host(:is(div ))"), ":host(:is(div))");
        assert_eq!(c(":is(,,,)"), ":is(, , , )");
        assert_eq!(c(":is(::before:HOVER  )"), ":is(::before:HOVER)");
        // An invalid selector keeps its combinators and quotes as written.
        assert_eq!(c("::part(foo):is([attr='value'])"), "::part(foo):is([attr='value'])");
        assert_eq!(c(":has(:is(:has(.a+.b)))"), ":has(:is(:has(.a+.b)))");
        // Namespace prefixes declared by the sheet do not make it invalid.
        assert_eq!(c("a|*.x>b|*[*|key='a  b']"), "a|*.x > b|*[*|key=\"a  b\"]");
    }

    #[test]
    fn attribute_values_are_quoted() {
        assert_eq!(c("[att=val]"), "[att=\"val\"]");
        assert_eq!(c("[att~=val]"), "[att~=\"val\"]");
        assert_eq!(c("[att|=val]"), "[att|=\"val\"]");
        assert_eq!(c("a[hreflang|='en']"), "a[hreflang|=\"en\"]");
        assert_eq!(c("[ att = 'v' i ]"), "[att=\"v\" i]");
        assert_eq!(c("[*|att^=v]"), "[*|att^=\"v\"]");
        assert_eq!(c("[att]"), "[att]");
    }

    #[test]
    fn other_function_arguments_are_untouched() {
        assert_eq!(c(":nth-child(2n+1)"), ":nth-child(2n+1)");
        assert_eq!(c(":lang(en,fr)"), ":lang(en,fr)");
    }
}

#[cfg(test)]
mod parse_validity_tests {
    use super::*;
    use crate::tokenizer::Tokenizer;

    fn strict(s: &str) -> Option<Vec<Selector>> {
        let toks = Tokenizer::tokenize(s);
        SelectorParser::new(&toks).parse_list_strict()
    }

    #[test]
    fn slotted_takes_one_compound_and_ends_the_selector() {
        for ok in ["::slotted(*):is()", "::slotted(*):where(:hover)", "::slotted(bar)", "::slotted(*)", "::slotted(:not(foo))", "::slotted(:hover)", "::slotted(a)::before", "::slotted([attr=\"x\"])"] {
            assert!(strict(ok).is_some(), "{ok}");
        }
        for bad in ["::slotted()", "::slotted(0)", ":slotted(foo)", "::slotted(foo):first-child", "::slotted(foo):hover", "::slotted(foo) + ::slotted(bar)", "::slotted(a b)"] {
            assert!(strict(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn host_takes_a_compound_selector() {
        assert!(strict(":host(.a:not(.b))").is_some());
        assert!(strict(":host(:has(a b))").is_some());
        for bad in [":host()", ":host(.a .b)", ":host(:not(.a .b))", ":host-context(a > b)"] {
            assert!(strict(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn unknown_functional_pseudo_classes_and_internal_pseudo_elements_are_invalid() {
        for bad in [":part()", ":part(foo)", ":foo(bar)", "::-apple-attachment-controls-container", "::-internal-loading-auto-fill-button"] {
            assert!(strict(bad).is_none(), "{bad}");
        }
        assert!(strict("::-webkit-scrollbar").is_some());
    }

    #[test]
    fn anplusb_rejects_a_signed_number_after_a_minus_and_clamps_large_values() {
        for bad in [":nth-child(n-+1)", ":nth-child(-n-+1)", ":nth-of-type(n-+1)"] {
            assert!(strict(bad).is_none(), "{bad}");
        }
        assert!(strict(":nth-child(n- 1)").is_some());
        assert_eq!(parse_nth(&Tokenizer::tokenize("99999999999999999999")), Some((0, i32::MAX)));
        assert_eq!(parse_nth(&Tokenizer::tokenize("99999999999999999999n")), Some((i32::MAX, 0)));
        assert_eq!(parse_nth(&Tokenizer::tokenize("2n+99999999999999999999")), Some((2, i32::MAX)));
    }

    #[test]
    fn state_takes_one_identifier_and_follows_part_not_other_pseudo_elements() {
        for ok in [":state(--foo)", ":state(bar)", ":state(--)", ":state(--0)", ":host(:state(--foo))", "my-input[type=\"foo\"]:state(--0)::before",
            "::part(inner):state(bar)", "::part(inner):state(bar)::after"] {
            assert!(strict(ok).is_some(), "{ok}");
        }
        for bad in [":state", ":state(", ":state()", ":state(0)", ":state(0rem)", ":state(url())", ":state(foo(1))", ":state(:host)", "my-input::after:state(foo)",
            "::part(inner):state(bar)::before:state(foo)", "my-input::first-letter:state(foo)", "::slotted(foo):state(foo)"] {
            assert!(strict(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn a_forgiving_list_entry_skips_commas_inside_blocks() {
        let list = strict(":is(.x[a, .b, .c])").expect("valid");
        let Some(Pseudo::Is(inner)) = list[0].compounds[0].pseudos.first() else { panic!("not :is()") };
        assert!(inner.is_empty(), "{inner:?}");
    }
}

#[cfg(test)]
mod attribute_name_case_tests {
    use super::*;
    use crate::tokenizer::Tokenizer;

    fn parse(s: &str) -> Selector {
        SelectorParser::new(&Tokenizer::tokenize(s)).parse_list().expect("valid").remove(0)
    }

    #[test]
    fn attribute_names_are_matched_case_sensitively_outside_html_documents() {
        let xml = rabbithole_html::xml::parse_xml(r#"<html xmlns="http://www.w3.org/1999/xhtml"><body><div id="d" fooBar="1"/></body></html>"#);
        let d = xml.element_by_id("d").unwrap();
        assert!(matches(&parse("[fooBar]"), &xml, d));
        assert!(!matches(&parse("[foobar]"), &xml, d));
        // An HTML element in an HTML document lowercases the selector's name.
        let html = rabbithole_html::parse("<div id=d fooBar=1></div>");
        let d = html.element_by_id("d").unwrap();
        assert!(matches(&parse("[fooBar]"), &html, d));
        assert!(matches(&parse("[foobar]"), &html, d));
    }

    #[test]
    fn html_case_insensitive_values_do_not_apply_to_namespaced_attributes() {
        let mut doc = rabbithole_html::parse("<div id=d></div>");
        let d = doc.element_by_id("d").unwrap();
        doc.set_attr(d, "xml:lang", Some("A"));
        doc.set_attr_namespace(d, "xml:lang", Some("http://www.w3.org/XML/1998/namespace"));
        assert!(!matches(&parse("[*|lang='a']"), &doc, d));
        assert!(matches(&parse("[*|lang='A']"), &doc, d));
        assert!(matches(&parse("[*|lang='a' i]"), &doc, d));
    }
}

#[cfg(test)]
mod input_directionality_tests {
    use super::*;

    #[test]
    fn dir_auto_on_inputs_uses_the_current_value_and_tel_is_left_to_right() {
        let mut doc = rabbithole_html::parse("<div dir=rtl><input id=t type=tel><input id=x type=text dir=auto><input id=r type=radio dir=auto></div>");
        let (t, x, r) = (doc.element_by_id("t").unwrap(), doc.element_by_id("x").unwrap(), doc.element_by_id("r").unwrap());
        assert!(!is_rtl(&doc, t), "tel ignores an inherited dir");
        assert!(!is_rtl(&doc, x), "no strong character yet");
        doc.set_control_value(x, Some("\u{05EA}"));
        doc.set_control_value(r, Some("\u{05EA}"));
        assert!(is_rtl(&doc, x), "the dirty value decides");
        assert!(!is_rtl(&doc, r), "a radio button's value is not used");
    }
}

#[cfg(test)]
mod strict_pseudo_tests {
    use super::SelectorParser;
    use crate::Tokenizer;

    fn parses(text: &str) -> bool {
        SelectorParser::new(&Tokenizer::tokenize(text)).parse_list_strict().is_some()
    }

    #[test]
    fn pseudo_elements_take_only_what_may_follow_them() {
        for text in [
            "::checkmark", "a.b[c]::picker-icon", "::picker(select)", "::picker(SELECT)", "::picker(select)::before",
            "::picker(select)::picker(select)", "::part(a)::checkmark", "::slotted(*)::picker(select)", "::before::marker",
            "::after::marker", "::slotted(a)::before", "::-webkit-scrollbar", "::cue(b)",
        ] {
            assert!(parses(text), "{text}");
        }
        for text in [
            "::after::checkmark", "::marker::picker-icon", "::placeholder::picker(select)", "::checkmark::after",
            "::checkmark *", "::picker(select) *", "::picker(foo)", "::picker()", "::has-slotted(foo)",
            "::slotted(*).c", "::slotted(*)[a]", "::slotted(*)::first-line", "::slotted(*)::selection",
            "::file-selector-button:host", ":host(.a, .b)", ":host-context(.a, .b)", ":not(::before)",
        ] {
            assert!(!parses(text), "{text}");
        }
    }
}

#[cfg(test)]
mod class_names_tests {
    use super::*;

    #[test]
    fn names_are_found_among_few_and_many() {
        for n in [0usize, 1, 5, 6, 7, 40, 300] {
            let attr: String = (0..n).map(|i| format!("{}c{i}_{}", ["", " ", "\t\n"][i % 3], i * 7)).collect::<Vec<_>>().join(" ");
            let names = ClassNames::new(&attr);
            for i in 0..n + 3 {
                for name in [format!("c{i}_{}", i * 7), format!("c{i}_"), format!("C{i}_{}", i * 7), String::new()] {
                    assert_eq!(names.has(&attr, &name), attr.split_ascii_whitespace().any(|x| x == name), "{n} {name:?}");
                }
            }
        }
        let twice = ClassNames::new("a b c d e f g a b");
        assert!(twice.has("a b c d e f g a b", "a") && !twice.has("a b c d e f g a b", "h"));
    }
}
