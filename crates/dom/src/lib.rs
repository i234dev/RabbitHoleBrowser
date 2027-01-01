//! A compact arena-based DOM.
//!
//! Nodes live in a `Vec` and reference each other by index (`NodeId`), which
//! keeps the tree cheap to build and trivially `Send`.

use std::collections::{HashMap, HashSet};
use std::fmt;

use child_lists::ChildChange;

mod adoption;
mod browser_mark;
pub mod child_lists;
pub mod input_value;
mod details;
mod form;
mod history;
mod index;
mod live;
mod select;
mod selection;
mod serialization;
mod stable_node;
mod templates;
mod user_entry;
mod xmlser;
pub use adoption::{AdoptedTree, AdoptionSnapshot};
pub use browser_mark::BrowserMark;
pub use details::DetailsToggle;
pub use history::{EditMutation, EditReplay};
pub use selection::{CustomHighlight, DocSelection, HighlightRange, SelectionRange};
pub use serialization::{serialize_html, SerializationSource};
pub use stable_node::{NodeLocation, StableNode, WeakStableNode};
pub use templates::{TemplateDocument, TemplateEndpoint};
pub use xmlser::{serialize_xml, serialize_xml_children, XML_NS, XMLNS_NS};
pub use live::{BoundaryPoint, IteratorPosition};

pub type NodeId = usize;

/// The pseudo attribute name a view transition change is recorded under
/// (style dependency of `:active-view-transition`); it is never stored.
pub const VIEW_TRANSITION_ATTR: &str = "data-rh-view-transition";

/// Registry association fixed when an element or shadow root is created.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CustomElementRegistry {
    #[default]
    Global,
    Null { keep: bool },
    Scoped(u64),
}

impl CustomElementRegistry {
    pub fn is_null(self) -> bool {
        matches!(self, Self::Null { .. })
    }

    pub fn for_parsed_child(self) -> Self {
        if self.is_null() { Self::Null { keep: false } } else { self }
    }

    fn effective_global(self) -> Self {
        if self == Self::Global { self } else { Self::Null { keep: false } }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NodeCopy {
    Local,
    DomClone,
    Adoption,
}

/// Text-control offsets use UTF-16 code units, as the HTML selection API does.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ControlSelection {
    pub start: usize,
    pub end: usize,
    pub direction: ControlDirection,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ControlDirection {
    #[default]
    None,
    Forward,
    Backward,
}

mod char_data;
pub use char_data::CharacterData;

#[derive(Debug, Clone)]
pub enum NodeData {
    Document,
    Element(ElementData),
    Text(CharacterData),
    Comment(CharacterData),
    /// A `<!DOCTYPE>` node (a child of the document).
    Doctype(DoctypeData),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct DoctypeData {
    pub name: String,
    pub public_id: String,
    pub system_id: String,
}

/// An element's namespace.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Namespace {
    #[default]
    Html,
    Svg,
    MathMl,
    /// No namespace (`createElementNS(null, ...)`).
    None,
    /// Any other namespace URI.
    Other(String),
}

impl Namespace {
    pub const HTML: &'static str = "http://www.w3.org/1999/xhtml";
    pub const SVG: &'static str = "http://www.w3.org/2000/svg";
    pub const MATHML: &'static str = "http://www.w3.org/1998/Math/MathML";

    pub fn from_uri(uri: Option<&str>) -> Namespace {
        match uri {
            None | Some("") => Namespace::None,
            Some(Self::HTML) => Namespace::Html,
            Some(Self::SVG) => Namespace::Svg,
            Some(Self::MATHML) => Namespace::MathMl,
            Some(u) => Namespace::Other(u.to_string()),
        }
    }

    /// The namespace URI (`None` for no namespace).
    pub fn uri(&self) -> Option<&str> {
        match self {
            Namespace::Html => Some(Self::HTML),
            Namespace::Svg => Some(Self::SVG),
            Namespace::MathMl => Some(Self::MATHML),
            Namespace::None => None,
            Namespace::Other(u) => Some(u),
        }
    }
}

/// The page margins that a frame element sets for its document, in px. An
/// attribute that is present without a number gives the default of 8.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameMargins {
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// A body margin attribute: a non-negative integer, or the default.
pub fn page_margin(value: &str) -> u32 {
    let value = value.trim_start_matches([' ', '\t', '\n', '\x0c', '\r']);
    let (negative, digits) = match value.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, value.strip_prefix('+').unwrap_or(value)),
    };
    let digits = &digits[..digits.bytes().take_while(u8::is_ascii_digit).count()];
    if digits.is_empty() || (negative && digits.bytes().any(|d| d != b'0')) { return 8; }
    digits.parse().unwrap_or(MAX_PAGE_MARGIN).min(MAX_PAGE_MARGIN)
}

/// Largest margin taken from an attribute. No page needs more, and the value
/// of a frame element goes to another process.
pub const MAX_PAGE_MARGIN: u32 = 1_000_000;

impl FrameMargins {
    /// Of the frame element `node` of `doc`.
    pub fn of(doc: &Document, node: NodeId) -> Self {
        let read = |name| doc.attr(node, name).map(page_margin);
        if !doc.is_element(node, "iframe") && !doc.is_element(node, "frame") { return Self::default(); }
        Self { width: read("marginwidth"), height: read("marginheight") }
    }
}

/// How the document was parsed (HTML "quirks mode", from the DOCTYPE).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum QuirksMode {
    #[default]
    NoQuirks,
    LimitedQuirks,
    Quirks,
}

#[derive(Debug, Clone)]
pub struct ElementData {
    /// Local name: lower-cased for HTML elements (`div`, `a`, `img`, ...),
    /// as given for elements in other namespaces.
    pub tag: String,
    /// Attributes in source order; names lower-cased.
    pub attrs: Vec<(String, String)>,
    /// Namespace (HTML unless created in foreign content or through
    /// `createElementNS`).
    pub ns: Namespace,
    /// Namespace prefix (`p` for `createElementNS(ns, "p:x")`).
    pub prefix: Option<String>,
}

impl ElementData {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    pub fn has_class(&self, class: &str) -> bool {
        self.attr("class")
            .map(|c| c.split_ascii_whitespace().any(|x| x == class))
            .unwrap_or(false)
    }

    pub fn id(&self) -> Option<&str> {
        self.attr("id")
    }
}

#[derive(Debug, Clone)]
pub struct Node {
    pub parent: Option<NodeId>,
    pub first_child: Option<NodeId>,
    pub last_child: Option<NodeId>,
    pub prev_sibling: Option<NodeId>,
    pub next_sibling: Option<NodeId>,
    pub data: NodeData,
}

/// One recorded DOM change (see [`Document::track_mutations`]).
#[derive(Debug, Clone, PartialEq)]
pub enum Mutation {
    /// Attribute `name` (lower-cased) of `node` changed; `old` is the value
    /// before the change (`None` = absent).
    Attr { node: NodeId, name: String, old: Option<String> },
    /// `child` was inserted into or removed from `parent`.
    Children { parent: NodeId, child: NodeId },
    /// Character data of a text/comment node changed.
    Text { node: NodeId },
    /// Unknown change through `node_mut` / `element_mut` (treat the node as
    /// completely changed).
    Node { node: NodeId },
}

/// Change log consumed by the style/layout engine to restyle and relayout
/// only what changed.
#[derive(Debug, Clone, Default)]
pub struct MutationLog {
    pub entries: Vec<Mutation>,
    /// More changes than [`MutationLog::CAP`] happened: treat everything as
    /// changed.
    pub overflow: bool,
}

impl MutationLog {
    /// Beyond this many entries the log degrades to "everything changed".
    /// (Entries of one parent are handled once past a few, so a list
    /// re-rendered on every added item stays cheaper to apply than a full
    /// restyle and relayout of a large page.)
    pub const CAP: usize = 100_000;

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && !self.overflow
    }
}

#[derive(Clone, Debug, Default)]
struct FrameOwners {
    attached: Vec<NodeId>,
    detached: Vec<NodeId>,
}

/// A value whose every mutable access is stamped with a fresh,
/// process-wide unique number, so readers can tell cheaply whether it may
/// have changed (style sources kept outside the node tree).
#[derive(Debug, Clone, Default)]
pub struct Tracked<T> {
    inner: T,
    stamp: u64,
}

impl<T> Tracked<T> {
    /// Changes whenever the value was borrowed mutably.
    pub fn stamp(&self) -> u64 {
        self.stamp
    }
}

impl<T> std::ops::Deref for Tracked<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.inner
    }
}

impl<T> std::ops::DerefMut for Tracked<T> {
    fn deref_mut(&mut self) -> &mut T {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        self.stamp = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        &mut self.inner
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ShadowInfo {
    pub open: bool,
    pub delegates_focus: bool,
    pub manual: bool,
    pub clonable: bool,
    pub serializable: bool,
    pub declarative: bool,
    pub available_to_internals: bool,
    /// Declarative roots marked to retain a null custom element registry.
    pub keep_registry_null: bool,
}

/// DOM "valid element local name".
pub fn valid_element_local_name(s: &str) -> bool {
    let mut it = s.chars();
    let Some(first) = it.next() else { return false };
    if first.is_ascii_alphabetic() {
        return !s.chars().any(|c| matches!(c, '\0' | '\t' | '\n' | '\u{c}' | '\r' | ' ' | '/' | '>'));
    }
    if !(first == ':' || first == '_' || first as u32 >= 0x80) {
        return false;
    }
    it.all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | ':' | '_') || c as u32 >= 0x80)
}

/// HTML custom element names are valid DOM local names with an ASCII
/// lowercase initial, at least one hyphen and no ASCII uppercase letters.
pub fn valid_custom_element_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_lowercase()) && name.contains('-')
        && !name.bytes().any(|c| c.is_ascii_uppercase()) && valid_element_local_name(name)
        && !matches!(name, "annotation-xml" | "color-profile" | "font-face" | "font-face-src" | "font-face-uri" | "font-face-format" | "font-face-name" | "missing-glyph")
}

/// Identity of one live document incarnation. A rendering/DOM clone owns a
/// fresh identity, so snapshots cannot keep the original incarnation alive.
struct DocumentIdentity(std::sync::Arc<std::sync::atomic::AtomicBool>);
impl DocumentIdentity {
    fn new() -> Self { Self(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true))) }
}
impl Clone for DocumentIdentity {
    fn clone(&self) -> Self { Self::new() }
}

#[derive(Clone, Debug)]
pub struct DocumentWeak(std::sync::Weak<std::sync::atomic::AtomicBool>);
impl DocumentWeak {
    /// Whether this document can still be resolved as the frame's document.
    pub fn is_active_frame_document(&self) -> bool {
        self.0.upgrade().is_some_and(|active| active.load(std::sync::atomic::Ordering::Relaxed))
    }

    pub fn is_for(&self, document: &Document) -> bool {
        self.0.as_ptr() == std::sync::Arc::as_ptr(&document.identity.0)
    }

    /// The same document as `other`'s?
    pub fn ptr_eq(&self, other: &DocumentWeak) -> bool {
        self.0.ptr_eq(&other.0)
    }

    pub fn is_for_live_points(&self, document: &Document) -> bool {
        document.live_point_identity.as_ref().is_some_and(|id| self.0.as_ptr() == std::sync::Arc::as_ptr(&id.0))
    }
}
impl PartialEq for DocumentWeak {
    fn eq(&self, other: &Self) -> bool { self.0.ptr_eq(&other.0) }
}
impl Eq for DocumentWeak {}
impl std::hash::Hash for DocumentWeak {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::hash::Hash::hash(&self.0.as_ptr(), state);
    }
}

#[derive(Clone, Copy)]
struct OpenPopover {
    source: Option<NodeId>,
    mode: &'static str,
}

#[derive(Clone, Default)]
enum DocumentAutofocus {
    #[default]
    Absent,
    Candidates(Vec<NodeId>),
    Processed,
}

static SHEET_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn next_sheet_gen() -> u64 {
    SHEET_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

#[derive(Clone)]
pub struct Document {
    identity: DocumentIdentity,
    style_samples: std::collections::hash_map::RandomState,
    // Live range slots survive document.open(), which resets the history
    // incarnation while retaining the DOM arena.
    live_point_identity: Option<DocumentIdentity>,
    history: history::History,
    pub nodes: Vec<Node>,
    child_lists: child_lists::ChildLists,
    stable_nodes: stable_node::StableNodes,
    /// Incremented on every mutation made through the `Document` API.
    epoch: u64,
    /// Changes (to a process-unique value) whenever the set, order, source
    /// or refusal of `<style>` / `<link>` / `<base>` elements may have
    /// changed: the `document.styleSheets` cache key.
    sheet_gen: u64,
    /// Record mutations into `log` (off while parsing).
    tracking: bool,
    log: MutationLog,
    /// Shadow host → its shadow root. A shadow root is an element node
    /// tagged `#shadow-root` that has no parent (it is not a child of the
    /// host); its children form the shadow tree.
    pub shadow_roots: HashMap<NodeId, NodeId>,
    /// Shadow root → its host.
    pub shadow_hosts: HashMap<NodeId, NodeId>,
    /// The last remembered content size (physical width, height) of
    /// elements with `contain-intrinsic-size: auto` (CSS Sizing 4 §6.3).
    pub remembered_sizes: HashMap<NodeId, (Option<f32>, Option<f32>)>,
    /// `content-visibility: hidden` elements whose contents are laid out
    /// until the next rendering update, to answer a geometry query
    /// (CSS Contain 2 §4).
    pub forced_contents: std::collections::HashSet<NodeId>,
    /// Active texts of constructed stylesheets adopted by the document (key
    /// `Document::ROOT`) or by a shadow root (`adoptedStyleSheets`). An empty
    /// entry tracks a shadow root with only disabled adopted sheets.
    pub adopted_styles: Tracked<HashMap<NodeId, Vec<String>>>,
    /// CSS-connected font faces (the document's `@font-face` rules) that
    /// `document.fonts` lists (CSS Font Loading §2.1).
    pub css_font_faces: Vec<CssFontFace>,
    /// CSSOM-modified sheets of `<style>` / `<link>` elements:
    /// element → (element source text when modified, sheet text to render).
    /// Ignored once the element's own text changes.
    pub sheet_overrides: Tracked<HashMap<NodeId, (String, String)>>,
    /// Custom elements whose constructor ran (`:defined`).
    pub defined_custom: std::collections::HashSet<NodeId>,
    /// Elements whose `style` attribute a CSP `style-src-attr` refused. Any
    /// write to the attribute clears the flag; CSP-aware callers re-add it.
    pub csp_blocked_style_attrs: std::collections::HashSet<NodeId>,
    // A Typed OM write can retain a type lost when parsing the same
    // attribute as CSS text. Mark only those elements, one bit per property.
    typed_style_flags: Option<Box<HashMap<NodeId, u8>>>,
    /// `<style>` / `<link>` elements whose sheet was refused (CSP or SRI).
    pub blocked_sheets: std::collections::HashSet<NodeId>,
    /// `<link>` elements whose `disabled` attribute was removed: an alternate
    /// style sheet applies only once "explicitly enabled" (HTML, "the link
    /// element").
    pub enabled_sheet_links: std::collections::HashSet<NodeId>,
    custom_element_registries: HashMap<NodeId, CustomElementRegistry>,
    /// Built-in custom element names fixed at creation, independent of the
    /// mutable `is` content attribute.
    custom_element_is: HashMap<NodeId, String>,
    /// `<template>` element → its content (a parentless `#fragment` node):
    /// a template's children live there, not in the tree.
    template_contents: HashMap<NodeId, TemplateEndpoint>,
    template_hosts: HashMap<NodeId, TemplateEndpoint>,
    template_document: Option<TemplateDocument>,
    is_template_document: bool,
    /// Attachment options belong to the root for its entire lifetime.
    pub shadow_info: HashMap<NodeId, ShadowInfo>,
    /// The same-document portion of each slot's ordered manual assignment.
    manual_slot_nodes: HashMap<NodeId, Vec<NodeId>>,
    /// The inverse of `manual_slot_nodes` for flat-tree parent lookups.
    manual_slot_for: HashMap<NodeId, NodeId>,
    /// Text nodes that are CDATA sections (`CDATASection`).
    pub cdata: std::collections::HashSet<NodeId>,
    /// Comment nodes that are processing instructions, with their target
    /// (`ProcessingInstruction`; the data is the comment text).
    pub pi_targets: HashMap<NodeId, String>,
    /// Script elements whose "already started" flag is set (parsed by a
    /// fragment parser or a parser without scripting, or already run);
    /// copied when the element is cloned or imported.
    pub script_started: std::collections::HashSet<NodeId>,
    /// SVG script text supplied by the document parser.
    parsed_svg_script_text: HashMap<NodeId, String>,
    /// Assigning srcdoc starts a new navigation even if its text is unchanged.
    /// The frame synchronizer consumes assignments once per turn.
    pub pending_srcdoc: std::collections::HashSet<NodeId>,
    /// Assigning src can replace deferred navigation even when the text is unchanged.
    pub pending_iframe_src: std::collections::HashSet<NodeId>,
    /// Browsing-context owners tracked independently of the style mutation log.
    frame_owners: Option<Box<FrameOwners>>,
    /// Ordered notifications of changes to the presence of a details open attribute.
    pending_details_toggles: Vec<DetailsToggle>,
    /// Fast path for documents that have never had a nonempty details name.
    has_named_details: bool,
    autofocus: DocumentAutofocus,
    /// `marginwidth` and `marginheight` of the frame element this document is
    /// in: body margins when the body has no attribute for them (HTML §15.3.3).
    pub frame_margins: FrameMargins,
    /// Quirks mode decided by the parser from the DOCTYPE.
    pub quirks_mode: QuirksMode,
    /// Whether a document parser may attach declarative shadow roots.
    pub allow_declarative_shadow_roots: bool,
    /// Arena length after HTML token processing, before generated copies.
    pub html_parser_token_end: Option<NodeId>,
    /// An HTML document (`false` for XML documents made by
    /// `createDocument`): decides `tagName` upper-casing.
    pub is_html: bool,
    /// Whether the document is an HTML editing host.
    pub design_mode: bool,
    /// Live range boundary points, updated by tree and text mutations
    /// (DOM §5.5 "live ranges"). Slots are freed with `remove_live_point`.
    pub live_points: Vec<Option<BoundaryPoint>>,
    /// Live NodeIterator positions (reference / candidate nodes), updated
    /// by the "pre-removing steps".
    pub live_iterators: Vec<Option<IteratorPosition>>,
    /// The selection's range (Selection API), as live point slots.
    selection: Option<DocSelection>,
    selection_generation: u64,
    /// `CSS.highlights` (CSS Custom Highlight API), for painting.
    custom_highlights: Vec<CustomHighlight>,
    /// Current values of form controls changed by the user or a script
    /// (HTML "dirty value"); the `value` attribute stays the default value.
    pub control_values: HashMap<NodeId, String>,
    /// The default of each `<output>` whose value was set.
    pub output_defaults: HashMap<NodeId, String>,
    image_submit_coordinates: HashMap<NodeId, (i32, i32)>,
    /// Caret/selection state, independent of live DOM Range boundaries.
    pub control_selections: HashMap<NodeId, ControlSelection>,
    /// Checkedness of checkboxes / radio buttons changed by the user or a
    /// script (HTML "dirty checkedness"); the `checked` attribute stays the
    /// default.
    pub checkedness: HashMap<NodeId, bool>,
    /// Counts changes of control values, checkedness and selectedness.
    control_epoch: u64,
    /// Inputs that have been password fields and are something else now.
    was_password: std::collections::HashSet<NodeId>,
    /// Controls and editing hosts the user entered something into (`user_entry`).
    user_entries: Vec<NodeId>,
    /// Live option selectedness and dirtiness, independent of default attributes.
    option_states: HashMap<NodeId, select::OptionState>,
    /// Playback state of `<audio>` / `<video>` elements for their native
    /// controls (set by the media bindings, read when painting).
    pub media_ui: HashMap<NodeId, MediaUi>,
    /// The document's character encoding name (`document.characterSet`;
    /// also the query encoding of its URLs).
    pub character_set: String,
    /// The document's content type (`document.contentType`).
    pub content_type: String,
    /// Namespaces of namespaced attributes, keyed by (element, qualified
    /// name as stored in `ElementData::attrs`); absent means no namespace.
    pub attr_namespaces: HashMap<(NodeId, String), String>,
    /// Optional reference-target ID of each shadow root.
    shadow_reference_targets: HashMap<NodeId, String>,
    /// The document's URL when it differs from its browsing context's
    /// (documents made by `DOMParser` take their creator's URL).
    pub url: Option<String>,
    /// The base URL inherited by an about:blank or about:srcdoc document.
    pub fallback_base: Option<String>,
    /// A clone's snapshot of the source's effective base URL, used when
    /// the clone does not have a `<base href>` element of its own.
    pub base_url_override: Option<String>,
    /// Elements painted above the document, in opening order.
    pub top_layer: Vec<NodeId>,
    /// Elements whose fullscreen flag is set, in the order they entered
    /// fullscreen (they are also in the top layer).
    pub fullscreen: Vec<NodeId>,
    /// Fullscreen elements that were modal dialogs before (they stay in the
    /// top layer when they leave fullscreen).
    fullscreen_modal: std::collections::HashSet<NodeId>,
    /// What the user had the browser do to elements (`browser_mark`).
    browser_marks: HashMap<NodeId, BrowserMark>,
    /// The types of the document's active view transition (`None`: no
    /// active transition), for `:active-view-transition(-type)`.
    view_transition_types: Option<Vec<String>>,
    pending_pointer_capture: Option<NodeId>,
    pointer_over: Option<NodeId>,
    pointer_over_removed: bool,
    close_order: HashMap<NodeId, u64>,
    next_close_sequence: u64,
    open_popovers: HashMap<NodeId, OpenPopover>,
    popover_hint_parent: Option<NodeId>,
    pub explicit_popover_targets: HashMap<NodeId, NodeId>,
    explicit_command_targets: HashMap<NodeId, NodeId>,
    /// Elements by attribute value and class, for queries.
    lookup: index::LookupIndex,
    /// Every `<iframe>`, `<frame>` and `<object>` ever made here, wherever it is now.
    frame_like: Vec<NodeId>,
}

/// A CSS-connected `FontFace`: its descriptors serialized as CSS and its
/// load status (`"unloaded"`, `"loaded"` or `"error"`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CssFontFace {
    pub family: String,
    pub style: String,
    pub weight: String,
    pub stretch: String,
    pub unicode_range: String,
    pub display: String,
    /// Whether it has a `url()` source to load. The URL itself stays in the
    /// engine: the sheet it came from may not be readable by the page.
    pub has_url: bool,
    pub status: &'static str,
}

/// What the native media controls show.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MediaUi {
    pub paused: bool,
    /// Seconds.
    pub time: f64,
    /// Seconds (NaN unknown, infinite for streams).
    pub duration: f64,
    pub muted: bool,
    pub volume: f64,
    /// End of the buffered range containing the position (seconds).
    pub buffered_end: f64,
    /// The video may not start by itself and waits for a tap: it shows a
    /// play button over its poster (or a dark box).
    pub blocked: bool,
    /// The user tapped the button and the video is starting: the button
    /// stays until the first picture shows (`blocked` is still set).
    pub starting: bool,
}

impl Default for Document {
    fn default() -> Self {
        Self::new()
    }
}

impl Document {
    pub const ROOT: NodeId = 0;
    /// `adopted_styles` key of the `@font-face` rules for fonts added
    /// through `document.fonts` (CSS Font Loading).
    pub const SCRIPT_FONT_FACES: NodeId = usize::MAX;
    /// `adopted_styles` key of the `@property` rules of the custom
    /// properties registered with `CSS.registerProperty()`.
    pub const SCRIPT_PROPERTIES: NodeId = usize::MAX - 1;

    pub fn new() -> Self {
        Document {
            identity: DocumentIdentity::new(),
            style_samples: std::collections::hash_map::RandomState::new(),
            live_point_identity: None,
            history: history::History::default(),
            nodes: vec![Node {
                parent: None,
                first_child: None,
                last_child: None,
                prev_sibling: None,
                next_sibling: None,
                data: NodeData::Document,
            }],
            epoch: 0,
            sheet_gen: next_sheet_gen(),
            child_lists: Default::default(),
            stable_nodes: Default::default(),
            tracking: false,
            log: MutationLog::default(),
            shadow_roots: HashMap::new(),
            shadow_hosts: HashMap::new(),
            remembered_sizes: HashMap::new(),
            forced_contents: Default::default(),
            adopted_styles: Tracked::default(),
            css_font_faces: Vec::new(),
            sheet_overrides: Tracked::default(),
            defined_custom: std::collections::HashSet::new(),
            custom_element_registries: HashMap::new(),
            custom_element_is: HashMap::new(),
            template_contents: HashMap::new(),
            template_hosts: HashMap::new(),
            template_document: None,
            is_template_document: false,
            shadow_info: HashMap::new(),
            manual_slot_nodes: HashMap::new(),
            manual_slot_for: HashMap::new(),
            cdata: std::collections::HashSet::new(),
            pi_targets: HashMap::new(),
            script_started: std::collections::HashSet::new(),
            parsed_svg_script_text: HashMap::new(),
            pending_srcdoc: Default::default(),
            pending_iframe_src: Default::default(),
            csp_blocked_style_attrs: Default::default(),
            typed_style_flags: None,
            blocked_sheets: Default::default(),
            enabled_sheet_links: Default::default(),
            frame_owners: None,
            pending_details_toggles: Vec::new(),
            has_named_details: false,
            autofocus: DocumentAutofocus::default(),
            frame_margins: FrameMargins::default(),
            quirks_mode: QuirksMode::NoQuirks,
            allow_declarative_shadow_roots: false,
            html_parser_token_end: None,
            is_html: true,
            design_mode: false,
            live_points: Vec::new(),
            live_iterators: Vec::new(),
            selection: None,
            selection_generation: 0,
            custom_highlights: Vec::new(),
            control_values: HashMap::new(),
            output_defaults: HashMap::new(),
            image_submit_coordinates: HashMap::new(),
            control_selections: HashMap::new(),
            checkedness: HashMap::new(),
            control_epoch: 0,
            was_password: Default::default(),
            user_entries: Vec::new(),
            option_states: HashMap::new(),
            media_ui: HashMap::new(),
            character_set: "UTF-8".to_string(),
            content_type: "text/html".to_string(),
            attr_namespaces: HashMap::new(),
            shadow_reference_targets: HashMap::new(),
            url: None,
            fallback_base: None,
            base_url_override: None,
            top_layer: Vec::new(),
            fullscreen: Vec::new(),
            fullscreen_modal: Default::default(),
            browser_marks: HashMap::new(),
            view_transition_types: None,
            pending_pointer_capture: None,
            pointer_over: None,
            pointer_over_removed: false,
            close_order: HashMap::new(),
            next_close_sequence: 0,
            open_popovers: HashMap::new(),
            popover_hint_parent: None,
            explicit_popover_targets: HashMap::new(),
            explicit_command_targets: HashMap::new(),
            lookup: index::LookupIndex::default(),
            frame_like: Vec::new(),
        }
    }

    // ------------------------------------------------------- change tracking

    /// One repeatable CSS draw per key for the document's lifetime.
    /// Rendering snapshots clone the state. No per-element cache is needed.
    pub fn style_sample(&self, key: impl std::hash::Hash) -> f64 {
        use std::hash::BuildHasher;
        let bits = self.style_samples.hash_one(key) >> 11;
        bits as f64 / ((1u64 << 53) as f64)
    }

    /// Mutation counter: changes whenever the tree, an attribute or text
    /// changes through this API.
    pub fn weak_identity(&self) -> DocumentWeak { DocumentWeak(std::sync::Arc::downgrade(&self.identity.0)) }

    /// Invalidate frame-relative bindings before this arena is dropped or
    /// retained as an auxiliary document.
    pub fn retire_frame_document(&self) {
        if let Some(identity) = &self.live_point_identity {
            identity.0.store(false, std::sync::atomic::Ordering::Relaxed);
        }
    }

    pub fn live_point_identity(&mut self) -> DocumentWeak {
        let identity = self.live_point_identity.get_or_insert_with(DocumentIdentity::new);
        DocumentWeak(std::sync::Arc::downgrade(&identity.0))
    }

    /// Temporarily lend the arena to a parser. A frame's stable address
    /// must still identify the empty slot into which it will be restored.
    pub fn lend_to_parser(&mut self) -> Self {
        let mut slot = Self::new();
        slot.live_point_identity = self.live_point_identity.as_ref().map(|id| DocumentIdentity(id.0.clone()));
        std::mem::replace(self, slot)
    }

    /// document.open replaces an incarnation while retaining the arena/Realm.
    /// Ordinary DOM mutations preserve this identity.
    pub fn replace_identity(&mut self) {
        self.identity = DocumentIdentity::new();
        self.forget_browser_marks();
        self.history = history::History::default();
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Stylesheet generation: unchanged while no `<style>`/`<link>`/`<base>`
    /// element was added, removed, moved or changed (text, attributes) and
    /// no sheet was refused or allowed. Unique across documents.
    pub fn sheet_gen(&self) -> u64 {
        self.sheet_gen
    }

    /// Invalidate everything keyed on [`Document::sheet_gen`].
    pub fn bump_sheet_gen(&mut self) {
        self.sheet_gen = next_sheet_gen();
    }

    fn sheet_tag(&self, id: NodeId) -> bool {
        matches!(self.tag(id), Some("style" | "link" | "base"))
    }

    /// Could this mutation change which stylesheets the tree holds?
    fn affects_sheets(&self, m: &Mutation) -> bool {
        match m {
            Mutation::Attr { node, .. } => self.sheet_tag(*node),
            Mutation::Text { node } => self.parent(*node).is_some_and(|p| self.sheet_tag(p)),
            Mutation::Node { node } => self.sheet_tag(*node) || self.parent(*node).is_some_and(|p| self.sheet_tag(p)),
            Mutation::Children { parent, child } => {
                if self.sheet_tag(*parent) || self.sheet_tag(*child) {
                    return true;
                }
                match &self.nodes[*child].data {
                    NodeData::Text(_) | NodeData::Comment(_) => false,
                    NodeData::Element(_) => {
                        // A subtree moving in or out may carry sheets;
                        // give up (invalidate) on large ones.
                        let mut budget = 256usize;
                        let mut stack = vec![*child];
                        while let Some(n) = stack.pop() {
                            let mut c = self.nodes[n].first_child;
                            while let Some(k) = c {
                                if self.sheet_tag(k) || budget == 0 {
                                    return true;
                                }
                                budget -= 1;
                                if self.nodes[k].first_child.is_some() {
                                    stack.push(k);
                                }
                                c = self.nodes[k].next_sibling;
                            }
                        }
                        false
                    }
                    _ => true,
                }
            }
        }
    }

    /// Start (or stop) recording mutations for [`Document::take_mutations`].
    /// Starting clears any previous log.
    pub fn track_mutations(&mut self, on: bool) {
        self.tracking = on;
        self.log = MutationLog::default();
    }

    pub fn is_tracking_mutations(&self) -> bool {
        self.tracking
    }

    /// Are there recorded, not yet taken mutations?
    pub fn has_mutations(&self) -> bool {
        !self.log.is_empty()
    }

    /// The recorded mutations so far (not cleared).
    pub fn mutations(&self) -> &MutationLog {
        &self.log
    }

    /// Take (and clear) the recorded mutations.
    pub fn take_mutations(&mut self) -> MutationLog {
        std::mem::take(&mut self.log)
    }

    fn record(&mut self, m: Mutation) {
        self.epoch += 1;
        if self.affects_sheets(&m) {
            self.sheet_gen = next_sheet_gen();
        }
        if !self.sheet_overrides.is_empty() {
            let owner = match &m {
                Mutation::Children { parent, .. } => Some(*parent),
                Mutation::Text { node } => self.parent(*node),
                _ => None,
            };
            if let Some(owner) = owner.filter(|&n| self.sheet_overrides.contains_key(&n) && self.element(n).is_some_and(|e| e.tag == "style")) {
                self.sheet_overrides.remove(&owner);
            }
        }
        if !self.tracking || self.log.overflow {
            return;
        }
        // Changes inside disconnected subtrees render nothing: inserting
        // such a subtree is logged (and restyles and relays out all of it)
        // when it is connected. Building one (an `innerHTML` fragment, a
        // framework's detached tree) must not fill the log.
        let connected = match &m {
            Mutation::Children { parent, .. } => self.is_connected(*parent),
            Mutation::Attr { node, .. } | Mutation::Text { node } => self.is_connected(*node),
            Mutation::Node { .. } => true,
        };
        if !connected {
            return;
        }
        if self.log.entries.len() >= MutationLog::CAP {
            self.log.entries.clear();
            self.log.overflow = true;
            return;
        }
        self.log.entries.push(m);
    }

    pub fn create(&mut self, data: NodeData) -> NodeId {
        self.nodes.push(Node {
            parent: None,
            first_child: None,
            last_child: None,
            prev_sibling: None,
            next_sibling: None,
            data,
        });
        let id = self.nodes.len() - 1;
        if self.lookup.active() {
            if let NodeData::Element(el) = &self.nodes[id].data {
                self.lookup.add_element(id, el, false);
            }
        }
        self.note_frame_like(id);
        self.note_created_disclosure(id);
        if matches!(self.autofocus, DocumentAutofocus::Absent) && self.has_autofocus_attribute(id) {
            self.autofocus = DocumentAutofocus::Candidates(Vec::new());
        }
        id
    }

    fn note_frame_like(&mut self, id: NodeId) {
        if matches!(&self.nodes[id].data, NodeData::Element(el) if matches!(el.tag.as_str(), "iframe" | "frame" | "object")) {
            self.frame_like.push(id);
        }
    }

    /// The `<iframe>`, `<frame>` and `<object>` elements in the tree of `root`, in tree order.
    /// (Pages have few, and are asked for them after every change.)
    pub fn frame_like_elements(&self, root: NodeId) -> Vec<NodeId> {
        let mut found = self.frame_like.clone();
        self.retain_descendants_in_order(root, &mut found);
        debug_assert_eq!(found, self.descendants(root).filter(|&n| matches!(self.tag(n), Some("iframe" | "frame" | "object"))).collect::<Vec<_>>());
        found
    }

    pub fn create_element(&mut self, tag: &str, attrs: Vec<(String, String)>) -> NodeId {
        self.create_html_element(tag.to_ascii_lowercase(), None, attrs)
    }

    /// Create an element in namespace `ns` with local name `local` (kept
    /// as given) and an optional prefix.
    pub fn create_element_ns(&mut self, ns: Namespace, prefix: Option<String>, local: &str, attrs: Vec<(String, String)>) -> NodeId {
        // The local name as given, in every namespace (`createElementNS`,
        // XML parsing); the HTML parser lower-cases HTML names itself.
        let tag = local.to_string();
        if ns == Namespace::Html {
            self.create_html_element(tag, prefix, attrs)
        } else {
            self.create(NodeData::Element(ElementData { tag, attrs, ns, prefix }))
        }
    }

    fn create_html_element(&mut self, tag: String, prefix: Option<String>, attrs: Vec<(String, String)>) -> NodeId {
        let is = attrs.iter().find(|(name, _)| name == "is").map(|(_, value)| value.clone());
        let open_details = tag == "details" && attrs.iter().any(|(name, _)| name == "open");
        let null_registry = attrs.iter().any(|(name, _)| name == "customelementregistry");
        let element = self.create(NodeData::Element(ElementData { tag, attrs, ns: Namespace::Html, prefix }));
        if null_registry {
            self.set_custom_element_registry(element, CustomElementRegistry::Null { keep: true });
        }
        if open_details {
            self.note_details_toggle(element, true);
        }
        if let Some(is) = is {
            self.custom_element_is.insert(element, is);
        }
        element
    }

    pub fn custom_element_is(&self, node: NodeId) -> Option<&str> {
        self.custom_element_is.get(&node).map(String::as_str)
    }

    pub fn custom_element_registry(&self, node: NodeId) -> CustomElementRegistry {
        self.custom_element_registries.get(&node).copied().unwrap_or_else(|| {
            if self.shadow_info.get(&node).is_some_and(|info| info.keep_registry_null) {
                CustomElementRegistry::Null { keep: true }
            } else {
                CustomElementRegistry::Global
            }
        })
    }

    pub fn set_custom_element_registry(&mut self, node: NodeId, registry: CustomElementRegistry) {
        if registry == CustomElementRegistry::Global {
            self.custom_element_registries.remove(&node);
        } else {
            self.custom_element_registries.insert(node, registry);
        }
    }

    pub fn has_custom_element_registry_associations(&self) -> bool {
        !self.custom_element_registries.is_empty()
    }

    /// Propagate the context registry to newly parsed elements only.
    pub fn inherit_parsed_custom_element_registry(&mut self, root: NodeId, registry: CustomElementRegistry) {
        let nodes: Vec<_> = self.descendants(root).filter(|&node| self.element(node).is_some()).collect();
        for node in nodes {
            if self.custom_element_registry(node) != CustomElementRegistry::Global {
                continue;
            }
            let registry = if node == root {
                registry
            } else {
                self.parent(node).map_or(registry, |parent| self.custom_element_registry(parent))
            };
            if registry != CustomElementRegistry::Global {
                self.set_custom_element_registry(node, registry.for_parsed_child());
            }
        }
    }

    /// Retarget global and inherited-null associations after adopting a
    /// subtree. The input is in shadow-including tree order.
    pub fn retarget_custom_element_registries(&mut self, nodes: &[NodeId], source_has_global: bool, destination: CustomElementRegistry) {
        let destination = destination.effective_global();
        for &node in nodes {
            let shadow = self.is_shadow_root(node);
            if !shadow && !self.tag(node).is_some_and(|tag| !tag.starts_with('#')) {
                continue;
            }
            let current = self.custom_element_registry(node);
            let next = match current {
                CustomElementRegistry::Scoped(_) | CustomElementRegistry::Null { keep: true } => continue,
                CustomElementRegistry::Global if source_has_global => destination,
                _ if shadow => destination,
                _ => match self.parent(node) {
                    Some(parent) if self.tag(parent) != Some("#fragment") => self.custom_element_registry(parent).effective_global(),
                    _ => destination,
                },
            };
            if next != current {
                self.set_custom_element_registry(node, next);
            }
        }
    }

    /// Resolve registry associations on a copy produced by `importNode`.
    pub fn resolve_imported_custom_element_registries(
        &mut self, root: NodeId, source_has_global: bool, destination: CustomElementRegistry,
        fallback: CustomElementRegistry,
    ) -> HashSet<u64> {
        let no_registry = CustomElementRegistry::Null { keep: false };
        let global = destination.effective_global();
        let mut scoped = HashSet::default();
        if source_has_global && global == CustomElementRegistry::Global && !self.has_custom_element_registry_associations() {
            return scoped;
        }
        let mut pending = vec![(root, fallback)];
        while let Some((node, mut child_fallback)) = pending.pop() {
            let shadow = self.is_shadow_root(node);
            if shadow || self.tag(node).is_some_and(|tag| !tag.starts_with('#')) {
                let old = self.custom_element_registry(node);
                let next = match old {
                    CustomElementRegistry::Global if source_has_global => global,
                    CustomElementRegistry::Global | CustomElementRegistry::Null { keep: false } if !shadow => child_fallback,
                    CustomElementRegistry::Global => no_registry,
                    _ => old,
                };
                if next != old {
                    self.set_custom_element_registry(node, next);
                }
                if let CustomElementRegistry::Scoped(id) = next {
                    scoped.insert(id);
                }
                if matches!(old, CustomElementRegistry::Null { keep: true }) {
                    child_fallback = no_registry;
                }
            }
            pending.extend(self.children(node).map(|child| (child, child_fallback)));
            if let Some(shadow) = self.shadow_root(node) {
                pending.push((shadow, no_registry));
            }
        }
        scoped
    }

    /// The DOCTYPE child of the document, if any.
    pub fn doctype(&self) -> Option<NodeId> {
        self.children(Self::ROOT).find(|&c| matches!(self.nodes[c].data, NodeData::Doctype(_)))
    }

    pub fn create_text(&mut self, text: &str) -> NodeId {
        self.create(NodeData::Text(text.into()))
    }

    /// A CDATA section node (a text node flagged as CDATA).
    pub fn create_cdata(&mut self, text: &str) -> NodeId {
        let n = self.create(NodeData::Text(text.into()));
        self.cdata.insert(n);
        n
    }

    /// A processing instruction node (a comment node with a target).
    pub fn create_pi(&mut self, target: &str, data: &str) -> NodeId {
        let n = self.create(NodeData::Comment(data.into()));
        self.pi_targets.insert(n, target.to_string());
        n
    }

    pub fn is_cdata(&self, id: NodeId) -> bool {
        !self.cdata.is_empty() && self.cdata.contains(&id)
    }

    /// The target of processing instruction `id` (None for other nodes).
    pub fn pi_target(&self, id: NodeId) -> Option<&str> {
        if self.pi_targets.is_empty() {
            return None;
        }
        self.pi_targets.get(&id).map(|s| s.as_str())
    }

    /// Copy the CDATA / processing instruction kind of `from` (in `src`)
    /// to `to`.
    fn copy_node_kind(&mut self, src: Option<&Document>, from: NodeId, to: NodeId) {
        let src = src.unwrap_or(self);
        let cdata = src.is_cdata(from);
        let target = src.pi_target(from).map(|s| s.to_string());
        let started = !src.script_started.is_empty() && src.script_started.contains(&from);
        let registry = src.custom_element_registries.get(&from).copied();
        let style_flags = src.typed_style_flags(from);
        if style_flags != 0 {
            self.set_style_flags(to, style_flags);
        }
        if let Some(registry) = registry {
            self.set_custom_element_registry(to, registry);
        }
        if cdata {
            self.cdata.insert(to);
        }
        if started {
            self.script_started.insert(to);
        }
        if let Some(t) = target {
            self.pi_targets.insert(to, t);
        }
    }

    pub fn append_child(&mut self, parent: NodeId, child: NodeId) {
        self.append_child_inner(parent, child);
        self.select_options_inserted(parent, child);
        self.details_inserted(child);
    }

    fn append_child_inner(&mut self, parent: NodeId, child: NodeId) {
        debug_assert!(self.nodes[child].parent.is_none());
        let last = self.nodes[parent].last_child;
        self.nodes[child].parent = Some(parent);
        self.nodes[child].prev_sibling = last;
        self.nodes[child].next_sibling = None;
        match last {
            Some(l) => self.nodes[l].next_sibling = Some(child),
            None => self.nodes[parent].first_child = Some(child),
        }
        self.nodes[parent].last_child = Some(child);
        if self.history.pending.is_some() { self.history_child(parent, child, last, None, true); }
        self.note_child_change(parent, ChildChange::Added { child, prev: last });
        self.record(Mutation::Children { parent, child });
        if matches!(self.autofocus, DocumentAutofocus::Candidates(_)) {
            self.queue_autofocus_insertions(child);
        }
    }

    pub fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id]
    }

    pub fn popover_mode(value: &str) -> &'static str {
        if value.is_empty() || value.eq_ignore_ascii_case("auto") { "auto" }
        else if value.eq_ignore_ascii_case("hint") { "hint" }
        else { "manual" }
    }

    pub fn popover_target(&self, invoker: NodeId) -> Option<NodeId> {
        if let Some(&node) = self.explicit_popover_targets.get(&invoker) {
            return self.is_shadow_including_inclusive_ancestor(self.tree_root(node), invoker).then_some(node);
        }
        let id = self.attr(invoker, "popovertarget").filter(|id| !id.is_empty())?;
        let root = self.tree_root(invoker);
        if root == Self::ROOT { return self.element_by_id(id); }
        self.descendants(root).find(|&node| self.attr(node, "id") == Some(id))
    }

    /// A click inside a popover nested in its invoker bubbles normally,
    /// but must not run that invoker's popover target action.
    pub fn popover_click_activates(&self, invoker: NodeId, clicked: NodeId) -> bool {
        if self.attr(invoker, "popovertarget").is_none() { return false; }
        if invoker == clicked { return true; }
        !self.popover_target(invoker).is_some_and(|popover| {
            popover != invoker && self.is_shadow_including_inclusive_ancestor(invoker, popover)
                && self.is_shadow_including_inclusive_ancestor(popover, clicked)
        })
    }

    pub fn popover_open(&self, node: NodeId) -> bool {
        self.open_popovers.contains_key(&node)
    }

    /// The element that invoked an open popover is its implicit anchor.
    pub fn popover_invoker(&self, node: NodeId) -> Option<NodeId> {
        self.open_popovers.get(&node)?.source
    }

    pub fn popover_open_mode(&self, node: NodeId) -> Option<&'static str> {
        self.open_popovers.get(&node).map(|state| state.mode)
    }

    pub fn popover_hint_parent(&self) -> Option<NodeId> {
        self.popover_hint_parent
    }

    pub fn popover_stack<'a>(&'a self, mode: &'a str) -> impl DoubleEndedIterator<Item = NodeId> + 'a {
        self.top_layer.iter().copied().filter(move |&node| self.popover_open_mode(node) == Some(mode))
    }

    pub fn light_dismiss_popovers(&self) -> impl DoubleEndedIterator<Item = NodeId> + '_ {
        self.popover_stack("auto").chain(self.popover_stack("hint"))
    }

    pub fn topmost_popover_ancestor(&self, node: NodeId, source: Option<NodeId>) -> Option<NodeId> {
        let is_within = |candidate, start| {
            std::iter::successors(start, |&node| self.flat_parent(node)).any(|node| node == candidate)
        };
        self.light_dismiss_popovers().rev().find(|&candidate| {
            is_within(candidate, self.flat_parent(node)) || is_within(candidate, source)
        })
    }

    pub fn popovers_to_dismiss(&self, endpoint: Option<NodeId>) -> impl Iterator<Item = NodeId> + '_ {
        let auto_endpoint = if endpoint.and_then(|node| self.popover_open_mode(node)) == Some("hint") {
            self.popover_hint_parent()
        } else {
            endpoint
        };
        self.popover_stack("hint").rev().take_while(move |&node| Some(node) != endpoint)
            .chain(self.popover_stack("auto").rev().take_while(move |&node| Some(node) != auto_endpoint))
    }

    pub fn related_open_popover(&self, target: NodeId) -> Option<NodeId> {
        if self.open_popovers.is_empty() { return None; }
        let open = |node| matches!(self.popover_open_mode(node), Some("auto" | "hint"));
        let ancestors = || std::iter::successors(Some(target), |&node| self.flat_parent(node));
        let clicked = ancestors().find(|&node| open(node));
        let invoked = ancestors().filter_map(|node| {
            let button = self.is_element(node, "button") || self.is_element(node, "input")
                && self.attr(node, "type").is_some_and(|value| ["button", "reset", "submit", "image"].iter()
                    .any(|keyword| value.eq_ignore_ascii_case(keyword)));
            if !button || self.form_control_disabled(node) || self.is_submit_button(node) && self.form_owner(node).is_some() {
                return None;
            }
            if self.is_element(node, "button") {
                if let Some(target) = self.button_command_target(node) {
                    return (self.button_can_invoke_command(node)
                        && matches!(self.button_command(node), "show-popover" | "hide-popover" | "toggle-popover")).then_some(target);
                }
            }
            self.popover_target(node)
        }).find(|&node| open(node));
        self.light_dismiss_popovers().rev().find(|&node| Some(node) == clicked || Some(node) == invoked)
    }

    pub fn is_modal(&self, node: NodeId) -> bool {
        self.top_layer.contains(&node) && !self.popover_open(node) && !self.is_fullscreen(node)
    }

    /// Is the element's fullscreen flag set?
    pub fn is_fullscreen(&self, node: NodeId) -> bool {
        !self.fullscreen.is_empty() && self.fullscreen.contains(&node)
    }

    /// The topmost element whose fullscreen flag is set (the document's
    /// fullscreen element before retargeting).
    pub fn fullscreen_element(&self) -> Option<NodeId> {
        self.top_layer.iter().rev().copied().find(|&node| self.is_fullscreen(node))
    }

    /// Set or unset an element's fullscreen flag. Setting it moves the
    /// element to the top of the top layer (fullscreen an element);
    /// unsetting it removes it from the top layer unless it is still a
    /// modal dialog or an open popover.
    pub fn set_fullscreen(&mut self, node: NodeId, on: bool) {
        if on {
            let modal = self.top_layer.contains(&node) && !self.popover_open(node) && !self.is_fullscreen(node);
            self.fullscreen.retain(|&id| id != node);
            self.fullscreen.push(node);
            if modal { self.fullscreen_modal.insert(node); }
            self.top_layer.retain(|&id| id != node);
            self.top_layer.push(node);
        } else {
            if !self.is_fullscreen(node) { return; }
            self.fullscreen.retain(|&id| id != node);
            if !self.fullscreen_modal.remove(&node) && !self.popover_open(node) {
                self.top_layer.retain(|&id| id != node);
            }
        }
        // `:fullscreen` and the top layer changed for this element.
        self.record(Mutation::Node { node });
    }

    /// The types of the active view transition (`None`: none is active).
    pub fn view_transition_types(&self) -> Option<&[String]> {
        self.view_transition_types.as_deref()
    }

    /// Set the active view transition's types. The root element restyles
    /// (`:active-view-transition` and `:active-view-transition-type()`).
    pub fn set_view_transition_types(&mut self, types: Option<Vec<String>>) {
        if self.view_transition_types == types { return; }
        self.view_transition_types = types;
        if let Some(html) = self.html_element() {
            self.record(Mutation::Attr { node: html, name: VIEW_TRANSITION_ATTR.to_string(), old: None });
        }
    }

    pub fn dialog_closed_by(&self, node: NodeId) -> &'static str {
        let state = self.attr(node, "closedby");
        ["any", "closerequest", "none"].into_iter()
            .find(|keyword| state.is_some_and(|state| state.eq_ignore_ascii_case(keyword)))
            .unwrap_or_else(|| if self.is_modal(node) { "closerequest" } else { "none" })
    }

    pub fn next_close_sequence(&mut self) -> u64 {
        self.next_close_sequence += 1;
        self.next_close_sequence
    }

    fn record_close_order(&mut self, node: NodeId) {
        let sequence = self.next_close_sequence();
        self.close_order.insert(node, sequence);
    }

    fn note_created_disclosure(&mut self, node: NodeId) {
        match self.tag(node) {
            Some("dialog") if self.attr(node, "open").is_some() => self.record_close_order(node),
            Some("details") => self.note_named_details(node),
            _ => {}
        }
    }

    pub fn last_open_dialog(&self) -> Option<(NodeId, u64)> {
        self.close_order.iter().filter(|(&node, _)| {
            self.is_element(node, "dialog") && self.attr(node, "open").is_some()
                && self.is_connected(node) && !self.is_inert(node) && !self.hidden_by_browser(node)
        })
            .map(|(&node, &sequence)| (node, sequence))
            .max_by_key(|&(_, sequence)| sequence)
    }

    pub fn last_close_request_target(&self) -> Option<(NodeId, u64)> {
        let popover = self.light_dismiss_popovers().rev().find(|&node| !self.is_inert(node) && !self.hidden_by_browser(node))
            .map(|node| (node, self.close_order.get(&node).copied().unwrap_or_default()));
        self.last_open_dialog().into_iter().chain(popover).max_by_key(|&(_, sequence)| sequence)
    }

    /// Inertness follows the flat tree. The top modal makes the rest of the
    /// document inert and escapes inertness inherited above the dialog.
    pub fn is_inert(&self, node: NodeId) -> bool {
        let modal = self.top_layer.iter().rev().copied().find(|&node| {
            !self.popover_open(node) && !self.is_fullscreen(node) && self.is_connected(node) && !self.hidden_by_browser(node)
        });
        let mut current = Some(node);
        while let Some(node) = current {
            if self.element(node).is_some_and(|e| e.ns == Namespace::Html && e.attr("inert").is_some())
                && self.browser_mark(node) != Some(BrowserMark::Reach) {
                return true;
            }
            if Some(node) == modal {
                return false;
            }
            current = self.flat_parent(node);
        }
        modal.is_some()
    }

    pub fn set_popover_open(&mut self, node: NodeId, open: bool) {
        self.set_popover_open_from(node, open, None);
    }

    pub fn set_popover_open_from(&mut self, node: NodeId, open: bool, source: Option<NodeId>) {
        let ancestor = if open { self.topmost_popover_ancestor(node, source) } else { None };
        self.set_popover_open_with_ancestor(node, open, source, ancestor);
    }

    pub fn set_popover_open_with_ancestor(&mut self, node: NodeId, open: bool, source: Option<NodeId>, ancestor: Option<NodeId>) {
        if open {
            if self.popover_open(node) { return; }
            let mut mode = self.attr(node, "popover").map(Self::popover_mode).unwrap_or("manual");
            let ancestor_mode = ancestor.and_then(|node| self.popover_open_mode(node));
            if mode == "auto" && ancestor_mode == Some("hint") { mode = "hint"; }
            if mode == "hint" && ancestor_mode == Some("auto") { self.popover_hint_parent = ancestor; }
            self.open_popovers.insert(node, OpenPopover { source, mode });
            self.top_layer.push(node);
            self.record_close_order(node);
        } else {
            let Some(state) = self.open_popovers.remove(&node) else { return };
            self.top_layer.retain(|&id| id != node);
            self.close_order.remove(&node);
            if self.popover_hint_parent == Some(node) || state.mode == "hint" && self.popover_stack("hint").next().is_none() {
                self.popover_hint_parent = None;
            }
        }
        self.record(Mutation::Node { node });
    }

    fn hide_popover_without_events(&mut self, node: NodeId) {
        let Some(mode) = self.popover_open_mode(node) else { return };
        if mode == "manual" {
            self.set_popover_open(node, false);
            return;
        }
        // Stack children can live outside the removed DOM subtree when
        // their trigger was inside a showing popover.
        let stack: Vec<_> = self.popover_stack(mode).rev().take_while(|&open| open != node)
            .chain(std::iter::once(node)).collect();
        if mode == "auto" && self.popover_hint_parent().is_some_and(|parent| stack.contains(&parent)) {
            let hints: Vec<_> = self.popover_stack("hint").rev().collect();
            for hint in hints { self.set_popover_open(hint, false); }
        }
        for popover in stack { self.set_popover_open(popover, false); }
    }

    /// Raw mutable access; recorded as an unknown change of the node.
    pub fn node_mut(&mut self, id: NodeId) -> &mut Node {
        self.record(Mutation::Node { node: id });
        if self.lookup.active() {
            self.lookup.mark_dirty(id);
        }
        &mut self.nodes[id]
    }

    // ------------------------------------------------------------ mutation

    /// Record an element for which the embedder allocated a browsing context.
    pub fn track_frame_owner(&mut self, node: NodeId) {
        let owners = self.frame_owners.get_or_insert_with(Default::default);
        if !owners.attached.contains(&node) {
            owners.attached.push(node);
        }
    }

    pub fn untrack_frame_owner(&mut self, node: NodeId) {
        if let Some(owners) = self.frame_owners.as_mut() {
            owners.attached.retain(|&owner| owner != node);
        }
    }

    /// Contexts whose owner passed through removal steps, even if the
    /// element is connected again by the time the embedder reconciles it.
    pub fn take_detached_frame_owners(&mut self) -> Vec<NodeId> {
        self.frame_owners.as_mut().map_or_else(Vec::new, |owners| std::mem::take(&mut owners.detached))
    }

    /// Requested target for the document's mouse pointer. Detaching the
    /// target or an ancestor clears the request even if it is reinserted.
    pub fn pending_pointer_capture(&self) -> Option<NodeId> {
        self.pending_pointer_capture
    }

    pub fn set_pending_pointer_capture(&mut self, target: Option<NodeId>) {
        self.pending_pointer_capture = target.filter(|&target| self.is_connected(target));
    }

    /// The element the mouse pointer is over, for noticing its removal.
    pub fn set_pointer_over(&mut self, target: Option<NodeId>) {
        self.pointer_over = target;
        self.pointer_over_removed = false;
    }

    /// Was the element under the pointer (or an ancestor) removed since
    /// `set_pointer_over`, even if it was inserted again?
    pub fn pointer_over_removed(&self) -> bool {
        self.pointer_over_removed
    }

    /// Detach `child` from its parent (it stays allocated; `parent` becomes
    /// None). No-op for the document node.
    pub fn detach(&mut self, child: NodeId) {
        let _ = self.detach_inner(child, false, false);
    }

    /// Detach the child and return a select whose display copy needs updating.
    pub fn detach_with_selectedcontent_update(&mut self, child: NodeId) -> Option<NodeId> {
        self.detach_inner(child, false, true)
    }

    fn detach_inner(&mut self, child: NodeId, moving: bool, report_selectedcontent: bool) -> Option<NodeId> {
        let parent = self.nodes[child].parent?;
        if !moving {
            if let Some(mut owners) = self.frame_owners.take() {
                owners.attached.retain(|&owner| {
                    let detached = self.is_shadow_including_inclusive_ancestor(child, owner);
                    if detached {
                        owners.detached.push(owner);
                    }
                    !detached
                });
                self.frame_owners = Some(owners);
            }
        }
        if !moving && !self.pointer_over_removed && self.pointer_over.is_some_and(|over| {
            self.is_shadow_including_inclusive_ancestor(child, over)
        }) {
            self.pointer_over_removed = true;
        }
        if !moving && self.pending_pointer_capture.is_some_and(|target| {
            self.is_shadow_including_inclusive_ancestor(child, target)
        }) {
            self.pending_pointer_capture = None;
        }
        let select = self.select_for_option_change(parent, child);
        let display = select.filter(|&select| report_selectedcontent && self.attr(select, "multiple").is_none()
            && self.selectedcontent_elements(select).next().is_some());
        let previous_selection = display.and_then(|select| self.first_selected_option(select));
        if !moving && !self.top_layer.is_empty() {
            let removed: Vec<_> = self.top_layer.iter().rev().copied().filter(|&node| {
                self.is_shadow_including_inclusive_ancestor(child, node)
            }).collect();
            for node in removed {
                if self.is_fullscreen(node) {
                    // Removing steps: unfullscreen the element (its
                    // document's fullscreen state is reconciled by script).
                    self.fullscreen.retain(|&id| id != node);
                    self.fullscreen_modal.remove(&node);
                    self.top_layer.retain(|&top| top != node);
                    continue;
                }
                if self.popover_open(node) {
                    self.hide_popover_without_events(node);
                } else if self.is_element(node, "dialog") {
                    self.top_layer.retain(|&top| top != node);
                }
            }
        }
        if self.has_live_positions() {
            self.live_before_remove(parent, child);
        }
        let prev = self.nodes[child].prev_sibling;
        let next = self.nodes[child].next_sibling;
        match prev {
            Some(p) => self.nodes[p].next_sibling = next,
            None => self.nodes[parent].first_child = next,
        }
        match next {
            Some(n) => self.nodes[n].prev_sibling = prev,
            None => self.nodes[parent].last_child = prev,
        }
        let c = &mut self.nodes[child];
        c.parent = None;
        c.prev_sibling = None;
        c.next_sibling = None;
        if self.history.pending.is_some() { self.history_child(parent, child, prev, next, false); }
        self.note_child_change(parent, ChildChange::Removed { prev });
        self.record(Mutation::Children { parent, child });
        if let Some(select) = select {
            self.normalize_select(select);
        }
        display.filter(|&select| self.first_selected_option(select) != previous_selection
            && self.selectedcontent_elements(select).next().is_some())
    }

    /// State-preserving move within one shadow-including tree.
    pub fn move_before(&mut self, parent: NodeId, child: NodeId, reference: Option<NodeId>) {
        if child == parent || self.is_ancestor(child, parent) || reference == Some(child) {
            return;
        }
        let _ = self.detach_inner(child, true, false);
        self.insert_before(parent, child, reference);
    }

    /// Insert `child` into `parent` before `reference` (append when None).
    /// The child is detached from any previous position first.
    pub fn insert_before(&mut self, parent: NodeId, child: NodeId, reference: Option<NodeId>) {
        if child == parent || self.is_ancestor(child, parent) {
            return;
        }
        self.detach(child);
        match reference {
            None => self.append_child(parent, child),
            Some(r) => {
                if self.nodes[r].parent != Some(parent) {
                    self.append_child(parent, child);
                    return;
                }
                if self.has_live_positions() {
                    let index = self.index_of(r);
                    self.live_after_insert(parent, index);
                }
                let prev = self.nodes[r].prev_sibling;
                self.nodes[child].parent = Some(parent);
                self.nodes[child].prev_sibling = prev;
                self.nodes[child].next_sibling = Some(r);
                self.nodes[r].prev_sibling = Some(child);
                match prev {
                    Some(p) => self.nodes[p].next_sibling = Some(child),
                    None => self.nodes[parent].first_child = Some(child),
                }
                if self.history.pending.is_some() { self.history_child(parent, child, prev, Some(r), true); }
                self.note_child_change(parent, ChildChange::Added { child, prev });
                self.record(Mutation::Children { parent, child });
                self.select_options_inserted(parent, child);
                self.details_inserted(child);
                if matches!(self.autofocus, DocumentAutofocus::Candidates(_)) {
                    self.queue_autofocus_insertions(child);
                }
            }
        }
    }

    /// Replace `old` with `new` in `old`'s parent.
    pub fn replace_child(&mut self, old: NodeId, new: NodeId) {
        let Some(parent) = self.nodes[old].parent else { return };
        let next = self.nodes[old].next_sibling;
        self.detach(old);
        self.insert_before(parent, new, next);
    }

    /// Is `a` an ancestor of `b` (strict)?
    pub fn is_ancestor(&self, a: NodeId, b: NodeId) -> bool {
        let mut cur = self.nodes[b].parent;
        while let Some(p) = cur {
            if p == a {
                return true;
            }
            cur = self.nodes[p].parent;
        }
        false
    }

    /// The current value of a form control: its dirty value when the user
    /// or a script changed it, else the `value` attribute (default value).
    pub fn control_value(&self, id: NodeId) -> Option<&str> {
        self.control_values.get(&id).map(|s| s.as_str()).or_else(|| self.attr(id, "value"))
    }

    pub fn control_epoch(&self) -> u64 {
        self.control_epoch
    }

    pub fn was_password(&self, id: NodeId) -> bool {
        self.was_password.contains(&id)
    }

    /// Whether the control's value was changed by the user or a script
    /// (its dirty value flag).
    pub fn control_value_is_dirty(&self, id: NodeId) -> bool {
        self.control_values.contains_key(&id)
    }

    pub fn supports_control_selection(&self, id: NodeId) -> bool {
        match self.tag(id) {
            Some("textarea") => true,
            Some("input") => {
                let ty = self.attr(id, "type").unwrap_or_default().to_ascii_lowercase();
                // Unknown input types use the text state.
                !matches!(ty.as_str(), "hidden" | "email" | "date" | "month" | "week" | "time"
                    | "datetime-local" | "number" | "range" | "color" | "checkbox" | "radio"
                    | "file" | "submit" | "image" | "reset" | "button")
            }
            _ => false,
        }
    }

    fn default_control_text(&self, id: NodeId) -> String {
        if self.is_element(id, "textarea") {
            self.text_content(id)
        } else {
            self.attr(id, "value").unwrap_or_default().to_owned()
        }
    }

    fn control_text_length(&self, id: NodeId) -> usize {
        if self.is_element(id, "textarea") && self.control_value(id).is_none() {
            self.text_content(id).encode_utf16().count()
        } else {
            self.control_value(id).unwrap_or("").encode_utf16().count()
        }
    }

    /// The initial text-entry cursor is zero, including when not rendered.
    pub fn control_selection(&self, id: NodeId) -> ControlSelection {
        let mut selection = self.control_selections.get(&id).copied().unwrap_or_default();
        let length = self.control_text_length(id);
        selection.end = selection.end.min(length);
        selection.start = selection.start.min(selection.end);
        selection
    }

    /// Set a control selection without changing its value or DOM ranges.
    pub fn set_control_selection(&mut self, id: NodeId, start: usize, end: usize, direction: ControlDirection) {
        let end = end.min(self.control_text_length(id));
        let selection = ControlSelection { start: start.min(end), end, direction };
        let previous = self.control_selections.insert(id, selection);
        if previous.unwrap_or_default() != selection && self.history.pending.is_none() {
            self.break_edit_group();
        }
    }

    /// Set (`Some`) or clear (`None`, back to the default value) the dirty
    /// value of a form control. Recorded as a change of `value`.
    pub fn set_control_value(&mut self, id: NodeId, value: Option<&str>) {
        self.write_control_value(id, value, true);
    }

    fn write_control_value(&mut self, id: NodeId, value: Option<&str>, update_history: bool) {
        let previous_dirty = self.control_values.get(&id).map(String::as_str);
        if previous_dirty == value {
            return;
        }
        let old = self.control_value(id).map(str::to_owned);
        if update_history && self.history.pending.is_some() {
            let default = self.default_control_text(id);
            let before = previous_dirty.unwrap_or(&default);
            self.history.pending.as_mut().unwrap().text(id, before, value.unwrap_or(&default), Some((previous_dirty.is_some(), value.is_some())));
        } else if update_history && self.history.has_stacks() {
            if previous_dirty.is_none() && value.is_some_and(|text| text == self.default_control_text(id)) {
                self.history.mark_control_dirty(id);
            } else {
                self.history.forget_control(id);
            }
        }
        match value {
            Some(v) => { self.control_values.insert(id, v.to_owned()); }
            None => { self.control_values.remove(&id); }
        }
        self.control_epoch += 1;
        self.record(Mutation::Attr { node: id, name: "value".into(), old });
    }

    /// Checkedness of a checkbox / radio button: its dirty checkedness when
    /// the user or a script changed it, else whether `checked` is present.
    pub fn is_checked(&self, id: NodeId) -> bool {
        match self.checkedness.get(&id) {
            Some(&c) => c,
            None => self.attr(id, "checked").is_some(),
        }
    }

    /// Set (`Some`) the checkedness of a control, or clear it (`None`, back
    /// to the default from the `checked` attribute). Recorded as a change
    /// of `checked`.
    pub fn set_checked(&mut self, id: NodeId, checked: Option<bool>) {
        let old = self.is_checked(id);
        let prev = match checked {
            Some(c) => self.checkedness.insert(id, c),
            None => self.checkedness.remove(&id),
        };
        if prev != checked || self.is_checked(id) != old {
            self.control_epoch += 1;
            self.record(Mutation::Attr { node: id, name: "checked".into(), old: old.then(String::new) });
        }
    }

    /// Copy one node for internal use, without its descendants or shadow root.
    pub fn copy_single_node(&mut self, root: NodeId) -> NodeId {
        let data = self.nodes[root].data.clone();
        let copy = self.create(data);
        self.copy_attr_namespaces_from(None, root, copy);
        self.copy_node_kind(None, root, copy);
        if let Some(is) = self.custom_element_is.get(&root).cloned() {
            self.custom_element_is.insert(copy, is);
        }
        if let Some(state) = self.option_states.get(&root).copied() {
            self.option_states.insert(copy, state);
        }
        if let Some(v) = self.control_values.get(&root).cloned() {
            self.control_values.insert(copy, v);
        }
        if let Some(&c) = self.checkedness.get(&root) {
            self.checkedness.insert(copy, c);
        }
        copy
    }

    /// Clone a node and, when requested, its descendants. A clonable shadow
    /// root includes its own descendants even when the host clone is shallow.
    pub fn clone_subtree(&mut self, root: NodeId, deep: bool) -> NodeId {
        self.clone_subtree_with_mode(root, deep, NodeCopy::Local)
    }

    /// Clone the node and its ordinary and clonable shadow trees. The DOM
    /// caller clones template contents through their owner documents.
    pub fn clone_dom_tree(&mut self, root: NodeId, deep: bool) -> NodeId {
        self.clone_subtree_with_mode(root, deep, NodeCopy::DomClone)
    }

    fn clone_subtree_with_mode(&mut self, root: NodeId, deep: bool, mode: NodeCopy) -> NodeId {
        let copy = self.copy_single_node(root);
        if deep {
            let children: Vec<NodeId> = self.children(root).collect();
            for c in children {
                let cc = self.clone_subtree_with_mode(c, true, mode);
                self.append_child(copy, cc);
            }
            if mode == NodeCopy::Local {
                self.clone_local_template_contents(root, copy);
            }
        }
        if let Some((root, info)) = self.clonable_shadow_root(root) {
            let target = self.attach_shadow(copy);
            self.shadow_info.insert(target, info);
            self.set_custom_element_registry(target, self.custom_element_registry(root));
            if let Some(id) = self.shadow_reference_targets.get(&root).cloned() {
                self.shadow_reference_targets.insert(target, id);
            }
            let children: Vec<NodeId> = self.children(root).collect();
            for child in children {
                let cloned = self.clone_subtree_with_mode(child, true, mode);
                self.append_child(target, cloned);
            }
        }
        copy
    }

    fn clone_local_template_contents(&mut self, template: NodeId, copy: NodeId) {
        let source = match self.template_content_endpoint(template).cloned() {
            Some(TemplateEndpoint::Local(fragment)) => fragment,
            Some(TemplateEndpoint::Remote(fragment)) => {
                let location = fragment.location();
                if self.is_template_document && location.document.is_for_live_points(self) {
                    location.node
                } else {
                    // This native caller can access its own associated
                    // arena. Arbitrary external owners need the script
                    // attachment resolver.
                    let Some(owner) = self.associated_template_document() else { return };
                    let cloned = owner.write(|inert| {
                        if !location.document.is_for_live_points(inert) {
                            return None;
                        }
                        let host = self.stable_node(copy);
                        let destination = inert.create_element("#fragment", Vec::new());
                        inert.attach_template_host(destination, TemplateEndpoint::Remote(host));
                        inert.clone_template_children(location.node, destination);
                        Some(inert.stable_node(destination))
                    });
                    if let Some(fragment) = cloned {
                        self.attach_template_content(copy, TemplateEndpoint::Remote(fragment));
                    }
                    return;
                }
            }
            None => return,
        };
        let destination = self.template_content(copy);
        self.clone_template_children(source, destination);
    }

    fn clone_template_children(&mut self, source: NodeId, destination: NodeId) {
        let children: Vec<NodeId> = self.children(source).collect();
        for child in children {
            let copied = self.clone_subtree_with_mode(child, true, NodeCopy::Local);
            self.append_child(destination, copied);
        }
    }

    /// Deep-copy a subtree from another document into this one; the copy
    /// is detached.
    pub fn import_subtree(&mut self, other: &Document, root: NodeId) -> NodeId {
        self.import_node(other, root, true)
    }

    /// Clone a node from another document, with optional light descendants.
    pub fn import_node(&mut self, other: &Document, root: NodeId, deep: bool) -> NodeId {
        self.copy_from_document(other, root, deep, NodeCopy::Local)
    }

    /// Cross-arena equivalent of `clone_dom_tree`.
    pub fn import_dom_tree(&mut self, other: &Document, root: NodeId, deep: bool) -> NodeId {
        self.copy_from_document(other, root, deep, NodeCopy::DomClone)
    }

    /// Copy the contents of an adopted subtree across arenas. Adoption
    /// preserves shadow roots and custom element state independently of
    /// whether the host is clonable.
    pub fn import_adopted_subtree(&mut self, other: &Document, root: NodeId) -> NodeId {
        self.copy_from_document(other, root, true, NodeCopy::Adoption)
    }

    fn copy_from_document(&mut self, other: &Document, root: NodeId, deep: bool, mode: NodeCopy) -> NodeId {
        let copy = self.create(other.nodes[root].data.clone());
        self.copy_attr_namespaces_from(Some(other), root, copy);
        self.copy_node_kind(Some(other), root, copy);
        if mode == NodeCopy::Adoption && other.defined_custom.contains(&root) {
            self.defined_custom.insert(copy);
        }
        if let Some(is) = other.custom_element_is.get(&root) {
            self.custom_element_is.insert(copy, is.clone());
        }
        if let Some(state) = other.option_states.get(&root).copied() {
            self.option_states.insert(copy, state);
        }
        if let Some(v) = other.control_values.get(&root) {
            self.control_values.insert(copy, v.clone());
        }
        if let Some(&c) = other.checkedness.get(&root) {
            self.checkedness.insert(copy, c);
        }
        if deep {
            for c in other.children(root) {
                let cc = self.copy_from_document(other, c, true, mode);
                self.append_child(copy, cc);
            }
            if mode == NodeCopy::Local {
                if let Some(content) = other.template_content_fragment(root) {
                    let target = self.template_content(copy);
                    for c in other.children(content) {
                        let cc = self.import_subtree(other, c);
                        self.append_child(target, cc);
                    }
                }
            }
        }
        let shadow = if mode == NodeCopy::Adoption {
            other.shadow_root(root).map(|shadow| (shadow, other.shadow_info.get(&shadow).copied()))
        } else {
            other.clonable_shadow_root(root).map(|(shadow, info)| (shadow, Some(info)))
        };
        if let Some((root, info)) = shadow {
            let target = self.attach_shadow(copy);
            if let Some(info) = info {
                self.shadow_info.insert(target, info);
            }
            self.set_custom_element_registry(target, other.custom_element_registry(root));
            if let Some(id) = other.shadow_reference_targets.get(&root).cloned() {
                self.shadow_reference_targets.insert(target, id);
            }
            for child in other.children(root) {
                let cloned = self.copy_from_document(other, child, true, mode);
                self.append_child(target, cloned);
            }
        }
        copy
    }

    fn clonable_shadow_root(&self, host: NodeId) -> Option<(NodeId, ShadowInfo)> {
        let root = self.shadow_root(host)?;
        let mut info = *self.shadow_info.get(&root)?;
        info.available_to_internals = false;
        info.clonable.then_some((root, info))
    }

    /// [`Document::import_subtree`] from a document that is dropped
    /// afterwards: node data is moved out of `other` instead of copied.
    pub fn import_subtree_taking(&mut self, other: &mut Document, root: NodeId) -> NodeId {
        let copy = self.create(NodeData::Comment(String::new().into()));
        self.copy_attr_namespaces_from(Some(other), root, copy);
        self.copy_node_kind(Some(other), root, copy);
        if let Some(is) = other.custom_element_is.remove(&root) {
            self.custom_element_is.insert(copy, is);
        }
        self.nodes[copy].data = std::mem::replace(&mut other.nodes[root].data, NodeData::Comment(String::new().into()));
        self.note_frame_like(copy);
        self.note_created_disclosure(copy);
        self.copy_parsed_details_toggle(other, root, copy);
        if self.lookup.active() {
            self.lookup.mark_dirty(copy);
        }
        if let Some(state) = other.option_states.get(&root).copied() {
            self.option_states.insert(copy, state);
        }
        if let Some(v) = other.control_values.get(&root) {
            self.control_values.insert(copy, v.clone());
        }
        if let Some(&c) = other.checkedness.get(&root) {
            self.checkedness.insert(copy, c);
        }
        let mut cur = other.nodes[root].first_child;
        while let Some(c) = cur {
            cur = other.nodes[c].next_sibling;
            let cc = self.import_subtree_taking(other, c);
            self.append_child(copy, cc);
        }
        match other.template_content_endpoint(root).cloned() {
            Some(TemplateEndpoint::Local(fragment)) => self.import_template_children(copy, other, fragment),
            Some(TemplateEndpoint::Remote(fragment)) => {
                let location = fragment.location();
                if let Some(inert) = other.associated_template_document() {
                    inert.write(|inert| {
                        debug_assert!(location.document.is_for_live_points(inert));
                        self.import_template_children(copy, inert, location.node);
                    });
                }
            }
            None => {}
        }
        copy
    }

    fn import_template_children(&mut self, template: NodeId, source: &mut Document, fragment: NodeId) {
        fn transfer(target: &mut Document, destination: NodeId, source: &mut Document, fragment: NodeId) {
            let mut cursor = source.first_child(fragment);
            while let Some(child) = cursor {
                cursor = source.next_sibling(child);
                let copy = target.import_subtree_taking(source, child);
                target.append_child(destination, copy);
            }
        }

        if let Some(inert) = self.template_owner_document() {
            let host = self.stable_node(template);
            let imported = inert.write(|doc| {
                let destination = doc.create_element("#fragment", Vec::new());
                doc.attach_template_host(destination, TemplateEndpoint::Remote(host));
                transfer(doc, destination, source, fragment);
                doc.stable_node(destination)
            });
            self.attach_template_content(template, TemplateEndpoint::Remote(imported));
        } else {
            let destination = self.template_content(template);
            transfer(self, destination, source, fragment);
        }
    }

    /// Remove all children of `parent` (detached, not freed).
    pub fn clear_children(&mut self, parent: NodeId) {
        let children: Vec<NodeId> = self.children(parent).collect();
        for c in children {
            self.detach(c);
        }
    }

    /// Set (`Some`) or remove (`None`) an attribute on an element.
    /// Namespace URI of attribute `qname` (as stored) of element `id`.
    pub fn attr_namespace(&self, id: NodeId, qname: &str) -> Option<&str> {
        if self.attr_namespaces.is_empty() {
            return None;
        }
        self.attr_namespaces.get(&(id, qname.to_string())).map(|s| s.as_str())
    }

    /// Record the namespace of attribute `qname` of `id` (None: no namespace).
    pub fn set_attr_namespace(&mut self, id: NodeId, qname: &str, ns: Option<&str>) {
        if self.history.pending.is_some() {
            let old = self.attr_namespace(id, qname).map(str::to_owned);
            self.history.pending.as_mut().unwrap().attribute(id, qname, old.as_deref(), ns.filter(|s| !s.is_empty()), true);
        }
        match ns.filter(|n| !n.is_empty()) {
            Some(n) => {
                self.attr_namespaces.insert((id, qname.to_string()), n.to_string());
            }
            None => {
                if !self.attr_namespaces.is_empty() {
                    self.attr_namespaces.remove(&(id, qname.to_string()));
                }
            }
        }
    }

    fn copy_attr_namespaces_from(&mut self, other: Option<&Document>, from: NodeId, to: NodeId) {
        let src = other.unwrap_or(self);
        if src.attr_namespaces.is_empty() {
            return;
        }
        let entries: Vec<(String, String)> = match &src.nodes[from].data {
            NodeData::Element(e) => e.attrs.iter().filter_map(|(k, _)| src.attr_namespaces.get(&(from, k.clone())).map(|ns| (k.clone(), ns.clone()))).collect(),
            _ => Vec::new(),
        };
        for (k, ns) in entries {
            self.attr_namespaces.insert((to, k), ns);
        }
    }

    /// Opaque property bits for values assigned through Typed OM.
    pub fn typed_style_flags(&self, id: NodeId) -> u8 {
        self.typed_style_flags.as_ref().and_then(|map| map.get(&id)).copied().unwrap_or(0)
    }

    fn set_style_flags(&mut self, id: NodeId, bits: u8) {
        if bits != 0 {
            self.typed_style_flags.get_or_insert_with(Default::default).insert(id, bits);
        } else if let Some(map) = self.typed_style_flags.as_mut() {
            map.remove(&id);
            if map.is_empty() {
                self.typed_style_flags = None;
            }
        }
    }

    pub fn set_style_declarations(&mut self, id: NodeId, text: &str, style_flags: u8) {
        self.set_attr_inner(id, "style", Some(text), false, Some(style_flags));
    }

    pub fn set_attr(&mut self, id: NodeId, name: &str, value: Option<&str>) {
        self.set_attr_inner(id, name, value, false, None);
    }

    /// Set an engine state attribute (`data-rh-*`, such as user validity)
    /// that is not part of an edit: the editing history neither records it
    /// nor sees it as an outside change, so typing keeps its undo group.
    pub fn set_state_attr(&mut self, id: NodeId, name: &str, value: Option<&str>) {
        let before = self.epoch;
        let pending = self.history.pending.take();
        self.set_attr_inner(id, name, value, false, None);
        self.history.pending = pending;
        if self.history.pending.is_none() {
            self.history.carry_epoch(before, self.epoch);
        }
    }

    pub fn has_pending_details_toggles(&self) -> bool {
        !self.pending_details_toggles.is_empty()
    }

    pub fn take_details_toggles(&mut self) -> Vec<DetailsToggle> {
        std::mem::take(&mut self.pending_details_toggles)
    }

    /// Script delivers the popover's closing events after committing the
    /// attribute mutation, with the old top-layer state still available.
    pub fn set_popover_attribute(&mut self, id: NodeId, value: Option<&str>) {
        self.set_attr_inner(id, "popover", value, true, None);
    }

    fn set_attr_inner(&mut self, id: NodeId, name: &str, value: Option<&str>, keep_popover_open: bool, style_flags: Option<u8>) {
        // Names are lower-cased for HTML elements in HTML documents only
        // (SVG keeps `viewBox`).
        let is_html = self.is_html;
        let NodeData::Element(el) = &mut self.nodes[id].data else { return };
        let name = if is_html && el.ns == Namespace::Html { name.to_ascii_lowercase() } else { name.to_string() };
        let details_attribute = matches!(name.as_str(), "open" | "name")
            && el.ns == Namespace::Html && el.tag == "details";
        if name == "src" && el.tag == "iframe" && el.ns == Namespace::Html
            && el.attr("srcdoc").is_none() && (value.is_some() || el.attr("src").is_some())
        {
            self.pending_iframe_src.insert(id);
        }
        if name == "style" && !self.csp_blocked_style_attrs.is_empty() { self.csp_blocked_style_attrs.remove(&id); }
        if name == "popovertarget" { self.explicit_popover_targets.remove(&id); }
        if name == "commandfor" { self.explicit_command_targets.remove(&id); }
        let old = match value {
            Some(v) => match el.attrs.iter_mut().find(|(k, _)| *k == name) {
                Some(slot) => {
                    if slot.1 == v {
                        if name == "srcdoc" && el.tag == "iframe" && el.ns == Namespace::Html {
                            self.pending_srcdoc.insert(id);
                        }
                        // Typed OM can change types while keeping
                        // the exact serialized text. A raw write cannot.
                        if let Some(bits) = style_flags {
                            self.set_style_flags(id, bits);
                        }
                        return; // unchanged: nothing to restyle
                    }
                    Some(std::mem::replace(&mut slot.1, v.to_string()))
                }
                None => {
                    el.attrs.push((name.clone(), v.to_string()));
                    None
                }
            },
            None => match el.attrs.iter().position(|(k, _)| *k == name) {
                Some(i) => {
                    let old = el.attrs[i].1.clone();
                    el.attrs.retain(|(k, _)| *k != name);
                    if !self.attr_namespaces.is_empty() {
                        let removed = self.attr_namespaces.remove(&(id, name.clone()));
                        if let Some(entry) = &mut self.history.pending {
                            entry.attribute(id, &name, removed.as_deref(), None, true);
                        }
                    }
                    Some(old)
                }
                None => return,
            },
        };
        if name == "disabled" && value.is_none() && self.is_element(id, "link") {
            self.enabled_sheet_links.insert(id);
        }
        if name == "type" && old.as_deref().is_some_and(|t| t.eq_ignore_ascii_case("password")) {
            self.was_password.insert(id);
        }
        // A replacement or removal discards the previous units.
        if name == "style" {
            self.set_style_flags(id, style_flags.unwrap_or(0));
        }
        if !keep_popover_open && name == "popover" && self.popover_open(id)
            && old.as_deref().map(Self::popover_mode) != value.map(Self::popover_mode) {
            self.set_popover_open(id, false);
        }
        if let Some(entry) = &mut self.history.pending {
            entry.attribute(id, &name, old.as_deref(), value, false);
        }
        let presence_changed = old.is_some() != value.is_some();
        let details_open_changed = details_attribute && name == "open" && presence_changed;
        if details_open_changed {
            self.note_details_toggle(id, value.is_some());
        }
        if name == "open" && self.is_element(id, "dialog") {
            if old.is_none() && value.is_some() {
                self.record_close_order(id);
            } else if value.is_none() {
                self.close_order.remove(&id);
            }
        }
        if name == "autofocus" && value.is_some() && matches!(self.autofocus, DocumentAutofocus::Absent) {
            self.autofocus = DocumentAutofocus::Candidates(Vec::new());
        }
        self.select_attribute_changed(id, &name, old.is_some(), value.is_some());
        if self.lookup.active() {
            self.lookup.attr_changed(id, &name, old.as_deref(), value);
        }
        let details_name_changed = details_attribute && name == "name";
        self.record(Mutation::Attr { node: id, name, old });
        if details_name_changed {
            self.note_named_details(id);
            self.close_inserted_details_if_needed(id);
        } else if details_open_changed && value.is_some() {
            if let Some(other) = self.open_details_peer(id) {
                self.close_details_group_member(other);
            }
        }
    }

    pub fn has_autofocus_attribute(&self, node: NodeId) -> bool {
        self.element(node).is_some_and(|element| {
            matches!(element.ns, Namespace::Html | Namespace::Svg) && element.attr("autofocus").is_some()
                && self.attr_namespace(node, "autofocus").is_none()
        })
    }

    fn queue_autofocus_insertions(&mut self, node: NodeId) {
        if self.nodes[node].first_child.is_none() && self.shadow_root(node).is_none() {
            if self.has_autofocus_attribute(node) && self.is_connected(node) {
                if let DocumentAutofocus::Candidates(candidates) = &mut self.autofocus {
                    candidates.push(node);
                }
            }
            return;
        }
        if !self.is_connected(node) {
            return;
        }
        // Inserting a host also connects its shadow descendants.
        let inserted = self.shadow_including_descendants(node).into_iter()
            .filter(|&node| self.has_autofocus_attribute(node)).collect::<Vec<_>>();
        if let DocumentAutofocus::Candidates(candidates) = &mut self.autofocus {
            candidates.extend(inserted);
        }
    }

    pub fn has_autofocus_candidates(&self) -> bool {
        matches!(&self.autofocus, DocumentAutofocus::Candidates(candidates) if !candidates.is_empty())
    }

    pub fn take_autofocus_candidates(&mut self) -> Vec<NodeId> {
        let DocumentAutofocus::Candidates(candidates) = &mut self.autofocus else { return Vec::new() };
        let mut candidates = std::mem::take(candidates);
        if candidates.len() > 1 {
            // Reinsertion supersedes the earlier position. Deduplicate in
            // reverse order so a long candidate list is processed linearly.
            candidates.reverse();
            let mut seen = std::collections::HashSet::with_capacity(candidates.len());
            candidates.retain(|&node| seen.insert(node));
            candidates.reverse();
        }
        candidates
    }

    pub fn stop_document_autofocus(&mut self) {
        self.autofocus = DocumentAutofocus::Processed;
    }

    /// Is the node attached to the document (reachable from the root,
    /// crossing from shadow roots to their hosts)? An id this document
    /// never allocated (a node of a frame's earlier document, kept by a
    /// script across a navigation) is not.
    pub fn is_connected(&self, id: NodeId) -> bool {
        let mut cur = id;
        loop {
            if cur == Self::ROOT {
                return true;
            }
            let Some(node) = self.nodes.get(cur) else { return false };
            match node.parent {
                Some(p) => cur = p,
                None => match self.shadow_hosts.get(&cur) {
                    Some(&h) => cur = h,
                    None => return false,
                },
            }
        }
    }

    // ---------------------------------------------------------- templates

    /// The associated inert template document, created on first use.
    /// An inert template document is itself its appropriate owner.
    pub fn template_owner_document(&mut self) -> Option<TemplateDocument> {
        if self.is_template_document {
            return None;
        }
        Some(self.template_document.get_or_insert_with(|| TemplateDocument::new(self.is_html)).clone())
    }

    pub fn associated_template_document(&self) -> Option<TemplateDocument> {
        self.template_document.clone()
    }

    /// The content fragment of `<template>` element `template`, created on
    /// first use.
    pub fn template_content(&mut self, template: NodeId) -> NodeId {
        if let Some(c) = self.template_content_fragment(template) {
            return c;
        }
        assert!(self.template_content_endpoint(template).is_none());
        let f = self.create_element("#fragment", vec![]);
        self.attach_template_content(template, TemplateEndpoint::Local(f));
        self.attach_template_host(f, TemplateEndpoint::Local(template));
        f
    }

    pub fn template_content_fragment(&self, template: NodeId) -> Option<NodeId> {
        match self.template_content_endpoint(template)? {
            TemplateEndpoint::Local(fragment) => Some(*fragment),
            TemplateEndpoint::Remote(_) => None,
        }
    }

    pub fn template_host(&self, fragment: NodeId) -> Option<NodeId> {
        match self.template_host_endpoint(fragment)? {
            TemplateEndpoint::Local(template) => Some(*template),
            TemplateEndpoint::Remote(_) => None,
        }
    }

    pub fn template_content_endpoint(&self, template: NodeId) -> Option<&TemplateEndpoint> {
        self.template_contents.get(&template)
    }

    pub fn has_template_contents(&self) -> bool {
        !self.template_contents.is_empty()
    }

    pub fn has_template_hosts(&self) -> bool {
        !self.template_hosts.is_empty()
    }

    pub fn template_host_endpoint(&self, fragment: NodeId) -> Option<&TemplateEndpoint> {
        self.template_hosts.get(&fragment)
    }

    pub fn attach_template_content(&mut self, template: NodeId, content: TemplateEndpoint) {
        self.template_contents.insert(template, content);
    }

    pub fn take_template_content(&mut self, template: NodeId) -> Option<TemplateEndpoint> {
        self.template_contents.remove(&template)
    }

    pub fn attach_template_host(&mut self, fragment: NodeId, host: TemplateEndpoint) {
        self.template_hosts.insert(fragment, host);
    }

    pub fn take_template_host(&mut self, fragment: NodeId) -> Option<TemplateEndpoint> {
        self.template_hosts.remove(&fragment)
    }

    /// After parsing: move the children of every `<template>` under `root`
    /// into its content fragment (nested templates too). With
    /// `declarative_shadow`, a `<template shadowrootmode=open|closed>`
    /// instead becomes the shadow root of its parent element.
    pub fn adopt_template_contents(&mut self, root: NodeId, declarative_shadow: bool) {
        let templates: Vec<NodeId> = self.descendants(root).filter(|&n| self.element(n).map(|e| e.tag == "template" && e.ns == Namespace::Html).unwrap_or(false)).collect();
        if templates.is_empty() {
            return;
        }
        // Innermost first, so nested templates end up in their parent's content.
        for t in templates.into_iter().rev() {
            let mode = if declarative_shadow { self.attr(t, "shadowrootmode").map(|m| m.to_ascii_lowercase()) } else { None };
            let host = self.parent(t).filter(|&p| self.can_host_shadow(p) && !self.shadow_roots.contains_key(&p));
            let target = match (mode.as_deref(), host) {
                (Some(m @ ("open" | "closed")), Some(h)) => {
                    let r = self.attach_shadow(h);
                    let info = ShadowInfo {
                        open: m == "open", declarative: true, available_to_internals: true,
                        manual: self.attr(t, "shadowrootslotassignment").is_some_and(|v| v.eq_ignore_ascii_case("manual")),
                        clonable: self.attr(t, "shadowrootclonable").is_some(),
                        serializable: self.attr(t, "shadowrootserializable").is_some(),
                        delegates_focus: self.attr(t, "shadowrootdelegatesfocus").is_some(),
                        keep_registry_null: self.attr(t, "shadowrootcustomelementregistry").is_some(),
                    };
                    self.shadow_info.insert(r, info);
                    let registry = if info.keep_registry_null {
                        CustomElementRegistry::Null { keep: true }
                    } else {
                        self.custom_element_registry(Self::ROOT)
                    };
                    self.set_custom_element_registry(r, registry);
                    let reference = self.attr(t, "shadowrootreferencetarget").map(str::to_owned);
                    self.set_shadow_reference_target(r, reference);
                    r
                }
                _ => self.template_content(t),
            };
            let kids: Vec<NodeId> = self.children(t).collect();
            for k in kids {
                self.detach(k);
                let registry = self.custom_element_registry(target);
                if registry != CustomElementRegistry::Global {
                    self.inherit_parsed_custom_element_registry(k, registry);
                }
                self.append_child(target, k);
            }
            if Some(target) != self.template_content_fragment(t) {
                self.detach(t);
            }
        }

        let templates: Vec<_> = self.shadow_including_descendants(root).into_iter()
            .filter_map(|node| self.template_content_fragment(node).map(|contents| (node, contents)))
            .collect();
        if templates.is_empty() {
            return;
        }
        let Some(inert) = self.template_owner_document() else { return };
        for (template, contents) in templates {
            let host = self.stable_node(template);
            let linked = inert.write(|doc| {
                let new = doc.create_element("#fragment", Vec::new());
                doc.attach_template_host(new, TemplateEndpoint::Remote(host));
                let children: Vec<_> = self.children(contents).collect();
                for child in children {
                    let copy = doc.import_subtree_taking(self, child);
                    doc.append_child(new, copy);
                }
                doc.stable_node(new)
            });
            self.attach_template_content(template, TemplateEndpoint::Remote(linked));
            self.take_template_host(contents);
            self.clear_children(contents);
        }
    }

    // ---------------------------------------------------------- shadow DOM

    pub fn can_host_shadow(&self, host: NodeId) -> bool {
        let Some(el) = self.element(host) else { return false };
        el.ns == Namespace::Html && (valid_custom_element_name(&el.tag) || matches!(el.tag.as_str(),
            "article" | "aside" | "blockquote" | "body" | "div" | "footer" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "header" | "main" | "nav" | "p" | "section" | "span"))
    }

    /// Attach a shadow root to `host` (or return the existing one).
    pub fn attach_shadow(&mut self, host: NodeId) -> NodeId {
        if let Some(&r) = self.shadow_roots.get(&host) {
            return r;
        }
        let root = self.create_element("#shadow-root", vec![]);
        self.shadow_roots.insert(host, root);
        self.shadow_hosts.insert(root, host);
        root
    }

    pub fn shadow_root(&self, host: NodeId) -> Option<NodeId> {
        self.shadow_roots.get(&host).copied()
    }

    /// The autofocus delegate, or the first suitable area in tree order,
    /// stopping at nested shadow boundaries that do not delegate focus.
    pub fn shadow_focus_delegate(&self, host: NodeId, focusable: &impl Fn(NodeId) -> bool) -> Option<NodeId> {
        let root = self.shadow_root(host)?;
        if !self.shadow_info.get(&root).is_some_and(|info| info.delegates_focus) {
            return None;
        }
        let resolve = |node| {
            if focusable(node) {
                Some(node)
            } else {
                self.shadow_focus_delegate(node, focusable)
            }
        };
        self.descendants(root).skip(1).filter(|&node| self.attr(node, "autofocus").is_some()).find_map(resolve)
            .or_else(|| self.descendants(root).skip(1).find_map(resolve))
    }

    pub fn shadow_host(&self, root: NodeId) -> Option<NodeId> {
        self.shadow_hosts.get(&root).copied()
    }

    pub fn shadow_reference_target(&self, root: NodeId) -> Option<&str> {
        self.shadow_reference_targets.get(&root).map(String::as_str)
    }

    pub fn set_shadow_reference_target(&mut self, root: NodeId, id: Option<String>) {
        if self.shadow_reference_target(root) == id.as_deref() {
            return;
        }
        if let Some(id) = id {
            self.shadow_reference_targets.insert(root, id);
        } else {
            self.shadow_reference_targets.remove(&root);
        }
        self.epoch += 1;
    }

    pub fn is_shadow_root(&self, id: NodeId) -> bool {
        self.shadow_hosts.contains_key(&id)
    }

    /// The root of the tree containing `id` (the document, a shadow root,
    /// or the top of a detached subtree).
    pub fn tree_root(&self, mut id: NodeId) -> NodeId {
        while let Some(p) = self.nodes[id].parent {
            id = p;
        }
        id
    }

    /// The shadow root `id` lives in, if any.
    pub fn containing_shadow_root(&self, id: NodeId) -> Option<NodeId> {
        if self.shadow_hosts.is_empty() {
            return None;
        }
        let r = self.tree_root(id);
        (r != Self::ROOT && self.is_shadow_root(r)).then_some(r)
    }

    /// Parent in the shadow-including tree: a shadow root's parent is its
    /// host.
    pub fn shadow_including_parent(&self, id: NodeId) -> Option<NodeId> {
        self.nodes[id].parent.or_else(|| self.shadow_host(id))
    }

    /// Is `a` a shadow-including inclusive ancestor of `b`?
    pub fn is_shadow_including_inclusive_ancestor(&self, a: NodeId, b: NodeId) -> bool {
        let mut cur = Some(b);
        while let Some(c) = cur {
            if c == a {
                return true;
            }
            cur = self.shadow_including_parent(c);
        }
        false
    }

    /// The slot name of a slottable (`slot` attribute; "" for text and
    /// elements without one).
    pub fn slottable_name(&self, id: NodeId) -> &str {
        self.attr(id, "slot").unwrap_or("")
    }

    pub fn is_slottable(&self, id: NodeId) -> bool {
        match self.nodes.get(id).map(|node| &node.data) {
            Some(NodeData::Element(element)) => !element.tag.starts_with('#'),
            Some(NodeData::Text(_)) => true,
            _ => false,
        }
    }

    /// The first `<slot>` in `root`'s tree (tree order) named `name`.
    fn find_slot(&self, root: NodeId, name: &str) -> Option<NodeId> {
        self.descendants(root).skip(1).find(|&n| self.is_element(n, "slot") && self.attr(n, "name").unwrap_or("") == name)
    }

    /// The slot a slottable is assigned to (its parent must be a shadow
    /// host whose shadow tree has a matching slot).
    /// Is the flat-tree parent `slot` of `id` a slot of a closed shadow
    /// tree (`assignedSlot` does not tell of it)?
    pub fn in_closed_slot(&self, id: NodeId, slot: NodeId) -> bool {
        self.nodes[id].parent != Some(slot)
            && self.containing_shadow_root(slot).is_some_and(|root| self.containing_shadow_root(id) != Some(root) && !self.shadow_info.get(&root).is_some_and(|i| i.open))
    }

    pub fn assigned_slot(&self, id: NodeId) -> Option<NodeId> {
        let parent = self.nodes[id].parent?;
        let root = self.shadow_root(parent)?;
        self.assigned_slot_in(id, root)
    }

    fn assigned_slot_in(&self, id: NodeId, root: NodeId) -> Option<NodeId> {
        if !self.is_slottable(id) {
            return None;
        }
        if self.shadow_info.get(&root).is_some_and(|info| info.manual) {
            let slot = *self.manual_slot_for.get(&id)?;
            return (self.containing_shadow_root(slot) == Some(root)).then_some(slot);
        }
        self.find_slot(root, self.slottable_name(id))
    }

    /// Nodes assigned to `slot` (empty when it is not in a shadow tree or
    /// is not the first slot of its name).
    pub fn assigned_nodes(&self, slot: NodeId) -> Vec<NodeId> {
        if self.shadow_hosts.is_empty() {
            return Vec::new();
        }
        let root = self.tree_root(slot);
        if root == Self::ROOT {
            return Vec::new();
        }
        let Some(host) = self.shadow_host(root) else { return Vec::new() };
        if self.shadow_info.get(&root).is_some_and(|info| info.manual) {
            return self.manual_slot_nodes.get(&slot).into_iter().flatten().copied()
                .filter(|&node| self.parent(node) == Some(host)).collect();
        }
        let name = self.attr(slot, "name").unwrap_or("");
        if self.find_slot(root, name) != Some(slot) {
            return Vec::new();
        }
        self.children(host).filter(|&c| self.is_slottable(c) && self.slottable_name(c) == name).collect()
    }

    /// Replace a manual assignment after all affected slots are known.
    /// The script layer retains assignments that span document arenas.
    pub fn set_manual_slot_nodes(&mut self, slot: NodeId, nodes: Vec<NodeId>) -> bool {
        let old = self.manual_slot_nodes.remove(&slot).unwrap_or_default();
        if old == nodes {
            if !old.is_empty() {
                self.manual_slot_nodes.insert(slot, old);
            }
            return false;
        }
        for &node in &old {
            if self.manual_slot_for.get(&node) == Some(&slot) {
                self.manual_slot_for.remove(&node);
            }
        }
        for &node in &nodes {
            self.manual_slot_for.insert(node, slot);
        }
        let host = self.containing_shadow_root(slot).filter(|root| self.shadow_info.get(root).is_some_and(|info| info.manual))
            .and_then(|root| self.shadow_host(root));
        if let Some(host) = host {
            // Recompute styles and boxes for the old and new flat-tree
            // children. The light DOM itself has not been mutated.
            let mut affected = std::collections::HashSet::new();
            for node in old.into_iter().chain(nodes.iter().copied()) {
                if self.parent(node) == Some(host) && affected.insert(node) {
                    self.record(Mutation::Node { node });
                }
            }
        }
        if !nodes.is_empty() {
            self.manual_slot_nodes.insert(slot, nodes);
        }
        host.is_some()
    }

    /// Children in the flat tree (what gets rendered): a shadow host's
    /// shadow-root children, a slot's assigned nodes (or its fallback
    /// children), otherwise the DOM children.
    pub fn flat_children(&self, id: NodeId) -> Vec<NodeId> {
        if !self.shadow_roots.is_empty() {
            if let Some(root) = self.shadow_root(id) {
                return self.children(root).collect();
            }
            if self.is_element(id, "slot") {
                let assigned = self.assigned_nodes(id);
                if !assigned.is_empty() {
                    return assigned;
                }
            }
        }
        self.children(id).collect()
    }

    /// Element children in the flat tree.
    pub fn flat_child_elements(&self, id: NodeId) -> Vec<NodeId> {
        self.flat_children(id).into_iter().filter(|&c| matches!(self.nodes[c].data, NodeData::Element(_))).collect()
    }

    /// The node whose box contains `id`'s box: the flat-tree parent, the
    /// host for a shadow root, and the DOM parent for unassigned light
    /// children of a host (a conservative answer for invalidation).
    pub fn box_parent(&self, id: NodeId) -> Option<NodeId> {
        if self.shadow_roots.is_empty() {
            return self.nodes[id].parent;
        }
        if let Some(h) = self.shadow_host(id) {
            return Some(h);
        }
        self.flat_parent(id).or(self.nodes[id].parent)
    }

    /// Parent in the flat tree: the assigned slot for children of a shadow
    /// host (`None` when unassigned: not rendered), the host for top-level
    /// nodes of a shadow tree, otherwise the DOM parent.
    pub fn flat_parent(&self, id: NodeId) -> Option<NodeId> {
        let parent = self.nodes[id].parent?;
        if self.shadow_roots.is_empty() {
            return Some(parent);
        }
        if let Some(root) = self.shadow_root(parent) {
            return self.assigned_slot_in(id, root);
        }
        // Shadow roots are parentless in the raw tree. Ordinary parents
        // and the document node can skip the reverse-map lookup.
        if parent != Self::ROOT && self.nodes[parent].parent.is_none() {
            if let Some(h) = self.shadow_host(parent) {
                return Some(h);
            }
        }
        Some(parent)
    }

    /// Pre-order traversal that also enters shadow trees (a host's shadow
    /// root and its subtree come right after the host).
    pub fn shadow_including_descendants(&self, root: NodeId) -> Vec<NodeId> {
        if self.shadow_roots.is_empty() {
            return self.descendants(root).collect();
        }
        let mut out = Vec::new();
        let mut stack = vec![root];
        while let Some(n) = stack.pop() {
            out.push(n);
            let mut child = self.nodes[n].last_child;
            while let Some(k) = child {
                stack.push(k);
                child = self.nodes[k].prev_sibling;
            }
            if let Some(r) = self.shadow_root(n) {
                stack.push(r);
            }
        }
        out
    }

    /// `:defined` matches ordinary elements and upgraded custom elements.
    pub fn is_defined(&self, id: NodeId) -> bool {
        self.element(id).is_some_and(|element| {
            element.ns != Namespace::Html
                || self.defined_custom.contains(&id)
                || (!valid_custom_element_name(&element.tag) && self.custom_element_is(id).is_none())
        })
    }

    /// Shadow roots whose host is connected, in creation order.
    pub fn connected_shadow_roots(&self) -> Vec<NodeId> {
        let mut v: Vec<NodeId> = self.shadow_hosts.iter().filter(|(_, &h)| self.is_connected(h)).map(|(&r, _)| r).collect();
        v.sort_unstable();
        v
    }

    pub fn next_sibling(&self, id: NodeId) -> Option<NodeId> {
        self.nodes[id].next_sibling
    }

    pub fn prev_sibling(&self, id: NodeId) -> Option<NodeId> {
        self.nodes[id].prev_sibling
    }

    pub fn first_child(&self, id: NodeId) -> Option<NodeId> {
        self.nodes[id].first_child
    }

    pub fn last_child(&self, id: NodeId) -> Option<NodeId> {
        self.nodes[id].last_child
    }

    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    pub fn element(&self, id: NodeId) -> Option<&ElementData> {
        match &self.nodes[id].data {
            NodeData::Element(e) => Some(e),
            _ => None,
        }
    }

    /// Raw mutable element access; recorded as an unknown change.
    pub fn element_mut(&mut self, id: NodeId) -> Option<&mut ElementData> {
        if matches!(self.nodes[id].data, NodeData::Element(_)) {
            self.record(Mutation::Node { node: id });
            if self.lookup.active() {
                self.lookup.mark_dirty(id);
            }
        }
        match &mut self.nodes[id].data {
            NodeData::Element(e) => Some(e),
            _ => None,
        }
    }

    /// HTML integer parsing consumes the initial signed decimal digits.
    pub fn explicit_tab_index(&self, id: NodeId) -> Option<i32> {
        let text = self.attr(id, "tabindex")?.trim_start_matches([' ', '\t', '\r', '\n', '\x0c']);
        let sign = usize::from(text.starts_with(['+', '-']));
        let digits = text[sign..].bytes().take_while(u8::is_ascii_digit).count();
        text[..sign + digits].parse().ok()
    }

    pub fn tab_index(&self, id: NodeId) -> i32 {
        if let Some(index) = self.explicit_tab_index(id) { return index; }
        let Some(el) = self.element(id) else { return -1 };
        if el.ns == Namespace::Svg && el.tag == "a" { return 0; }
        if el.ns != Namespace::Html { return -1; }
        let zero = match el.tag.as_str() {
            "a" | "area" | "button" | "frame" | "iframe" | "input" | "object" | "select" | "textarea" => true,
            "summary" => self.parent(id).filter(|&p| self.is_element(p, "details"))
                .and_then(|p| self.child_elements(p).find(|&c| self.is_element(c, "summary"))) == Some(id),
            _ => false,
        };
        if zero { 0 } else { -1 }
    }

    /// The authored summary that labels an HTML details disclosure, if any.
    pub fn first_details_summary(&self, id: NodeId) -> Option<NodeId> {
        self.child_elements(id).find(|&child| {
            self.element(child).is_some_and(|e| e.ns == Namespace::Html && e.tag == "summary")
        })
    }

    pub fn has_default_details_summary(&self, id: NodeId) -> bool {
        self.element(id).is_some_and(|e| e.ns == Namespace::Html && e.tag == "details")
            && self.shadow_root(id).is_none() && self.first_details_summary(id).is_none()
    }

    pub fn tag(&self, id: NodeId) -> Option<&str> {
        self.element(id).map(|e| e.tag.as_str())
    }

    pub fn is_element(&self, id: NodeId, tag: &str) -> bool {
        self.tag(id) == Some(tag)
    }

    pub fn is_text(&self, id: NodeId) -> bool {
        matches!(self.nodes[id].data, NodeData::Text(_))
    }

    pub fn text(&self, id: NodeId) -> Option<&str> {
        match &self.nodes[id].data {
            NodeData::Text(t) => Some(t.as_str()),
            _ => None,
        }
    }

    pub fn attr(&self, id: NodeId, name: &str) -> Option<&str> {
        self.element(id).and_then(|e| e.attr(name))
    }

    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        self.nodes[id].parent
    }

    pub fn children(&self, id: NodeId) -> Children<'_> {
        Children {
            doc: self,
            next: self.nodes[id].first_child,
        }
    }

    pub fn child_elements(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        self.children(id)
            .filter(move |&c| matches!(self.nodes[c].data, NodeData::Element(_)))
    }

    /// Pre-order traversal of the subtree rooted at `root` (inclusive).
    pub fn descendants(&self, root: NodeId) -> Descendants<'_> {
        Descendants {
            doc: self,
            root,
            next: Some(root),
        }
    }

    /// Concatenated text of all text descendants.
    pub fn text_content(&self, id: NodeId) -> String {
        let mut out = String::new();
        for n in self.descendants(id) {
            if let NodeData::Text(t) = &self.nodes[n].data {
                out.push_str(t);
            }
        }
        out
    }

    /// Concatenated text of direct text children.
    pub fn child_text_content(&self, id: NodeId) -> String {
        let mut out = String::new();
        for child in self.children(id) {
            if let NodeData::Text(text) = &self.node(child).data {
                out.push_str(text);
            }
        }
        out
    }

    pub fn remember_parsed_svg_script_text(&mut self, id: NodeId) {
        let text = self.child_text_content(id);
        if !text.is_empty() {
            self.parsed_svg_script_text.insert(id, text);
        }
    }

    pub fn matches_parsed_svg_script_text(&self, id: NodeId, text: &str) -> bool {
        self.parsed_svg_script_text.get(&id).is_some_and(|parsed| parsed == text)
    }

    /// First element in document order with the given tag.
    pub fn find_element(&self, tag: &str) -> Option<NodeId> {
        self.descendants(Self::ROOT)
            .find(|&n| self.is_element(n, tag))
    }

    /// First element with the given `id` attribute.
    pub fn element_by_id(&self, id: &str) -> Option<NodeId> {
        self.descendants(Self::ROOT)
            .find(|&n| self.element(n).map(|e| e.id() == Some(id)).unwrap_or(false))
    }

    pub fn html_element(&self) -> Option<NodeId> {
        self.child_elements(Self::ROOT)
            .find(|&n| self.is_element(n, "html"))
    }

    /// The document element of a standalone SVG drawing. An inline
    /// drawing never takes the place of the document's HTML root.
    pub fn svg_root(&self) -> Option<NodeId> {
        self.child_elements(Self::ROOT).next().filter(|&n|
            self.element(n).is_some_and(|e| e.ns == Namespace::Svg && e.tag == "svg"))
    }

    pub fn body(&self) -> Option<NodeId> {
        let html = self.html_element()?;
        self.child_elements(html).find(|&n| self.is_element(n, "body") || self.is_element(n, "frameset"))
    }

    pub fn head(&self) -> Option<NodeId> {
        let html = self.html_element()?;
        self.child_elements(html).find(|&n| self.is_element(n, "head"))
    }

    pub fn title(&self) -> Option<String> {
        self.find_element("title").map(|t| {
            // Strip and collapse ASCII whitespace (not other spaces).
            self.text_content(t)
                .split(|c: char| matches!(c, '\t' | '\n' | '\x0c' | '\r' | ' '))
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        })
    }

    /// Nearest ancestor-or-self that satisfies `pred`.
    pub fn ancestor_or_self(&self, mut id: NodeId, pred: impl Fn(NodeId) -> bool) -> Option<NodeId> {
        loop {
            if pred(id) {
                return Some(id);
            }
            id = self.nodes[id].parent?;
        }
    }

    pub fn dump(&self) -> String {
        let mut s = String::new();
        self.dump_into(Self::ROOT, 0, &mut s);
        s
    }

    fn dump_into(&self, id: NodeId, depth: usize, out: &mut String) {
        use std::fmt::Write;
        let pad = "  ".repeat(depth);
        match &self.nodes[id].data {
            NodeData::Document => writeln!(out, "{pad}#document").unwrap(),
            NodeData::Element(e) => {
                write!(out, "{pad}<{}", e.tag).unwrap();
                for (k, v) in &e.attrs {
                    write!(out, " {k}=\"{}\"", v.replace('"', "&quot;")).unwrap();
                }
                writeln!(out, ">").unwrap();
            }
            NodeData::Text(t) => {
                let t = t.trim();
                if !t.is_empty() {
                    let short: String = t.chars().take(60).collect();
                    writeln!(out, "{pad}\"{short}\"").unwrap();
                }
            }
            NodeData::Comment(c) => {
                let short: String = c.chars().take(40).collect();
                writeln!(out, "{pad}<!-- {short} -->").unwrap();
            }
            NodeData::Doctype(d) => writeln!(out, "{pad}<!DOCTYPE {}>", d.name).unwrap(),
        }
        for c in self.children(id) {
            self.dump_into(c, depth + 1, out);
        }
    }
}

impl fmt::Debug for Document {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.dump())
    }
}

pub struct Children<'a> {
    doc: &'a Document,
    next: Option<NodeId>,
}

impl Iterator for Children<'_> {
    type Item = NodeId;
    fn next(&mut self) -> Option<NodeId> {
        let cur = self.next?;
        self.next = self.doc.nodes[cur].next_sibling;
        Some(cur)
    }
}

pub struct Descendants<'a> {
    doc: &'a Document,
    root: NodeId,
    next: Option<NodeId>,
}

impl Iterator for Descendants<'_> {
    type Item = NodeId;
    fn next(&mut self) -> Option<NodeId> {
        let cur = self.next?;
        let nodes = &self.doc.nodes;
        if let Some(c) = nodes[cur].first_child {
            self.next = Some(c);
        } else {
            let mut n = cur;
            loop {
                if n == self.root {
                    self.next = None;
                    break;
                }
                if let Some(s) = nodes[n].next_sibling {
                    self.next = Some(s);
                    break;
                }
                match nodes[n].parent {
                    Some(p) => n = p,
                    None => {
                        self.next = None;
                        break;
                    }
                }
            }
        }
        Some(cur)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_margins_are_non_negative_integers_or_the_default() {
        for (value, px) in [("0", 0), (" +12px", 12), ("-0", 0), ("007", 7), ("-3", 8), ("", 8), ("x", 8), ("1e9", 1), ("99999999999", MAX_PAGE_MARGIN)] {
            assert_eq!(page_margin(value), px, "{value:?}");
        }
    }

    #[test]
    fn typed_style_units_move_with_the_declaration_and_leave_no_old_marker() {
        let mut a = Document::new();
        let mut b = Document::new();
        let host = a.create_element("section", vec![]);
        let child = a.create_element("span", vec![]);
        a.append_child(host, child);
        let text = "opacity: 10%; stroke-opacity: 60%;";
        a.set_attr(child, "style", Some(text));
        assert!(a.typed_style_flags.is_none());
        a.set_style_declarations(child, text, 5);
        a.set_attr(child, "style", Some(text));
        assert_eq!(a.typed_style_flags(child), 5);
        let tree = b.adopt_detached_from(&mut a, host);
        assert!(a.typed_style_flags.is_none());
        let moved = b.children(tree.root).next().unwrap();
        assert_eq!(b.typed_style_flags(moved), 5);
        let copy = b.clone_dom_tree(moved, false);
        b.set_attr(moved, "style", Some(&format!("{text} ")));
        assert_eq!(b.typed_style_flags(moved), 0);
        assert_eq!(b.typed_style_flags(copy), 5);
        let snapshot = b.snapshot_adoption(copy);
        assert!(b.typed_style_flags.is_none());
        let target = a.receive_adoption(snapshot).root;
        assert_eq!(a.typed_style_flags(target), 5);
        a.set_attr(target, "style", None);
        assert!(a.typed_style_flags.is_none());
    }

    /// The text of a raw-text element is serialized as is by both
    /// `outerHTML` and `innerHTML` (Backbone / Underscore templates live in
    /// `<script type="text/template">` and are read with `innerHTML`).
    #[test]
    fn raw_text_serialization() {
        let mut d = Document::new();
        let s = d.create_element("script", vec![("type".into(), "text/template".into())]);
        d.append_child(Document::ROOT, s);
        let t = d.create_text("<li class=\"a\"><%- title %> & co</li>");
        d.append_child(s, t);
        assert_eq!(d.serialize(s, false), "<li class=\"a\"><%- title %> & co</li>");
        assert_eq!(d.serialize(s, true), "<script type=\"text/template\"><li class=\"a\"><%- title %> & co</li></script>");
        let p = d.create_element("p", vec![]);
        d.append_child(Document::ROOT, p);
        let t = d.create_text("a<b & c");
        d.append_child(p, t);
        assert_eq!(d.serialize(p, false), "a&lt;b &amp; c");
    }

    #[test]
    fn tree_ops() {
        let mut d = Document::new();
        let html = d.create_element("HTML", vec![]);
        d.append_child(Document::ROOT, html);
        let body = d.create_element("body", vec![("id".into(), "b".into())]);
        d.append_child(html, body);
        let t = d.create_text("hi");
        d.append_child(body, t);
        assert_eq!(d.tag(html), Some("html"));
        assert_eq!(d.body(), Some(body));
        assert_eq!(d.element_by_id("b"), Some(body));
        assert_eq!(d.text_content(html), "hi");
        assert_eq!(d.descendants(Document::ROOT).count(), 4);
    }

    #[test]
    fn frame_removals_outlive_the_layout_journal_and_exclude_state_preserving_moves() {
        let mut doc = Document::new();
        let parent = doc.create_element("div", vec![]);
        let host = doc.create_element("div", vec![]);
        let shadow = doc.attach_shadow(host);
        let frame = doc.create_element("iframe", vec![]);
        let sibling = doc.create_element("iframe", vec![]);
        doc.append_child(Document::ROOT, parent);
        doc.append_child(Document::ROOT, host);
        doc.append_child(shadow, frame);
        doc.append_child(parent, sibling);
        doc.track_frame_owner(frame);
        doc.track_frame_owner(sibling);
        doc.track_mutations(true);

        doc.move_before(parent, host, None);
        assert!(doc.take_detached_frame_owners().is_empty());

        doc.insert_before(Document::ROOT, host, None);
        assert!(doc.is_connected(frame));
        assert!(!doc.take_mutations().is_empty());
        assert_eq!(doc.take_detached_frame_owners(), [frame]);
        assert!(doc.take_detached_frame_owners().is_empty());
    }

    #[test]
    fn mutation() {
        let mut d = Document::new();
        let html = d.create_element("html", vec![]);
        d.append_child(Document::ROOT, html);
        let a = d.create_element("a", vec![]);
        let b = d.create_element("b", vec![]);
        let c = d.create_element("c", vec![]);
        d.append_child(html, a);
        d.append_child(html, c);
        d.insert_before(html, b, Some(c));
        let tags: Vec<_> = d.children(html).map(|n| d.tag(n).unwrap().to_string()).collect();
        assert_eq!(tags, ["a", "b", "c"]);
        d.detach(b);
        assert!(!d.is_connected(b));
        let tags: Vec<_> = d.children(html).map(|n| d.tag(n).unwrap().to_string()).collect();
        assert_eq!(tags, ["a", "c"]);
        d.replace_child(c, b);
        let tags: Vec<_> = d.children(html).map(|n| d.tag(n).unwrap().to_string()).collect();
        assert_eq!(tags, ["a", "b"]);
        d.track_mutations(true);
        d.set_attr(a, "ID", Some("x"));
        d.set_attr(a, "id", Some("x"));
        assert_eq!(d.take_mutations().entries, vec![Mutation::Attr { node: a, name: "id".into(), old: None }]);
        assert_eq!(d.element_by_id("x"), Some(a));
        let t = d.create_text("hi & <bye>");
        d.append_child(a, t);
        let copy = d.clone_subtree(html, true);
        assert_eq!(d.serialize(copy, true), "<html><a id=\"x\">hi &amp; &lt;bye&gt;</a><b></b></html>");
        // Cycles are refused.
        d.insert_before(a, html, None);
        assert_eq!(d.parent(html), Some(Document::ROOT));
    }

    #[test]
    fn shadow_trees_and_slots() {
        let mut d = Document::new();
        let html = d.create_element("html", vec![]);
        d.append_child(Document::ROOT, html);
        let host = d.create_element("x-card", vec![]);
        d.append_child(html, host);
        let title = d.create_element("span", vec![("slot".into(), "title".into())]);
        let text = d.create_text("body text");
        let unassigned = d.create_element("i", vec![("slot".into(), "nope".into())]);
        d.append_child(host, title);
        d.append_child(host, text);
        d.append_child(host, unassigned);
        let root = d.attach_shadow(host);
        assert_eq!(d.attach_shadow(host), root);
        let header = d.create_element("header", vec![]);
        let s_title = d.create_element("slot", vec![("name".into(), "title".into())]);
        let s_default = d.create_element("slot", vec![]);
        let fallback = d.create_text("fallback");
        d.append_child(root, header);
        d.append_child(header, s_title);
        d.append_child(root, s_default);
        d.append_child(s_default, fallback);
        assert!(d.is_connected(s_title));
        assert_eq!(d.parent(root), None);
        assert_eq!(d.shadow_host(root), Some(host));
        assert_eq!(d.containing_shadow_root(s_title), Some(root));
        assert_eq!(d.assigned_slot(title), Some(s_title));
        assert_eq!(d.assigned_slot(text), Some(s_default));
        assert_eq!(d.assigned_slot(unassigned), None);
        assert_eq!(d.assigned_nodes(s_default), vec![text]);
        assert_eq!(d.flat_children(host), vec![header, s_default]);
        assert_eq!(d.flat_children(s_title), vec![title]);
        assert_eq!(d.flat_parent(title), Some(s_title));
        assert_eq!(d.flat_parent(header), Some(host));
        assert_eq!(d.flat_parent(s_title), Some(header));
        assert_eq!(d.containing_shadow_root(title), None);
        assert_eq!(d.flat_parent(unassigned), None);
        assert!(d.is_shadow_including_inclusive_ancestor(html, s_title));
        assert_eq!(
            d.shadow_including_descendants(host),
            vec![host, root, header, s_title, s_default, fallback, title, text, unassigned],
        );
        // With nothing assigned, a slot renders its fallback content.
        d.detach(text);
        assert_eq!(d.flat_children(s_default), vec![fallback]);
        assert_eq!(d.connected_shadow_roots(), vec![root]);
    }
}

#[cfg(test)]
mod document_identity_tests {
    use super::*;
    #[test]
    fn document_clones_and_open_do_not_keep_the_old_identity_alive() {
        let mut document = Document::new();
        let identity = document.weak_identity();
        assert!(identity.is_for(&document));
        let snapshot = document.clone();
        assert!(!identity.is_for(&snapshot));
        document.create_element("p", Vec::new());
        assert!(identity.is_for(&document));
        document.replace_identity();
        assert!(!identity.is_for(&document));
        assert_eq!(identity.0.strong_count(), 0);
        fn assert_send<T: Send>() {}
        assert_send::<Document>();
    }
}
