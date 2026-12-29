//! Style resolution: the user-agent stylesheet, value parsing, the cascade
//! (origin, importance, specificity, order) and inheritance, producing a
//! `ComputedStyle` per element (and per `::before` / `::after` / `::marker`
//! pseudo-element), plus `@font-face` and `@keyframes` collection.

pub mod cascade;
pub mod carousel;
pub mod highlight;
pub mod computed;
pub mod props;
pub mod restyle;
pub mod shapes;
pub mod text_transform;
#[cfg(test)]
mod tests_props;
#[cfg(test)]
mod tests_errors;
pub mod ua;
pub mod values;
mod vars;
mod color_spaces;
pub mod color_calc;
pub mod specified_math;
pub mod registered;
pub mod counter_style;
pub mod color_model;
pub mod color_profile;

pub use computed::*;
pub use color_spaces::{alpha_parts, layer_parts, color_to_wide, interpolate as interpolate_color, interpolate_wide, wide_to_color, ComputedColor, ColorInterp, HueMethod, InterpSpace, Wide};
pub use restyle::{ElementVars, RestyleOutcome, StyleChange, StyleEngine};
pub use rabbithole_css::{Declaration, MatchState, MediaEnv, PseudoElement, Stylesheet};

use rabbithole_dom::{Document, NodeId};
use std::collections::HashMap;

pub use props::keyword_props::take_initial_target_seen;
pub use props::misc::{take_containers_seen, take_content_auto_seen};

/// Let `@supports` (parsed by `rabbithole_css`) check declarations
/// against the property grammars of this crate.
pub fn install_supports_validator() {
    rabbithole_css::supports::set_declaration_validator(cascade::supports_declaration);
}
use std::rc::Rc;

/// One `src` entry of an `@font-face` rule.
#[derive(Debug, Clone, PartialEq)]
pub struct FontSource {
    /// Absolute URL (resolved through `StyleOptions::resolve_url`).
    pub url: String,
    /// `format("woff2")` hint, lower-cased.
    pub format: Option<String>,
    /// Request modifiers of this particular source, including its sheet
    /// when a referrer policy was specified.
    pub options: Option<std::sync::Arc<rabbithole_css::urls::UrlRequest>>,
}

/// A collected `@font-face` rule.
#[derive(Debug, Clone, PartialEq)]
pub struct FontFace {
    pub family: String,
    pub sources: Vec<FontSource>,
    /// Weight range (min, max); a single weight has min == max.
    pub weight: (u16, u16),
    pub italic: bool,
    /// `font-stretch` range in percent (min, max); `normal` is (100, 100).
    pub stretch: (u16, u16),
    /// `font-display` (`auto` when unspecified).
    pub display: String,
    /// `unicode-range` as inclusive code point ranges.
    pub unicode_range: Option<Vec<(u32, u32)>>,
    /// The `font-feature-settings` descriptor (default features of the
    /// face, before the element's own).
    pub feature_settings: Vec<rabbithole_gfx::FontFeature>,
    /// `ascent-override`, `descent-override` and `line-gap-override`.
    pub metric_overrides: rabbithole_gfx::MetricOverrides,
    /// Registered by `document.fonts` rather than by a style sheet of the
    /// document.
    pub from_script: bool,
}

pub(crate) struct Keyframes {
    frames: Rc<[(Vec<f32>, Vec<Declaration>)]>,
    base_url: Option<Rc<str>>,
}

/// One group of a view transition's pseudo-element tree: the
/// `view-transition-name`, the `view-transition-class`es of the group and
/// of the old and new images that exist.
#[derive(Debug, Clone, Default)]
pub struct VtGroupSpec {
    pub name: String,
    pub group_classes: Vec<String>,
    pub old: Option<Vec<String>>,
    pub new: Option<Vec<String>>,
    /// The group's box size and its transform to the viewport (acting from
    /// the box's top left corner): they become the group's `width`,
    /// `height` and `transform`, which author rules may override.
    pub geometry: Option<((f32, f32), [f32; 6])>,
    /// The index, earlier in the list, of the group this one nests in (CSS
    /// View Transitions 2 §nested view transition groups).
    pub parent: Option<usize>,
    /// For a group others nest in: the `border-width` (top, right, bottom,
    /// left), the `border-radius` and the `corner-shape` of its element, which
    /// the box holding the nested groups takes.
    pub children_box: Option<([f32; 4], String, [CornerShape; 4])>,
    /// Properties of its element the group takes (`writing-mode`,
    /// `direction`, `text-orientation`): CSS View Transitions 1
    /// §capture the image.
    pub copied: Vec<(&'static str, &'static str)>,
}

/// The `transform` that gives a group box of size `w` x `h` the transform
/// `m` to the viewport, acting from its top left corner, given that
/// transforms act about the center of the box by default.
pub fn vt_group_transform(w: f32, h: f32, m: [f32; 6]) -> [f32; 6] {
    let (ox, oy) = (w / 2.0, h / 2.0);
    multiply_matrix([1.0, 0.0, 0.0, 1.0, -ox, -oy], multiply_matrix(m, [1.0, 0.0, 0.0, 1.0, ox, oy]))
}

/// The computed styles of a group's pseudo-elements.
#[derive(Debug, Clone)]
pub struct VtGroupStyles {
    pub group: Rc<ComputedStyle>,
    pub pair: Rc<ComputedStyle>,
    pub old: Option<Rc<ComputedStyle>>,
    pub new: Option<Rc<ComputedStyle>>,
    /// `::view-transition-group-children()`, for a group others nest in.
    pub children: Option<Rc<ComputedStyle>>,
}

/// The computed styles of a view transition's pseudo-element tree.
#[derive(Debug, Clone)]
pub struct VtStyles {
    /// `::view-transition`
    pub root: Rc<ComputedStyle>,
    pub groups: Vec<VtGroupStyles>,
}

/// By element and pseudo-element: the position option in use.
pub type Positions = HashMap<(NodeId, Option<PseudoElement>), LastPosition>;

/// The last successful options. A layout only proposes them: they are
/// recorded at the next rendering opportunity, so that layouts forced by
/// scripts between two frames do not count.
#[derive(Default)]
pub struct PositionMemory {
    pub recorded: Positions,
    pub latest: Option<Positions>,
}

impl PositionMemory {
    pub fn record(&mut self) {
        if let Some(latest) = self.latest.take() {
            self.recorded = latest;
        }
    }
}

/// A box's last successful position option (CSS Anchor Positioning 1 §5) and
/// what it was chosen for: a change to any of it forgets the option.
pub struct LastPosition {
    /// The index in `position-try-fallbacks`; `None`: the base style.
    pub choice: Option<usize>,
    pub style: Rc<ComputedStyle>,
    /// The `@position-try` rules the list names.
    pub rules: Vec<Option<Vec<Declaration>>>,
}

impl LastPosition {
    /// Are the properties a position option can set, and those that select
    /// options and anchors, still the same?
    pub fn applies_to(&self, style: &ComputedStyle, rules: &[Option<Vec<Declaration>>]) -> bool {
        let (a, b) = (&*self.style, style);
        a.position_try_fallbacks == b.position_try_fallbacks && a.position_try_order == b.position_try_order
            && a.position_area == b.position_area && a.position_anchor == b.position_anchor
            && a.inset == b.inset && a.margin == b.margin
            && a.width == b.width && a.height == b.height
            && a.min_width == b.min_width && a.min_height == b.min_height
            && a.max_width == b.max_width && a.max_height == b.max_height
            && a.justify_self == b.justify_self && a.align_self == b.align_self
            && self.rules == rules
    }
}

/// Styles indexed by `NodeId`. Non-element nodes and `display: none`
/// subtrees have `None`.
pub struct StyledTree {
    pub styles: Vec<Option<Rc<ComputedStyle>>>,
    /// `::before` styles; `Some` only when a rule matched and `content` is
    /// neither `normal` nor `none`.
    pub before: Vec<Option<Rc<ComputedStyle>>>,
    /// `::after` styles (same rule as `before`).
    pub after: Vec<Option<Rc<ComputedStyle>>>,
    /// `::marker` styles; `Some` when any `::marker` rule matched.
    pub marker: Vec<Option<Rc<ComputedStyle>>>,
    /// `::first-letter` styles; `Some` when any `::first-letter` rule matched.
    pub first_letter: Vec<Option<Rc<ComputedStyle>>>,
    /// `::first-line` styles; `Some` when any `::first-line` rule matched.
    pub first_line: Vec<Option<Rc<ComputedStyle>>>,
    /// Some element has (or had, since the last full restyle) a
    /// `::first-letter` / `::first-line` style.
    pub any_first_letter: bool,
    pub any_first_line: bool,
    /// Carousel pseudo-element styles (filled by
    /// [`StyleEngine::carousel_styles`], empty on other pages).
    pub carousel: HashMap<NodeId, carousel::CarouselStyles>,
    /// For elements with `::column::scroll-marker`: how many columns the
    /// last layout gave them, and the current one.
    pub carousel_columns: HashMap<NodeId, (u32, u32)>,
    pub any_position_area: bool,
    /// The last successful `position-try` option of each anchor-positioned
    /// box (CSS Anchor Positioning 1 §5): written by each layout, read by the
    /// next one.
    pub position_memory: std::cell::RefCell<PositionMemory>,
    pub any_motion_path: bool,
    /// Some element has `contain-intrinsic-size: auto`.
    pub any_cis_auto: bool,
    pub any_reading_flow: bool,
    /// @position-try names belong to the tree scope that owns the sheet.
    pub position_tries: HashMap<NodeId, HashMap<String, Vec<Declaration>>>,
    pub font_faces: Vec<FontFace>,
    /// `@counter-style` rules by name (the last one wins).
    pub counter_styles: counter_style::CounterStyles,
    /// `@color-profile` rules: (name, absolute URL of the profile).
    pub color_profiles: Vec<(String, String)>,
    /// Raw `@keyframes` by tree root and name: (offsets, declarations) per frame.
    pub(crate) keyframes: HashMap<NodeId, HashMap<String, Keyframes>>,
    /// Computed font size of the root element (px).
    pub root_font_size: f32,
    /// Available phone width in device-independent pixels for automatic
    /// text sizing in layout. Absent outside a reduced desktop page.
    pub text_autosizing_width: Option<f32>,
    /// The pseudo-elements of the active view transition, by the atom of
    /// their canonical selector; the engine keeps them.
    pub vt: HashMap<u16, Option<Rc<ComputedStyle>>>,
    /// The user-agent `@keyframes` of that transition.
    pub vt_keyframes: HashMap<String, Rc<[(Vec<f32>, Vec<Declaration>)]>>,
}

impl StyledTree {
    pub fn get(&self, id: NodeId) -> Option<&Rc<ComputedStyle>> {
        self.styles.get(id).and_then(|s| s.as_ref())
    }

    /// Resolve an animation name in its reference scope, walking out through
    /// shadow hosts. Return the definition's scope with its frames.
    pub fn keyframes_for(
        &self,
        doc: &Document,
        mut scope: Option<NodeId>,
        name: &str,
    ) -> Option<(Option<NodeId>, &[(Vec<f32>, Vec<Declaration>)])> {
        let name = props::misc::plain_keyframes_name(name);
        if let Some(frames) = (!self.vt_keyframes.is_empty()).then(|| self.vt_keyframes.get(name)).flatten() {
            return Some((None, frames.as_ref()));
        }
        loop {
            let root = scope.unwrap_or(Document::ROOT);
            if let Some(frames) = self.keyframes.get(&root).and_then(|rules| rules.get(name)) {
                return Some((scope, frames.frames.as_ref()));
            }
            let host = doc.shadow_host(scope?)?;
            scope = doc.containing_shadow_root(host);
        }
    }

    /// The `@keyframes` frames [`StyledTree::keyframes_for`] finds, shared: an
    /// animation keeps them to notice that its rule changed.
    pub fn keyframes_shared(&self, doc: &Document, scope: Option<NodeId>, name: &str) -> Option<Rc<[(Vec<f32>, Vec<Declaration>)]>> {
        let name = props::misc::plain_keyframes_name(name);
        if let Some(frames) = self.vt_keyframes.get(name) {
            return Some(frames.clone());
        }
        let (definition, _) = self.keyframes_for(doc, scope, name)?;
        self.keyframes.get(&definition.unwrap_or(Document::ROOT))?.get(name).map(|k| k.frames.clone())
    }

    /// The defining stylesheet is the base for relative URLs, even
    /// when a shadow host supplied the winning keyframes.
    pub fn keyframe_base(&self, definition_scope: Option<NodeId>, name: &str) -> Option<&str> {
        let name = props::misc::plain_keyframes_name(name);
        self.keyframes.get(&definition_scope.unwrap_or(Document::ROOT))?.get(name)?.base_url.as_deref()
    }

    /// Style of a generated pseudo-element of `id`, if it generates a box.
    pub fn pseudo(&self, id: NodeId, which: PseudoElement) -> Option<&Rc<ComputedStyle>> {
        let v = match which {
            PseudoElement::Before => &self.before,
            PseudoElement::After => &self.after,
            PseudoElement::Marker => &self.marker,
            PseudoElement::FirstLetter => &self.first_letter,
            PseudoElement::FirstLine => &self.first_line,
            PseudoElement::ViewTransition(a) => return self.vt.get(&a).and_then(|s| s.as_ref()),
            _ => return None,
        };
        v.get(id).and_then(|s| s.as_ref())
    }

    /// The slot holding the style of `which` for `id`: `::backdrop` lives in
    /// the marker slot (a top-layer element has no `::marker`).
    /// Like [`StyledTree::pseudo_slot_mut`], shared.
    pub fn pseudo_slot_ref(&self, id: NodeId, which: PseudoElement) -> Option<&Option<Rc<ComputedStyle>>> {
        let v = match which {
            PseudoElement::Before => &self.before,
            PseudoElement::After => &self.after,
            PseudoElement::Marker | PseudoElement::Backdrop => &self.marker,
            PseudoElement::FirstLetter => &self.first_letter,
            PseudoElement::FirstLine => &self.first_line,
            PseudoElement::ViewTransition(a) => return self.vt.get(&a),
            _ => return None,
        };
        v.get(id)
    }

    pub fn pseudo_slot_mut(&mut self, id: NodeId, which: PseudoElement) -> Option<&mut Option<Rc<ComputedStyle>>> {
        let v = match which {
            PseudoElement::Before => &mut self.before,
            PseudoElement::After => &mut self.after,
            PseudoElement::Marker | PseudoElement::Backdrop => &mut self.marker,
            PseudoElement::FirstLetter => &mut self.first_letter,
            PseudoElement::FirstLine => &mut self.first_line,
            PseudoElement::ViewTransition(a) => return self.vt.get_mut(&a),
            _ => return None,
        };
        v.get_mut(id)
    }

    pub fn empty() -> StyledTree {
        StyledTree {
            styles: Vec::new(),
            before: Vec::new(),
            after: Vec::new(),
            marker: Vec::new(),
            first_letter: Vec::new(),
            first_line: Vec::new(),
            any_first_letter: false,
            carousel: HashMap::new(),
            carousel_columns: HashMap::new(),
            any_first_line: false,
            any_position_area: false,
            position_memory: Default::default(),
            any_motion_path: false,
            any_cis_auto: false,
            any_reading_flow: false,
            position_tries: HashMap::new(),
            font_faces: Vec::new(),
            counter_styles: Default::default(),
            color_profiles: Vec::new(),
            keyframes: HashMap::new(),
            root_font_size: 16.0,
            text_autosizing_width: None,
            vt: HashMap::new(),
            vt_keyframes: HashMap::new(),
        }
    }
}

/// Extra inputs for style resolution.
pub struct StyleOptions<'a> {
    /// Dynamic state for `:hover` / `:focus` / `:active` / `:target`.
    pub state: &'a MatchState,
    /// `(base, raw_url) -> absolute_url`, where `base` is the stylesheet's
    /// `base_url` (or `document_base` for inline styles). Used for
    /// `url()` values in `background`, `content`, `@font-face src`, ...
    pub resolve_url: &'a dyn Fn(&str, &str) -> Option<String>,
    /// Absolute URL of the document.
    pub document_base: &'a str,
}

fn no_resolve(_base: &str, raw: &str) -> Option<String> {
    Some(raw.to_string())
}

/// Resolve styles for the whole document (no dynamic state, URLs kept as
/// written).
pub fn style_tree(doc: &Document, author: &[Stylesheet], env: &MediaEnv) -> StyledTree {
    let state = MatchState::default();
    let opts = StyleOptions {
        state: &state,
        resolve_url: &no_resolve,
        document_base: "",
    };
    cascade::style_tree_with(doc, author, env, &opts)
}

/// Resolve styles with dynamic state and URL resolution.
pub fn style_tree_with(doc: &Document, author: &[Stylesheet], env: &MediaEnv, opts: &StyleOptions) -> StyledTree {
    cascade::style_tree_with(doc, author, env, opts)
}

/// Style of one element computed on demand (see `cascade::style_chain`).
pub fn style_chain(doc: &Document, author: &[Stylesheet], env: &MediaEnv, opts: &StyleOptions, node: NodeId) -> Option<Rc<ComputedStyle>> {
    cascade::style_chain(doc, author, env, opts, node)
}
