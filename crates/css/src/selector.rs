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
    DashMatch,  // |=
    Prefix,     // ^=
    Suffix,     // $=
    Substring,  // *=
}

#[derive(Debug, Clone, PartialEq)]
pub struct AttrSelector {
    pub any_namespace: bool,
    pub namespace: Option<Arc<str>>,
    pub name: String,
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
    InRange,
    OutOfRange,
    Default,
    /// `:open` (open `<details>` / `<dialog>`).
    Open,
    /// A modal dialog in the top layer.
    Modal,
    PopoverOpen,
    Fullscreen,
    /// `:fullscreen`, `:autofill`, ... states
    /// we are never in, but which are valid selectors.
    NeverState,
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
    pub tag: Option<String>,
    pub id: Option<String>,
    pub classes: Vec<String>,
    pub attrs: Vec<AttrSelector>,
    pub pseudos: Vec<Pseudo>,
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
    SpellingError,
    GrammarError,
    TargetText,
    /// Anonymous details summary box, with no author-facing selector.
    DetailsSummary,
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
        if self.pseudo_element.is_some() {
            s.2 += 1;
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
        if t != "*" {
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
    /// The end of the input closes open attribute selectors (a whole
    /// selector string, as `querySelector` parses it; not a rule prelude,
    /// which ends at its block).
    eof_closes: bool,
}

impl<'a> SelectorParser<'a> {
    pub fn new(toks: &'a [Token]) -> Self {
        SelectorParser { namespaces: None, toks, pos: 0, parent: None, implicit_parent: false, in_has: false, unknown_pseudo: false, eof_closes: false, vt_pseudo: 0, vt_seen: false, vt_last: false }
    }

    pub(crate) fn nested(toks: &'a [Token], parent: Arc<Vec<Selector>>) -> Self {
        Self { namespaces: None, toks, pos: 0, parent: Some(parent), implicit_parent: true, in_has: false, unknown_pseudo: false, eof_closes: false, vt_pseudo: 0, vt_seen: false, vt_last: false }
    }

    pub(crate) fn scoped(toks: &'a [Token], parent: Arc<Vec<Selector>>) -> Self {
        Self { implicit_parent: false, ..Self::nested(toks, parent) }
    }

    fn subparser(&self, toks: &'a [Token]) -> Self {
        Self { namespaces: self.namespaces.clone(), toks, pos: 0, parent: self.parent.clone(), implicit_parent: false, in_has: self.in_has, unknown_pseudo: false, eof_closes: self.eof_closes, vt_pseudo: 0, vt_seen: false, vt_last: false }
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
            .unwrap_or_else(|| Pseudo::Where(vec![Selector { compounds: vec![Compound { pseudos: vec![Pseudo::Scope], ..Compound::default() }], combinators: vec![], pseudo_element: None }]))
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
                sel.compounds.insert(0, Compound { pseudos: vec![self.nesting()], ..Compound::default() });
                sel.combinators.insert(0, Combinator::Descendant);
            }
            list.push(sel);
            self.skip_ws();
            match self.peek() {
                Some(Token::Comma) => {
                    self.pos += 1;
                }
                None => return Some(list),
                _ => return None,
            }
        }
    }

    fn parse_complex(&mut self) -> Option<Selector> {
        let leading = self.implicit_parent && matches!(self.peek(), Some(Token::Delim('>' | '+' | '~')));
        let mut compounds = vec![if leading { Compound { pseudos: vec![self.nesting()], ..Compound::default() } } else { self.parse_compound()? }];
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
            if let Some(at) = c.pseudos.iter().position(|p| matches!(p, Pseudo::Part(_))) {
                if i != n - 1 || c.pseudos[at + 1..].iter().any(|p| !allowed_after_part(p, false)) {
                    return None;
                }
            }
        }
        let pseudo_element = compounds.last_mut().and_then(|c| c.pseudo_element.take());
        Some(Selector {
            compounds,
            combinators,
            pseudo_element,
        })
    }

    fn parse_compound(&mut self) -> Option<Compound> {
        let mut c = Compound::default();
        let mut any = false;
        let prefix_start = self.pos;
        // Type / universal
        match self.peek() {
            Some(Token::Ident(name)) => {
                c.tag = Some(name.to_ascii_lowercase());
                self.pos += 1;
                any = true;
            }
            Some(Token::Delim('*')) => {
                c.tag = Some("*".into());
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
                Some(Token::Ident(name)) => c.tag = Some(name.to_ascii_lowercase()),
                Some(Token::Delim('*')) => c.tag = Some("*".into()),
                _ => return None,
            }
        } else {
            c.namespace = self.namespaces.as_ref().and_then(|names| names.get("")).cloned();
        }
        // After a view transition pseudo-element only `:only-child`
        // (of a functional one) may follow.
        let mut vt = 0u8;
        loop {
            // Only pseudo-classes may follow a pseudo-element.
            if c.pseudo_element.is_some() && matches!(self.peek(), Some(Token::Delim('&' | '.') | Token::Hash(_) | Token::OpenBracket)) {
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
                    c.pseudos.push(self.nesting());
                    self.pos += 1;
                }
                Some(Token::Hash(id)) => {
                    c.id = Some(id.clone());
                    self.pos += 1;
                }
                Some(Token::Delim('.')) => {
                    self.pos += 1;
                    match self.bump() {
                        Some(Token::Ident(cls)) => c.classes.push(cls.clone()),
                        _ => return None,
                    }
                }
                Some(Token::OpenBracket) => {
                    self.pos += 1;
                    c.attrs.push(self.parse_attr()?);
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
                    match parsed {
                        PseudoParse::Class(p) => c.pseudos.push(p),
                        PseudoParse::Element(e) => {
                            if c.pseudo_element.is_some() {
                                return None;
                            }
                            c.pseudo_element = Some(e);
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
        self.vt_last = vt != 0;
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
        let name = match self.bump() {
            Some(Token::Ident(n)) => n.to_ascii_lowercase(),
            _ => return None,
        };
        self.skip_ws();
        let op = match self.peek() {
            None if self.eof_closes => {
                return Some(AttrSelector { any_namespace, namespace, name, op: AttrOp::Exists, value: String::new(), case_insensitive: false, html_case_insensitive: false });
            }
            Some(Token::CloseBracket) => {
                self.pos += 1;
                return Some(AttrSelector {
                    any_namespace, namespace,
                    name,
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
                    _ => None,
                };
                if let Some(e) = element {
                    // `:before`/`:after` (single colon) are accepted for compatibility.
                    return Some(PseudoParse::Element(e));
                }
                if pseudo_element && lname == "view-transition" {
                    self.vt_pseudo = 1;
                    return Some(PseudoParse::Class(Pseudo::NeverState));
                }
                if pseudo_element {
                    // Pseudo-elements without styling here (::-webkit-scrollbar,
                    // ::cue, ...) never match; other names are invalid.
                    let valid = lname.starts_with('-')
                        || matches!(lname.as_str(), "cue" | "cue-region" | "view-transition" | "details-content" | "checkmark" | "picker-icon"
                            | "column" | "scroll-marker" | "scroll-marker-group" | "search-text" | "first-letter" | "first-line" | "spelling-error"
                            | "grammar-error" | "target-text");
                    if !valid {
                        self.unknown_pseudo = true;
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
                    "popover-open" => Pseudo::PopoverOpen,
                    "fullscreen" | "-webkit-full-screen" => Pseudo::Fullscreen,
                    "picture-in-picture" | "autofill" | "-webkit-autofill"
                    | "-moz-ui-invalid" | "-moz-ui-valid" | "blank" | "closed" | "playing" | "paused" | "seeking" | "buffering" | "stalled" | "muted"
                    | "volume-locked" | "target-within" | "local-link" | "current" | "past" | "future" | "-moz-focusring" | "has-slotted"
                    | "active-view-transition" | "target-current" | "filtered" | "interest-source" | "interest-target" | "xr-overlay" => Pseudo::NeverState,
                    "-webkit-any-link" | "-moz-any-link" => Pseudo::AnyLink,
                    "hover" => Pseudo::Hover,
                    "active" => Pseudo::Active,
                    "focus" => Pseudo::Focus,
                    "focus-visible" => Pseudo::FocusVisible,
                    "focus-within" => Pseudo::FocusWithin,
                    "visited" => Pseudo::Visited,
                    "target" => Pseudo::Target,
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
                if pseudo_element {
                    if lname == "highlight" {
                        let toks: Vec<&Token> = inner.iter().filter(|t| !matches!(t, Token::Whitespace)).collect();
                        return match toks.as_slice() {
                            [Token::Ident(n)] => Some(PseudoParse::Element(PseudoElement::Highlight(highlight_atom(n)))),
                            _ => None,
                        };
                    }
                    if lname == "slotted" {
                        let mut sub = self.subparser(inner);
                        return Some(PseudoParse::Class(Pseudo::Slotted(sub.parse_list_forgiving())));
                    }
                    if lname == "view-transition" {
                        return None;
                    }
                    if matches!(lname.as_str(), "view-transition-group" | "view-transition-image-pair" | "view-transition-old" | "view-transition-new") {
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
                        return Some(PseudoParse::Class(Pseudo::NeverState));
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
                    return Some(PseudoParse::Class(Pseudo::Never));
                }
                Some(PseudoParse::Class(match lname.as_str() {
                    "host" | "host-context" => {
                        let mut sub = self.subparser(inner);
                        let list = sub.parse_list_forgiving();
                        if lname == "host" {
                            Pseudo::Host(list)
                        } else {
                            Pseudo::HostContext(list)
                        }
                    }
                    "not" | "is" | "where" | "matches" | "-webkit-any" | "-moz-any" => {
                        let mut sub = self.subparser(inner);
                        // Forgiving selector list: drop invalid parts.
                        let mut list = if lname == "not" { sub.parse_list()? } else { sub.parse_list_forgiving() };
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
                        let list = sub.parse_relative_list();
                        if sub.vt_seen {
                            return None;
                        }
                        Pseudo::Has(list)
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
                    "heading" => {
                        // A comma-separated list of integers.
                        let mut levels = Vec::new();
                        let mut want_number = true;
                        for t in inner.iter().filter(|t| !matches!(t, Token::Whitespace)) {
                            match t {
                                Token::Number(value) if want_number && value.fract() == 0.0 => { levels.push(*value as i32); want_number = false; }
                                Token::Comma if !want_number => want_number = true,
                                _ => return None,
                            }
                        }
                        if want_number {
                            return None;
                        }
                        Pseudo::Heading(levels)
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
                    _ => Pseudo::Never,
                }))
            }
            _ => None,
        }
    }

    /// `:has()` argument: a list of relative selectors (`> a`, `+ b`, `c`).
    fn parse_relative_list(&mut self) -> Vec<(Combinator, Selector)> {
        let mut list = Vec::new();
        loop {
            self.skip_ws();
            if self.peek().is_none() {
                break;
            }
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
            match self.parse_complex() {
                Some(s) => list.push((comb, s)),
                None => {
                    while let Some(t) = self.peek() {
                        if *t == Token::Comma {
                            break;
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

    fn parse_list_forgiving(&mut self) -> Vec<Selector> {
        let mut list = Vec::new();
        loop {
            self.skip_ws();
            if self.peek().is_none() {
                break;
            }
            match self.parse_complex() {
                Some(s) => list.push(s),
                None => {
                    // skip to next comma
                    while let Some(t) = self.peek() {
                        if *t == Token::Comma {
                            break;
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
    let int = |n: f32| (n.is_finite() && n.fract() == 0.0 && n.abs() <= i32::MAX as f32).then_some(n as i32);
    let digits = |s: &str| (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse::<i32>().ok()).flatten();
    // The `A` part and what follows the `n` in the same token.
    let (a, rest, after): (i32, String, &[Token]) = match t {
        [Token::Ident(k)] if k.eq_ignore_ascii_case("odd") => return Some((2, 1)),
        [Token::Ident(k)] if k.eq_ignore_ascii_case("even") => return Some((2, 0)),
        [Token::Number(n)] => return Some((0, int(*n)?)),
        [Token::Dimension(n, u), after @ ..] if u.as_bytes().first().is_some_and(|c| c.eq_ignore_ascii_case(&b'n')) => (int(*n)?, u[1..].to_ascii_lowercase(), after),
        [Token::Delim('+'), Token::Ident(k), after @ ..] | [Token::Ident(k), after @ ..] if k.as_bytes().first().is_some_and(|c| c.eq_ignore_ascii_case(&b'n')) => {
            if matches!(t.first(), Some(Token::Delim('+'))) && k.starts_with('-') { return None; }
            (1, k[1..].to_ascii_lowercase(), after)
        }
        [Token::Ident(k), after @ ..] if k.len() >= 2 && k.starts_with('-') && k.as_bytes()[1].eq_ignore_ascii_case(&b'n') => (-1, k[2..].to_ascii_lowercase(), after),
        _ => return None,
    };
    let mut after = after;
    while let [Token::Whitespace, r @ ..] = after { after = r; }
    match rest.as_str() {
        "" => match after {
            [] => Some((a, 0)),
            [Token::Delim(sign @ ('+' | '-')), r @ ..] => {
                let mut r = r;
                while let [Token::Whitespace, x @ ..] = r { r = x; }
                match r {
                    [Token::Number(n)] if *n >= 0.0 => {
                        let b = int(*n)?;
                        Some((a, if *sign == '-' { -b } else { b }))
                    }
                    _ => None,
                }
            }
            // (A signed number token: `n +5`, `n -5`.)
            [Token::Number(n)] => Some((a, int(*n)?)),
            _ => None,
        },
        "-" => match after {
            [Token::Number(n)] if *n >= 0.0 => Some((a, -int(*n)?)),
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
    /// The id named by the URL fragment, for `:target`.
    pub target_id: Option<String>,
    /// Links (`<a>` / `<area>` with `href`) whose destination was visited:
    /// they match `:visited` instead of `:link`.
    pub visited: std::sync::Arc<std::collections::HashSet<NodeId>>,
    /// Query containers measured by the last layout (`@container`, `cq*`
    /// units).
    pub containers: std::sync::Arc<std::collections::HashMap<NodeId, crate::container::ContainerInfo>>,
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
    class_bits: Option<RefCell<HashMap<NodeId, u64, BuildNodeHasher>>>,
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

/// The filter bit of a class name.
fn class_bit(name: &str) -> u64 {
    let mut h: u32 = 0x811c_9dc5;
    for b in name.bytes() {
        h = (h ^ b as u32).wrapping_mul(0x0100_0193);
    }
    1u64 << (h % 63)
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

    /// The class filter of `node` (whose `class` attribute is `classes`),
    /// or all bits when the matcher keeps none.
    fn class_filter(&self, node: NodeId, classes: &str) -> u64 {
        let Some(cache) = &self.class_bits else { return u64::MAX };
        *cache.borrow_mut().entry(node).or_insert_with(|| classes.split_ascii_whitespace().fold(CLASS_BITS_DONE, |bits, c| bits | class_bit(c)))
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
            // (Checked on the part.)
            Pseudo::Part(_) if matcher.part_host.get() => {}
            Pseudo::Has(list) => {
                // Relative to the host, the shadow tree holds its descendants.
                let root = doc.shadow_root(host)?;
                ok &= list.iter().any(|(comb, sel)| match comb {
                    Combinator::Child => doc.child_elements(root).any(|ch| matcher.matches(sel, ch)),
                    Combinator::Descendant => doc.descendants(root).skip(1).any(|d| matcher.matches(sel, d)),
                    _ => false,
                });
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
    let mut host_part = sel.clone();
    if let Some(c) = host_part.compounds.last_mut() {
        c.pseudos.retain(|p| !matches!(p, Pseudo::Slotted(_)));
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

/// Does a `::part()` rule (see [`is_part_selector`]) match `node`, an
/// element of `host`'s shadow tree? Its `part` attribute must hold every
/// name, and the rest of the selector must match the host.
pub fn matches_part<'s>(matcher: &SelectorMatcher<'_, 's>, sel: &'s Selector, doc: &Document, node: NodeId, host: NodeId, own_tree: bool) -> bool {
    let Some(parts) = doc.attr(node, "part") else { return false };
    let Some(names) = sel.compounds.last().and_then(|c| c.pseudos.iter().find_map(|p| match p {
        Pseudo::Part(n) => Some(n),
        _ => None,
    })) else {
        return false;
    };
    if !names.iter().all(|n| parts.split_ascii_whitespace().any(|p| p == n)) {
        return false;
    }
    // `:host::part()` selects the parts of the rule's own host, from its
    // shadow tree (where the host is featureless); from the host's tree,
    // `:host` cannot match the host.
    let host_rule = sel.compounds.last().is_some_and(|c| c.pseudos.iter().any(|p| matches!(p, Pseudo::Host(_) | Pseudo::HostContext(_))));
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
        if t != "*" && *t != el.tag && !el.tag.eq_ignore_ascii_case(t) {
            return false;
        }
    }
    if let Some(id) = &c.id {
        if el.id() != Some(id.as_str()) {
            return false;
        }
    }
    if !c.classes.is_empty() {
        let class_attr = match el.attr("class") {
            Some(v) => v,
            None => return false,
        };
        // Most checks fail: the filter rejects them without scanning.
        let filter = matcher.class_filter(node, class_attr);
        let want = c.class_bits();
        if filter & want != want {
            return false;
        }
        for cls in &c.classes {
            if !class_attr.split_ascii_whitespace().any(|x| x == cls) {
                return false;
            }
        }
    }
    for a in &c.attrs {
        let ci = a.case_insensitive || (a.html_case_insensitive && doc.is_html && el.ns == rabbithole_dom::Namespace::Html);
        let matches_value = |v: &str| a.op == AttrOp::Exists || if ci {
            attr_op_matches_ci(&a.op, v, &a.value)
        } else {
            attr_op_matches(&a.op, v, &a.value)
        };
        let ok = if a.any_namespace || a.namespace.is_some() {
            el.attrs.iter().any(|(name, value)| {
                let ns = doc.attr_namespace(node, name);
                if !a.any_namespace && ns.unwrap_or("") != a.namespace.as_deref().unwrap_or("") { return false; }
                let local = if ns.is_some() { name.rsplit(':').next().unwrap_or(name) } else { name };
                local == a.name && matches_value(value)
            })
        } else {
            el.attr(&a.name).is_some_and(|v| matches_value(v) && doc.attr_namespace(node, &a.name).is_none())
        };
        if !ok {
            return false;
        }
    }
    // Structural pseudo-classes count siblings whether or not there is a
    // parent element: the root element is its only child (Selectors 4).
    for p in &c.pseudos {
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
            Pseudo::Has(list) => {
                let saved = matcher.unvisited.replace(true);
                let r = list.iter().any(|(comb, sel)| has_matches(*comb, sel, doc, node, state, matcher));
                matcher.unvisited.set(saved);
                r
            }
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
                    "optgroup" => Some(el.attr("disabled").is_some()),
                    "option" => Some(el.attr("disabled").is_some() || doc.parent(node).is_some_and(|p| doc.is_element(p, "optgroup") && doc.attr(p, "disabled").is_some())),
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
            Pseudo::Modal => doc.is_modal(node),
            Pseudo::PopoverOpen => doc.popover_open(node),
            Pseudo::Fullscreen => doc.is_fullscreen(node),
            Pseudo::NeverState => false,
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
                (Some(t), Some(id)) => t == id,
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
    let matcher = SelectorMatcher::new(doc, state);
    list.iter().any(|(comb, sel)| has_matches(*comb, sel, doc, node, state, &matcher))
}

/// `:has()` support: does any element related to `node` by `comb` match `sel`?
fn has_matches<'s>(comb: Combinator, sel: &'s Selector, doc: &Document, node: NodeId, _state: &MatchState, matcher: &SelectorMatcher<'_, 's>) -> bool {
    match comb {
        Combinator::Child => doc.child_elements(node).any(|c| matcher.matches(sel, c)),
        Combinator::Descendant => doc.descendants(node).skip(1).any(|d| matcher.matches(sel, d)),
        Combinator::NextSibling => next_element_sibling(doc, node).map(|s| matcher.matches(sel, s)).unwrap_or(false),
        Combinator::SubsequentSibling => {
            let mut cur = next_element_sibling(doc, node);
            while let Some(s) = cur {
                if matcher.matches(sel, s) {
                    return true;
                }
                cur = next_element_sibling(doc, s);
            }
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tokenizer::Tokenizer;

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
    if el.tag == "textarea" || (el.tag == "input" && el.attr("type").is_none_or(|t| matches!(t.to_ascii_lowercase().as_str(), "text" | "search" | "tel" | "url" | "email"))) {
        return el.attr("value").and_then(first_strong_rtl).unwrap_or(false);
    }
    auto_direction(doc, node).unwrap_or(false)
}
