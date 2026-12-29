//! Builds the renderable tree from a DOM subtree rooted at an `<svg>`.

use crate::style::{tokens_to_string, Specified, PRESENTATION_ATTRS};
use crate::text::{Chunk, Positions, TextFlow, TextNode};
use crate::units::{
    length_or, multiply, parse_aspect_ratio, parse_length, parse_number, parse_transform, parse_viewbox,
    transform_rect_bounds, AspectRatio, Length, ViewBox,
};
use rabbithole_css::{matches, MediaEnv, Specificity, StyleRule};
use rabbithole_dom::{Document, NodeData, NodeId};
use rabbithole_gfx::{parse_svg_path, Color, ColorStop, Image, Matrix, PathSeg, Point, Rect, IDENTITY};
use std::collections::HashMap;

/// Gradient `spreadMethod`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Spread {
    Pad,
    Reflect,
    Repeat,
}

/// A linear or radial gradient definition. Coordinates keep their
/// `Length` form; `units_bbox` selects objectBoundingBox (default).
#[derive(Debug, Clone, PartialEq)]
pub struct Gradient {
    pub linear: bool,
    pub x1: Option<Length>,
    pub y1: Option<Length>,
    pub x2: Option<Length>,
    pub y2: Option<Length>,
    pub cx: Option<Length>,
    pub cy: Option<Length>,
    pub r: Option<Length>,
    pub fr: Option<Length>,
    pub fx: Option<Length>,
    pub fy: Option<Length>,
    pub units_bbox: Option<bool>,
    pub transform: Option<Matrix>,
    pub spread: Option<Spread>,
    pub stops: Vec<ColorStop>,
    pub href: Option<Box<str>>,
}

impl Default for Gradient {
    fn default() -> Self {
        Gradient {
            linear: true,
            x1: None,
            y1: None,
            x2: None,
            y2: None,
            cx: None,
            cy: None,
            r: None,
            fr: None,
            fx: None,
            fy: None,
            units_bbox: None,
            transform: None,
            spread: None,
            stops: Vec::new(),
            href: None,
        }
    }
}

/// Node kinds of the renderable tree.
#[derive(Debug, Clone)]
pub enum Kind {
    /// The outermost `<svg>` (viewport handled by `render`).
    Root,
    /// Nested `<svg>`: viewport rect in the parent's user space.
    Svg {
        rect: Rect,
        viewbox: Option<ViewBox>,
        par: AspectRatio,
        overflow_visible: bool,
    },
    Group,
    Defs,
    Symbol {
        viewbox: Option<ViewBox>,
        par: AspectRatio,
        width: Option<f32>,
        height: Option<f32>,
        overflow_visible: bool,
    },
    Use {
        href: String,
        x: f32,
        y: f32,
        width: Option<f32>,
        height: Option<f32>,
        /// The document `href` is an id of, when it is not this one.
        sheet: Option<std::sync::Arc<crate::SvgTree>>,
    },
    Shape { path: Vec<PathSeg>, markable: bool },
    Marker(Box<crate::marker::Marker>),
    Text(TextNode),
    Image {
        image: Image,
        rect: Rect,
        par: AspectRatio,
    },
    Gradient(Gradient),
    ClipPath {
        units_bbox: bool,
    },
    /// `<mask>` (its content is the node's children): `maskUnits` /
    /// `maskContentUnits` are objectBoundingBox, and the mask region.
    Mask {
        units_bbox: bool,
        content_bbox: bool,
        x: Option<Length>,
        y: Option<Length>,
        width: Option<Length>,
        height: Option<Length>,
    },
    /// `<pattern>` (its content is the node's children).
    Pattern(Pattern),
}

/// `<pattern>` attributes (`None`: inherited through `href`, else the
/// default).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Pattern {
    pub x: Option<Length>,
    pub y: Option<Length>,
    pub width: Option<Length>,
    pub height: Option<Length>,
    /// `patternUnits` is `objectBoundingBox` (the default).
    pub units_bbox: Option<bool>,
    /// `patternContentUnits` is `objectBoundingBox` (default
    /// `userSpaceOnUse`).
    pub content_bbox: Option<bool>,
    pub transform: Option<Matrix>,
    pub viewbox: Option<ViewBox>,
    pub par: Option<AspectRatio>,
    pub href: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Node {
    pub kind: Kind,
    pub spec: Specified,
    pub transform: Matrix,
    pub children: Vec<usize>,
    pub id: Option<String>,
    /// Bounding box in this node's own user space (children transforms
    /// applied, this node's `transform` not), when known.
    pub bbox: Option<Rect>,
    /// CSS `transform` / `transform-origin` / `transform-box`, resolved
    /// into `transform` once bounding boxes are known.
    pub xform: Option<Box<XformSpec>>,
    /// The element it was built from (hit testing).
    pub dom: Option<NodeId>,
}

/// The CSS transform properties of an element.
#[derive(Debug, Clone)]
pub struct XformSpec {
    /// CSS `transform` text (from the page's CSS), replacing the attribute.
    pub css: Option<String>,
    /// `transform-origin` (CSS or attribute); `0 0` when absent.
    pub origin: Option<String>,
    /// `transform-box` keyword.
    pub tbox: Option<String>,
    /// The nearest viewport's size (`view-box`).
    pub view: (f32, f32),
}

/// Result of building.
pub struct Built {
    pub nodes: Vec<Node>,
    pub root: usize,
    pub ids: HashMap<String, usize>,
    pub width: Option<f32>,
    pub height: Option<f32>,
    /// The root's `width` / `height` attributes are zero lengths.
    pub zero_size: (bool, bool),
    pub viewbox: Option<ViewBox>,
    pub par: AspectRatio,
    pub overflow_visible: bool,
    /// Ids that `<use>` elements name and nothing built before them had: of
    /// elements elsewhere in the document, or in it later.
    pub outside_uses: Vec<String>,
    /// `<filter>` elements by id.
    pub filters: HashMap<String, std::sync::Arc<crate::filter::FilterDef>>,
    /// The CSS background color of the root of a standalone SVG document
    /// (it paints the whole canvas of the image).
    pub background: Option<Color>,
    /// The root's `viewBox` has a zero width or height: nothing renders.
    pub zero_viewbox: bool,
    /// `transform()` of an `svgView()` fragment, applied inside the root's
    /// viewBox transform.
    pub view_transform: Option<rabbithole_gfx::Matrix>,
    pub context_paint: bool,
    pub has_markers: bool,
}

const MAX_DEPTH: usize = 64;

struct Builder<'a> {
    doc: &'a Document,
    styles: Option<&'a rabbithole_style::StyledTree>,
    style_of: &'a dyn Fn(NodeId, &str) -> Option<String>,
    resources: Option<&'a dyn crate::FilterResources>,
    rules: Vec<&'a StyleRule>,
    nodes: Vec<Node>,
    ids: HashMap<String, usize>,
    /// DOM node → tree node (so `use` can reference anything built).
    built: HashMap<NodeId, usize>,
    paths: Vec<usize>,
    viewport: (f32, f32),
    filters: HashMap<String, std::sync::Arc<crate::filter::FilterDef>>,
    outside_uses: Vec<String>,
}

/// Only path nodes need this temporary. Keep the final segments in
/// Kind::Shape and avoid storing the input string on every SVG node.
enum StyledPath {
    Attribute,
    Inherit,
    Data(Vec<PathSeg>),
}

impl StyledPath {
    fn apply(&mut self, value: &str) {
        let value = value.trim();
        if value.eq_ignore_ascii_case("inherit") {
            *self = Self::Inherit;
        } else if value.eq_ignore_ascii_case("initial") || value.eq_ignore_ascii_case("unset") {
            *self = Self::Data(Vec::new());
        } else if let Some(data) = rabbithole_style::cascade::svg_path_string(&rabbithole_css::Tokenizer::tokenize(value)) {
            if data.is_empty() {
                *self = Self::Data(Vec::new());
            } else if let Some(segments) = rabbithole_gfx::path::parse_css_path(data) {
                *self = Self::Data(segments);
            }
        }
    }
}

/// The same user-space dimensions drive SVG geometry and CSSOM.
#[derive(Clone, Copy)]
struct Viewport {
    width: Option<Length>,
    height: Option<Length>,
    viewbox: Option<ViewBox>,
}

impl Viewport {
    fn read(doc: &Document, n: NodeId) -> Self {
        Self {
            width: doc.attr(n, "width").and_then(parse_length),
            height: doc.attr(n, "height").and_then(parse_length),
            viewbox: attr_ci(doc, n, "viewbox").and_then(parse_viewbox),
        }
    }

    fn intrinsic(self) -> (Option<f32>, Option<f32>) {
        let px = |l| match l { Some(Length::Px(v)) if v > 0.0 => Some(v), _ => None };
        (px(self.width), px(self.height))
    }

    // A disabled viewport supplies no intrinsic ratio. Continue building
    // its descendants, which may be referenced independently by id.
    fn nonempty_viewbox(self) -> Option<ViewBox> {
        self.viewbox.filter(|v| !v.is_empty())
    }

    fn root(self, layout: Option<(f32, f32)>) -> (f32, f32) {
        // With both intrinsic dimensions an image synthesizes a viewBox.
        let (w, h) = self.intrinsic();
        self.nonempty_viewbox().map(|v| (v.w, v.h)).or(w.zip(h)).or(layout)
            .unwrap_or((w.unwrap_or(300.0), h.unwrap_or(150.0)))
    }

    fn nested(self, parent: (f32, f32)) -> ((f32, f32), (f32, f32)) {
        let w = self.width.map_or(parent.0, |l| l.resolve(parent.0));
        let h = self.height.map_or(parent.1, |l| l.resolve(parent.1));
        ((w, h), self.nonempty_viewbox().map_or((w, h), |v| (v.w, v.h)))
    }
}

/// Nearest viewport in user units for an SVG descendant. Only the outer
/// SVG owns a layout box. Nested viewports can depend on its dimensions.
pub fn element_viewport(doc: &Document, node: NodeId, layout: impl Fn(NodeId) -> Option<(f32, f32)>) -> Option<(f32, f32)> {
    let mut ancestors: Vec<Viewport> = Vec::new();
    let mut current = node;
    for _ in 0..MAX_DEPTH {
        current = doc.parent(current)?;
        let el = doc.element(current)?;
        if el.ns != rabbithole_dom::Namespace::Svg { return None; }
        if el.tag != "svg" { continue; }
        let view = Viewport::read(doc, current);
        if let Some(size) = layout(current) {
            let mut size = view.root(Some(size));
            for nested in ancestors.iter().rev() {
                size = nested.nested(size).1;
            }
            return Some(size);
        }
        ancestors.push(view);
    }
    None
}

/// Build the tree for the `<svg>` element `root`.
pub fn build(doc: &Document, root: NodeId, style_of: &dyn Fn(NodeId, &str) -> Option<String>) -> Option<Built> {
    build_in(doc, root, None, style_of, None, None)
}

/// `viewport`: the size the root viewport takes (an image's concrete
/// size), resolving percentages when there is no `viewBox`.
pub fn build_in(doc: &Document, root: NodeId, styles: Option<&rabbithole_style::StyledTree>, style_of: &dyn Fn(NodeId, &str) -> Option<String>, viewport: Option<(f32, f32)>, resources: Option<&dyn crate::FilterResources>) -> Option<Built> {
    if !doc.is_element(root, "svg") {
        return None;
    }
    // Internal stylesheets inside the SVG.
    let mut sheets = Vec::new();
    for n in doc.descendants(root) {
        if doc.is_element(n, "style") {
            sheets.push(rabbithole_css::parse_stylesheet(&doc.text_content(n)));
        }
    }
    let env = MediaEnv { width: 1000.0, height: 1000.0, screen: true, scripting: true };
    let mut rules = Vec::new();
    for s in &sheets {
        s.active_rules(&env, &mut rules);
    }

    let view = Viewport::read(doc, root);
    let (width, height) = view.intrinsic();
    let viewbox = view.nonempty_viewbox();
    let zero_viewbox = view.viewbox.is_some_and(ViewBox::is_empty);
    let zero = |l| matches!(l, Some(Length::Px(v)) if v == 0.0);
    let zero_size = (zero(view.width), zero(view.height));
    let par = parse_aspect_ratio(attr_ci(doc, root, "preserveaspectratio"));
    let (vw, vh) = view.root(viewport);

    let mut b = Builder { doc, styles, style_of, resources, rules, nodes: Vec::new(), ids: HashMap::new(), built: HashMap::new(), paths: Vec::new(), viewport: (vw, vh), filters: HashMap::new(), outside_uses: Vec::new() };
    let root_idx = b.build_node(root, 0, true, TextFlow::default())?;
    b.resolve_filters();
    b.resolve_gradients();
    b.resolve_patterns();
    let overflow_visible = b.nodes[root_idx].spec.overflow_visible.unwrap_or(false);
    let contextual = |spec: &Specified| {
        use crate::style::PaintSpec::{ContextFill, ContextStroke};
        matches!(spec.fill, Some(ContextFill | ContextStroke)) || matches!(spec.stroke, Some(ContextFill | ContextStroke))
    };
    let context_paint = b.nodes.iter().any(|node| contextual(&node.spec)
        || matches!(&node.kind, Kind::Text(t) if t.chunks.iter().any(|c| contextual(&c.spec))));
    let mut built = Built { outside_uses: b.outside_uses, context_paint, has_markers: false, nodes: b.nodes, root: root_idx, ids: b.ids, width, height, viewbox, par, overflow_visible, filters: b.filters, background: None, zero_viewbox, zero_size, view_transform: None };
    if !b.paths.is_empty() {
        // A shape's own box is independent of text. Resolve its transform
        // before measuring the text path, so enclosing groups and text
        // transforms also see the placed text in their reference boxes.
        for node in &mut built.nodes {
            if let Kind::Shape { path, .. } = &node.kind {
                if node.xform.is_some() {
                    node.bbox = path_bbox(path);
                    node.resolve_transform();
                }
            }
        }
        built.resolve_text_paths(doc, &b.paths);
    }
    compute_bboxes(&mut built);
    if built.nodes.iter().any(|n| n.xform.is_some()) {
        for node in &mut built.nodes { node.resolve_transform(); }
        // Ancestors' boxes include the transformed children.
        compute_bboxes(&mut built);
    }
    built.resolve_markers(doc, &b.built);
    Some(built)
}

impl Node {
    fn resolve_transform(&mut self) {
        let Some(x) = self.xform.take() else { return };
        // A non-scaling stroke has no fixed size in user space.
        let stroked = matches!(self.spec.stroke, Some(ref p) if *p != crate::style::PaintSpec::None)
            && self.spec.non_scaling_stroke != Some(true);
        let half = match self.spec.stroke_width {
            Some(width) if stroked => width.resolve_or_zero(x.view.0.hypot(x.view.1) / std::f32::consts::SQRT_2).max(0.0) / 2.0,
            None if stroked => 0.5,
            _ => 0.0,
        };
        self.transform = crate::units::css_transform(&x, self.transform, self.bbox, half);
    }
}

impl Built {
    /// Marker contents inherit the definition's actual ancestors, never
    /// the element referencing the marker. Resolve those properties once.
    fn resolve_markers(&mut self, doc: &Document, built: &HashMap<NodeId, usize>) {
        let mut chain = Vec::new();
        for &idx in self.ids.values() {
            let Kind::Marker(marker) = &self.nodes[idx].kind else { continue };
            let (w, h) = marker.size();
            let diag = ((w * w + h * h) / 2.0).sqrt();
            chain.clear();
            let mut dom = self.nodes[idx].dom;
            while let Some(n) = dom {
                let Some(&node) = built.get(&n) else { break };
                chain.push(node);
                dom = doc.parent(n);
            }
            let mut props = crate::style::Props::default();
            for node in chain.iter().rev() {
                props = props.inherit(&self.nodes[*node].spec, diag);
            }
            // Clipping a fill already inside the viewport would apply
            // edge coverage twice where it meets the clip boundary.
            let view = marker.viewbox.map_or(crate::units::translate(marker.viewport.x, marker.viewport.y),
                |vb| crate::units::viewbox_transform(vb, marker.viewport, marker.par));
            let bounds = marker.viewport;
            let visible = self.nodes[idx].spec.overflow_visible.unwrap_or(false);
            let mut extent = Some(bounds);
            let mut clip = false;
            for &i in &self.nodes[idx].children {
                let child = &self.nodes[i];
                let Some(bbox) = child.bbox else { clip = true; continue };
                let p = props.inherit(&child.spec, diag);
                let stroked = p.stroke != crate::style::PaintSpec::None;
                let pad = if stroked { p.stroke_width * p.stroke_miterlimit.max(1.0) / 2.0 } else { 0.0 };
                let b = transform_rect_bounds(&multiply(&view, &child.transform), bbox.inset(-pad, -pad, -pad, -pad));
                if visible {
                    extent = union(extent, Some(b));
                } else if !matches!(child.kind, Kind::Shape { .. }) || p.markers.is_some() || child.spec.filter.is_some()
                    || b.x < bounds.x || b.y < bounds.y || b.right() > bounds.right() || b.bottom() > bounds.bottom()
                {
                    clip = true;
                    break;
                }
            }
            if let Kind::Marker(marker) = &mut self.nodes[idx].kind {
                self.has_markers = true;
                marker.props = props;
                marker.clip = (clip && !visible).then(|| rabbithole_gfx::path::rect_path(bounds));
                let b = extent.unwrap_or(bounds);
                marker.radius = b.x.abs().max(b.right().abs()).hypot(b.y.abs().max(b.bottom().abs()));
            }
        }
    }
}

impl<'a> Builder<'a> {
    /// Attribute lookup ignoring ASCII case: the HTML parser gives SVG
    /// attributes their camelCase names (`viewBox`), scripts may not.
    fn attr(&self, n: NodeId, name: &str) -> Option<&'a str> {
        attr_ci(self.doc, n, name)
    }

    /// Resolve percentages only after entering the appropriate viewport.
    /// A CSS auto suppresses the attribute. An invalid radius is omitted.
    fn geo(&self, n: NodeId, name: &str, reference: f32) -> Option<f32> {
        let radius = matches!(name, "r" | "rx" | "ry");
        if let Some(style) = self.styles.and_then(|styles| styles.get(n)) {
            if let Some(length) = style.svg_length(name) {
                let v = style.resolve_svg_length(length, Some(reference))?;
                return Some(if radius { v.max(0.0) } else { v });
            }
        } else if let Some(value) = (self.style_of)(n, name) {
            let v = crate::units::css_len(&value, reference)?;
            return Some(if radius { v.max(0.0) } else { v });
        }
        let v = parse_length(self.attr(n, name)?)?.resolve(reference);
        (!radius || v >= 0.0).then_some(v)
    }

    fn size(&self, n: NodeId, name: &str, reference: f32, default: f32) -> f32 {
        self.geo(n, name, reference).unwrap_or(default).max(0.0)
    }

    fn href(&self, n: NodeId) -> Option<String> {
        self.attr(n, "href")
            .or_else(|| self.attr(n, "xlink:href"))
            .map(|h| h.trim().to_string())
    }

    fn reference_id(&self, n: NodeId) -> Option<String> {
        let href = self.href(n)?;
        Some(match href.strip_prefix('#') {
            Some(id) => crate::percent_decode(id).into_owned(),
            None => href,
        })
    }

    /// Collect the specified presentation properties of an element.
    fn specified(&self, n: NodeId) -> Specified {
        self.specified_values(n, None, None, None)
    }

    fn specified_values(
        &self, n: NodeId, mut path: Option<&mut StyledPath>, mut server_transform: Option<&mut Option<Matrix>>,
        mut flow: Option<&mut TextFlow>,
    ) -> Specified {
        let mut spec = Specified::default();
        // 1. presentation attributes
        if let Some(el) = self.doc.element(n) {
            let mut white_space = None;
            for (k, v) in &el.attrs {
                if matches!(k.as_str(), "xml:space" | "writing-mode" | "text-orientation") {
                    if let Some(flow) = flow.as_deref_mut() { flow.apply(k, v); }
                } else if k == "white-space" {
                    white_space = Some(v);
                } else if k.eq_ignore_ascii_case("pathLength") {
                    spec.path_length = parse_number(v).filter(|n| *n >= 0.0);
                } else if !matches!(k.as_str(), "path-length" | "d" | "fill-color" | "stroke-color") && PRESENTATION_ATTRS.contains(&k.as_str()) {
                    spec.apply(k, v);
                }
            }
            if let (Some(flow), Some(ws)) = (flow.as_deref_mut(), white_space) {
                flow.apply("white-space", ws);
            }
        }
        // The page cascade already validated the winning path, including
        // substitutions and animations. Avoid serializing and tokenizing it.
        if path.is_some() {
            if let Some((_, tokens)) = self.styles.and_then(|styles| styles.get(n))
                .and_then(|s| s.svg_props.iter().find(|(k, _)| k == "d"))
            {
                let d = rabbithole_style::cascade::svg_path_string(tokens).unwrap_or("");
                if let Some(path) = path.take() { *path = StyledPath::Data(parse_svg_path(d)); }
            }
        }
        let is_path = path.is_some();
        let mut apply = |name: &str, value: &str| {
            if let Some(flow) = flow.as_deref_mut() { flow.apply(name, value); }
            if name == "d" {
                if let Some(path) = path.as_deref_mut() { path.apply(value); }
            } else if name == "transform" {
                // Standalone images have no page cascade. An invalid
                // declaration must leave the preceding value untouched.
                if let Some(transform) = server_transform.as_deref_mut() {
                    let view = Rect::new(0.0, 0.0, self.viewport.0, self.viewport.1);
                    if matches!(value.trim().to_ascii_lowercase().as_str(), "none" | "initial" | "unset") {
                        *transform = Some(IDENTITY);
                    } else if let Some(m) = crate::units::parse_css_transform(value, view) {
                        *transform = Some(m);
                    }
                }
            } else {
                spec.apply(name, value);
            }
        };
        // 2. internal stylesheets, by specificity then order
        let mut matched: Vec<(Specificity, usize, &StyleRule)> = Vec::new();
        for (order, rule) in self.rules.iter().enumerate() {
            let mut best: Option<Specificity> = None;
            for sel in rule.selectors.iter() {
                if sel.pseudo_element.is_some() {
                    continue;
                }
                if matches(sel, self.doc, n) {
                    let s = sel.specificity();
                    if best.map(|b| s > b).unwrap_or(true) {
                        best = Some(s);
                    }
                }
            }
            if let Some(s) = best {
                matched.push((s, order, rule));
            }
        }
        matched.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
        let mut important: Vec<(&str, String)> = Vec::new();
        for (_, _, rule) in &matched {
            for d in rule.declarations.iter() {
                if d.name == "d" && !is_path { continue; }
                let v = tokens_to_string(&d.value);
                if d.important {
                    important.push((d.name.as_str(), v));
                } else {
                    apply(&d.name, &v);
                }
            }
        }
        // 3. page CSS
        // (Bit i: PRESENTATION_ATTRS[i] came from the page.)
        let mut from_page = 0u64;
        for (i, prop) in PRESENTATION_ATTRS.iter().enumerate() {
            if *prop == "d" && !is_path { continue; }
            if let Some(v) = (self.style_of)(n, prop) {
                apply(prop, &v);
                from_page |= 1 << i;
            }
        }
        // 4. inline style attribute (which the page's values, animated
        // ones included, already account for)
        if let Some(style) = self.attr(n, "style") {
            for d in rabbithole_css::parse_declaration_list(style) {
                let page = PRESENTATION_ATTRS.iter().position(|p| *p == d.name).is_some_and(|i| from_page & (1 << i) != 0);
                let shorthand = d.name == "marker" && PRESENTATION_ATTRS.iter().enumerate()
                    .any(|(i, name)| name.starts_with("marker-") && from_page & (1 << i) != 0);
                // A later fill or stroke can reset its longhand even
                // though the longhand no longer has a separate entry.
                let reset = rabbithole_style::cascade::svg_paint_for_color(&d.name).is_some_and(|paint|
                    PRESENTATION_ATTRS.iter().position(|p| *p == paint).is_some_and(|i| from_page & (1 << i) != 0));
                if !page && !shorthand && !reset {
                    apply(&d.name, &tokens_to_string(&d.value));
                }
            }
        }
        for (k, v) in important {
            apply(k, &v);
        }
        // A page may set the transform outside this SVG or through
        // variables. Preserve explicit resets inside transformed text.
        if let Some(style) = self.styles.and_then(|tree| tree.get(n)) {
            if let Some(flow) = flow { flow.apply_page(style); }
            let value = (style.text_transform, style.text_transform_extra);
            if value != (rabbithole_style::TextTransform::None, 0) || spec.text_transform.is_some()
                || self.doc.parent(n).and_then(|p| self.styles?.get(p))
                    .is_some_and(|p| value != (p.text_transform, p.text_transform_extra))
            {
                spec.text_transform = Some(value);
            }
            spec.lang = Some(style.lang);
        } else {
            spec.lang = self.attr(n, "lang").or_else(|| self.attr(n, "xml:lang"))
                .map(rabbithole_style::cascade::lang_code);
        }
        spec
    }

    fn push(&mut self, dom: NodeId, node: Node) -> usize {
        let idx = self.nodes.len();
        if let Some(id) = &node.id {
            self.ids.entry(id.clone()).or_insert(idx);
        }
        self.nodes.push(node);
        self.built.insert(dom, idx);
        idx
    }

    fn element_children(&self, n: NodeId) -> Vec<NodeId> {
        self.doc.child_elements(n).collect()
    }

    fn build_children(&mut self, n: NodeId, depth: usize, flow: TextFlow) -> Vec<usize> {
        let mut out = Vec::new();
        for c in self.element_children(n) {
            if let Some(i) = self.build_node(c, depth + 1, false, flow) {
                out.push(i);
            }
        }
        out
    }

    /// Build one element (and its subtree). Returns None for elements we
    /// skip entirely.
    fn build_node(&mut self, n: NodeId, depth: usize, is_root: bool, mut flow: TextFlow) -> Option<usize> {
        if depth > MAX_DEPTH {
            return None;
        }
        if !is_root && !conditions_pass(self.doc, n) {
            return None;
        }
        if let Some(&idx) = self.built.get(&n) {
            return Some(idx);
        }
        // SVG element names are matched lower-cased (`linearGradient`).
        let tag = self.doc.tag(n)?.to_ascii_lowercase();
        let mut data = StyledPath::Attribute;
        let server_attr = match tag.as_str() {
            "lineargradient" | "radialgradient" => Some("gradienttransform"),
            "pattern" => Some("patterntransform"),
            _ => None,
        };
        let mut server_transform = server_attr.and_then(|name| self.attr(n, name)).and_then(crate::units::parse_transform_strict);
        let spec = self.specified_values(n, (tag == "path").then_some(&mut data),
            (server_attr.is_some() && self.styles.is_none()).then_some(&mut server_transform), Some(&mut flow));
        let transform = self.attr(n, "transform").map(parse_transform).unwrap_or(IDENTITY);
        let id = self.attr(n, "id").map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let (vw, vh) = self.viewport;
        let diag = ((vw * vw + vh * vh) / 2.0).sqrt();
        let xform = if is_root {
            None
        } else {
            let css = (self.style_of)(n, "transform");
            let origin = (self.style_of)(n, "transform-origin").or_else(|| self.attr(n, "transform-origin").map(str::to_string));
            let tbox = (self.style_of)(n, "transform-box");
            let x = XformSpec { css, origin, tbox, view: (vw, vh) };
            if server_attr.is_some() {
                // Resolve on the paint server before walking its href chain.
                // Its transform acts on the paint, not on the definition node.
                if x.css.is_some() || (x.origin.is_some() && server_transform.is_some()) {
                    server_transform = Some(crate::units::css_transform(&x, server_transform.unwrap_or(IDENTITY), None, 0.0));
                }
                None
            } else {
                (x.css.is_some() || x.origin.is_some()).then(|| Box::new(x))
            }
        };
        let mk = |kind: Kind, children: Vec<usize>| Node { kind, spec: spec.clone(), transform, children, id: id.clone(), bbox: None, xform: xform.clone(), dom: Some(n) };

        let node = match tag.as_str() {
            "svg" => {
                if is_root {
                    let children = self.build_children(n, depth, flow);
                    mk(Kind::Root, children)
                } else {
                    let x = self.geo(n, "x", vw).unwrap_or(0.0);
                    let y = self.geo(n, "y", vh).unwrap_or(0.0);
                    let view = Viewport::read(self.doc, n);
                    let viewbox = view.viewbox;
                    let par = parse_aspect_ratio(self.attr(n, "preserveaspectratio"));
                    let saved = self.viewport;
                    let ((w, h), child_view) = view.nested(saved);
                    self.viewport = child_view;
                    let children = self.build_children(n, depth, flow);
                    self.viewport = saved;
                    let overflow_visible = spec.overflow_visible.unwrap_or(false);
                    mk(Kind::Svg { rect: Rect::new(x, y, w.max(0.0), h.max(0.0)), viewbox, par, overflow_visible }, children)
                }
            }
            "g" | "a" => {
                let children = self.build_children(n, depth, flow);
                mk(Kind::Group, children)
            }
            "switch" => {
                // First renderable child wins.
                let mut children = Vec::new();
                for c in self.element_children(n) {
                    if let Some(i) = self.build_node(c, depth + 1, false, flow) {
                        children.push(i);
                        break;
                    }
                }
                mk(Kind::Group, children)
            }
            "defs" => {
                let children = self.build_children(n, depth, flow);
                mk(Kind::Defs, children)
            }
            "marker" => {
                let marker = crate::marker::Marker::parse(|name| self.attr(n, name), self.viewport)?;
                let saved = self.viewport;
                self.viewport = marker.size();
                let children = self.build_children(n, depth, flow);
                self.viewport = saved;
                mk(Kind::Marker(Box::new(marker)), children)
            }
            "symbol" => {
                let viewbox = self.attr(n, "viewbox").and_then(parse_viewbox);
                let par = parse_aspect_ratio(self.attr(n, "preserveaspectratio"));
                let width = self.attr(n, "width").and_then(parse_length).map(|l| l.resolve(vw));
                let height = self.attr(n, "height").and_then(parse_length).map(|l| l.resolve(vh));
                let saved = self.viewport;
                if let Some(v) = viewbox.filter(|v| !v.is_empty()) {
                    self.viewport = (v.w, v.h);
                }
                let children = self.build_children(n, depth, flow);
                self.viewport = saved;
                let overflow_visible = spec.overflow_visible.unwrap_or(false);
                mk(Kind::Symbol { viewbox, par, width, height, overflow_visible }, children)
            }
            "use" => {
                let mut href = self.reference_id(n)?;
                if href.is_empty() {
                    return None;
                }
                // `file.svg#id`: an element of another document (a sprite
                // of icons), unless the address is this document's own.
                let mut sheet = None;
                if let Some((url, resources)) = self.href(n).filter(|h| !h.starts_with('#') && h.contains('#')).zip(self.resources) {
                    match resources.local_filter_id(&url) {
                        Some(id) => href = crate::percent_decode(&id).into_owned(),
                        None => {
                            sheet = Some(resources.used_document(&url)?);
                            href = crate::percent_decode(url.split_once('#').map_or("", |(_, id)| id)).into_owned();
                        }
                    }
                }
                let x = self.geo(n, "x", vw).unwrap_or(0.0);
                let y = self.geo(n, "y", vh).unwrap_or(0.0);
                let width = self.attr(n, "width").and_then(parse_length).map(|l| l.resolve(vw));
                let height = self.attr(n, "height").and_then(parse_length).map(|l| l.resolve(vh));
                // Make sure the referenced element exists in the tree even
                // when it lives outside this <svg> (sprite sheets).
                if sheet.is_none() && !self.ids.contains_key(&href) {
                    if !self.outside_uses.contains(&href) {
                        self.outside_uses.push(href.clone());
                    }
                    if let Some(target) = self.doc.element_by_id(&href) {
                        if !self.doc.descendants(target).any(|d| d == n) {
                            let _ = self.build_node(target, depth + 1, false, flow);
                        }
                    }
                }
                mk(Kind::Use { href, x, y, width, height, sheet }, Vec::new())
            }
            "path" => {
                // Standalone SVG has no page cascade to resolve explicit
                // inheritance. The raw attribute accepts a valid prefix.
                let mut source = n;
                while matches!(data, StyledPath::Inherit) {
                    source = self.doc.parent(source)?;
                    data = StyledPath::Attribute;
                    self.specified_values(source, Some(&mut data), None, None);
                }
                let path = match data {
                    StyledPath::Data(path) => path,
                    StyledPath::Attribute if self.doc.tag(source).is_some_and(|tag| tag.eq_ignore_ascii_case("path")) => parse_svg_path(self.attr(source, "d")?),
                    _ => return None,
                };
                if path.is_empty() {
                    return None;
                }
                mk(Kind::Shape { path, markable: true }, Vec::new())
            }
            "rect" => {
                let x = self.geo(n, "x", vw).unwrap_or(0.0);
                let y = self.geo(n, "y", vh).unwrap_or(0.0);
                let w = self.size(n, "width", vw, 0.0);
                let h = self.size(n, "height", vh, 0.0);
                if w <= 0.0 || h <= 0.0 {
                    return None;
                }
                let rx_attr = self.geo(n, "rx", vw);
                let ry_attr = self.geo(n, "ry", vh);
                let rx = rx_attr.or(ry_attr).unwrap_or(0.0).clamp(0.0, w / 2.0);
                let ry = ry_attr.or(rx_attr).unwrap_or(0.0).clamp(0.0, h / 2.0);
                let path = rect_path(Rect::new(x, y, w, h), rx, ry);
                mk(Kind::Shape { path, markable: false }, Vec::new())
            }
            "circle" => {
                let cx = self.geo(n, "cx", vw).unwrap_or(0.0);
                let cy = self.geo(n, "cy", vh).unwrap_or(0.0);
                let r = self.geo(n, "r", diag).unwrap_or(0.0);
                if r <= 0.0 {
                    return None;
                }
                mk(Kind::Shape { path: ellipse(cx, cy, r, r), markable: false }, Vec::new())
            }
            "ellipse" => {
                let cx = self.geo(n, "cx", vw).unwrap_or(0.0);
                let cy = self.geo(n, "cy", vh).unwrap_or(0.0);
                let rx_attr = self.geo(n, "rx", vw);
                let ry_attr = self.geo(n, "ry", vh);
                let rx = rx_attr.or(ry_attr).unwrap_or(0.0);
                let ry = ry_attr.or(rx_attr).unwrap_or(0.0);
                if rx <= 0.0 || ry <= 0.0 {
                    return None;
                }
                mk(Kind::Shape { path: ellipse(cx, cy, rx, ry), markable: false }, Vec::new())
            }
            "line" => {
                let x1 = length_or(self.attr(n, "x1"), vw, 0.0);
                let y1 = length_or(self.attr(n, "y1"), vh, 0.0);
                let x2 = length_or(self.attr(n, "x2"), vw, 0.0);
                let y2 = length_or(self.attr(n, "y2"), vh, 0.0);
                let path = vec![PathSeg::MoveTo(Point { x: x1, y: y1 }), PathSeg::LineTo(Point { x: x2, y: y2 })];
                // Lines have no interior, but their fill can still be
                // referenced by a marker through context-fill.
                mk(Kind::Shape { path, markable: true }, Vec::new())
            }
            "polyline" | "polygon" => {
                let pts = crate::style::parse_points(self.attr(n, "points").unwrap_or(""));
                if pts.len() < 2 {
                    return None;
                }
                let mut path = Vec::with_capacity(pts.len() + 1);
                for (i, (x, y)) in pts.iter().enumerate() {
                    let p = Point { x: *x, y: *y };
                    path.push(if i == 0 { PathSeg::MoveTo(p) } else { PathSeg::LineTo(p) });
                }
                if tag == "polygon" {
                    path.push(PathSeg::Close);
                }
                mk(Kind::Shape { path, markable: true }, Vec::new())
            }
            "text" => {
                let text = self.build_text(n, flow);
                if !text.paths.is_empty() { self.paths.push(self.nodes.len()); }
                mk(Kind::Text(text), Vec::new())
            }
            "image" => {
                let href = self.href(n)?;
                let x = self.geo(n, "x", vw).unwrap_or(0.0);
                let y = self.geo(n, "y", vh).unwrap_or(0.0);
                let width = self.geo(n, "width", vw);
                let height = self.geo(n, "height", vh);
                let (image, (w, h)) = decode_data_image(&href, width, height)?;
                let par = parse_aspect_ratio(self.attr(n, "preserveaspectratio"));
                mk(Kind::Image { image, rect: Rect::new(x, y, w.max(0.0), h.max(0.0)), par }, Vec::new())
            }
            "lineargradient" | "radialgradient" => {
                let linear = tag == "lineargradient";
                let g = self.build_gradient(n, linear, server_transform);
                mk(Kind::Gradient(g), Vec::new())
            }
            "clippath" => {
                let units_bbox = self.attr(n, "clippathunits").map(|u| u.eq_ignore_ascii_case("objectBoundingBox")).unwrap_or(false);
                let children = self.build_children(n, depth, flow);
                mk(Kind::ClipPath { units_bbox }, children)
            }
            "mask" => {
                let units_bbox = !self.attr(n, "maskunits").is_some_and(|u| u.trim().eq_ignore_ascii_case("userSpaceOnUse"));
                let content_bbox = self.attr(n, "maskcontentunits").is_some_and(|u| u.trim().eq_ignore_ascii_case("objectBoundingBox"));
                let l = |name: &str| self.attr(n, name).and_then(parse_length);
                let (x, y, width, height) = (l("x"), l("y"), l("width"), l("height"));
                let children = self.build_children(n, depth, flow);
                mk(Kind::Mask { units_bbox, content_bbox, x, y, width, height }, children)
            }
            "pattern" => {
                let l = |name: &str| self.attr(n, name).and_then(parse_length);
                let pat = Pattern {
                    x: l("x"),
                    y: l("y"),
                    width: l("width"),
                    height: l("height"),
                    units_bbox: self.attr(n, "patternunits").map(|u| !u.eq_ignore_ascii_case("userSpaceOnUse")),
                    content_bbox: self.attr(n, "patterncontentunits").map(|u| u.eq_ignore_ascii_case("objectBoundingBox")),
                    transform: server_transform,
                    viewbox: self.attr(n, "viewbox").and_then(parse_viewbox),
                    par: self.attr(n, "preserveaspectratio").map(|p| parse_aspect_ratio(Some(p))),
                    href: self.reference_id(n),
                };
                let children = self.build_children(n, depth, flow);
                mk(Kind::Pattern(pat), children)
            }
            "filter" => {
                if let Some(id) = &id {
                    if !self.filters.contains_key(id) {
                        let f = self.build_filter(n);
                        self.filters.insert(id.clone(), std::sync::Arc::new(f));
                    }
                }
                return None;
            }
            // Never rendered / unsupported.
            "title" | "desc" | "metadata" | "style" | "script" | "foreignobject"
            | "font" | "font-face" | "animate" | "animatetransform" | "animatemotion" | "set" | "view" | "cursor" => {
                return None;
            }
            _ => return None,
        };
        Some(self.push(n, node))
    }

    fn build_filter(&self, n: NodeId) -> crate::filter::FilterDef {
        let attr = |x: NodeId, name: &str| self.attr(x, name).map(str::to_string);
        let spec = |x: NodeId| self.specified(x);
        crate::filter::build_filter(self.doc, n, &attr, &spec, &decode_data_url, self.resources)
    }

    /// Build the `<filter>` elements referenced from outside this `<svg>`.
    fn resolve_filters(&mut self) {
        let mut wanted: Vec<rabbithole_style::ImageUrl> = Vec::new();
        for node in &self.nodes {
            for it in node.spec.filter.iter().flatten() {
                if let crate::filter::FilterItem::Url(id) = it {
                    if !self.filters.contains_key(id.key()) && !wanted.contains(id) {
                        wanted.push(id.clone());
                    }
                }
            }
        }
        for id in wanted {
            if id.starts_with("data:") {
                if let Some((def, _)) = crate::SvgTree::data_filter(&id, self.resources) {
                    self.filters.insert(id.key().clone(), def);
                }
                continue;
            }
            let local = if id.contains('#') {
                let Some(resources) = self.resources else { continue };
                if let Some((filter, _)) = resources.filter(&id) {
                    self.filters.insert(id.key().clone(), filter);
                    continue;
                }
                let Some(local) = resources.local_filter_id(&id) else { continue };
                local
            } else {
                id.to_string()
            };
            let Some(el) = self.doc.element_by_id(&local) else { continue };
            if self.doc.tag(el).is_some_and(|t| t.eq_ignore_ascii_case("filter")) {
                let f = self.build_filter(el);
                self.filters.insert(id.key().clone(), std::sync::Arc::new(f));
            }
        }
    }

    fn build_gradient(&mut self, n: NodeId, linear: bool, transform: Option<Matrix>) -> Gradient {
        let (vw, vh) = self.viewport;
        let mut g = Gradient { linear, transform, ..Default::default() };
        let l = |name: &str| self.attr(n, name).and_then(parse_length);
        g.x1 = l("x1");
        g.y1 = l("y1");
        g.x2 = l("x2");
        g.y2 = l("y2");
        g.cx = l("cx");
        g.cy = l("cy");
        g.r = l("r");
        g.fr = l("fr").filter(|radius| matches!(radius, Length::Px(v) | Length::Percent(v) if *v >= 0.0));
        g.fx = l("fx");
        g.fy = l("fy");
        let _ = (vw, vh);
        g.units_bbox = self.attr(n, "gradientunits").map(|u| !u.eq_ignore_ascii_case("userSpaceOnUse"));
        g.spread = self.attr(n, "spreadmethod").map(|s| match s.to_ascii_lowercase().as_str() {
            "reflect" => Spread::Reflect,
            "repeat" => Spread::Repeat,
            _ => Spread::Pad,
        });
        g.href = self.reference_id(n).map(String::into_boxed_str);
        // Stops
        let mut last_offset = 0.0f32;
        for c in self.element_children(n) {
            if !self.doc.is_element(c, "stop") {
                continue;
            }
            let spec = self.specified(c);
            let offset_raw = self.attr(c, "offset").unwrap_or("0").trim();
            let mut offset = if let Some(p) = offset_raw.strip_suffix('%') {
                parse_number(p).unwrap_or(0.0) / 100.0
            } else {
                parse_number(offset_raw).unwrap_or(0.0)
            };
            offset = offset.clamp(0.0, 1.0).max(last_offset);
            last_offset = offset;
            let mut color = match spec.stop_color {
                Some(crate::color::ColorSpec::Color(c)) => c,
                Some(crate::color::ColorSpec::CurrentColor) => spec.color.unwrap_or(Color::BLACK),
                None => Color::BLACK,
            };
            if let Some(o) = spec.stop_opacity {
                color = color.scale_alpha(o);
            }
            g.stops.push(ColorStop { offset, color });
        }
        g
    }

    /// Fill in pattern attributes and content inherited through `href`.
    fn resolve_patterns(&mut self) {
        for i in 0..self.nodes.len() {
            let Kind::Pattern(_) = &self.nodes[i].kind else { continue };
            let mut cur = i;
            for _ in 0..16 {
                let Kind::Pattern(p) = &self.nodes[cur].kind else { break };
                let Some(&next) = p.href.as_ref().and_then(|h| self.ids.get(h)) else { break };
                if next == i || next == cur {
                    break;
                }
                let Kind::Pattern(parent) = self.nodes[next].kind.clone() else { break };
                let parent_children = self.nodes[next].children.clone();
                if self.nodes[i].children.is_empty() {
                    self.nodes[i].children = parent_children;
                }
                if let Kind::Pattern(g) = &mut self.nodes[i].kind {
                    g.x = g.x.or(parent.x);
                    g.y = g.y.or(parent.y);
                    g.width = g.width.or(parent.width);
                    g.height = g.height.or(parent.height);
                    g.units_bbox = g.units_bbox.or(parent.units_bbox);
                    g.content_bbox = g.content_bbox.or(parent.content_bbox);
                    g.transform = g.transform.or(parent.transform);
                    g.viewbox = g.viewbox.or(parent.viewbox);
                    g.par = g.par.or(parent.par);
                }
                cur = next;
            }
        }
    }

    /// Fill in gradient attributes/stops inherited through `href`.
    fn resolve_gradients(&mut self) {
        let count = self.nodes.len();
        for i in 0..count {
            let Kind::Gradient(_) = &self.nodes[i].kind else { continue };
            let mut chain: Vec<usize> = Vec::new();
            let mut cur = i;
            let mut guard = 0;
            while let Kind::Gradient(g) = &self.nodes[cur].kind {
                let Some(h) = g.href.as_deref() else { break };
                let Some(&next) = self.ids.get(h) else { break };
                if chain.contains(&next) || next == i || guard > 16 {
                    break;
                }
                chain.push(next);
                cur = next;
                guard += 1;
            }
            if chain.is_empty() {
                continue;
            }
            let parents: Vec<Gradient> = chain
                .iter()
                .filter_map(|&p| match &self.nodes[p].kind {
                    Kind::Gradient(g) => Some(g.clone()),
                    _ => None,
                })
                .collect();
            if let Kind::Gradient(g) = &mut self.nodes[i].kind {
                for p in parents {
                    if g.stops.is_empty() {
                        g.stops = p.stops.clone();
                    }
                    g.units_bbox = g.units_bbox.or(p.units_bbox);
                    g.transform = g.transform.or(p.transform);
                    g.spread = g.spread.or(p.spread);
                    if g.linear == p.linear {
                        g.x1 = g.x1.or(p.x1);
                        g.y1 = g.y1.or(p.y1);
                        g.x2 = g.x2.or(p.x2);
                        g.y2 = g.y2.or(p.y2);
                        g.cx = g.cx.or(p.cx);
                        g.cy = g.cy.or(p.cy);
                        g.r = g.r.or(p.r);
                        g.fr = g.fr.or(p.fr);
                        g.fx = g.fx.or(p.fx);
                        g.fy = g.fy.or(p.fy);
                    }
                }
            }
        }
    }

    /// Flatten `<text>` with its `<tspan>` children into positioned chunks.
    fn build_text(&self, n: NodeId, flow: TextFlow) -> TextNode {
        let (vw, vh) = self.viewport;
        let mut pending = 0;
        let mut positions = Vec::new();
        let mut text = TextNode::default();
        self.collect_text(n, &Specified::default(), true, flow, &mut text, &mut pending, &mut positions, vw, vh, 0);
        // Drop only empty edges. An internal span may have lost its
        // final space at a forced break. Its slot still anchors ranges.
        {
            let chunks = &mut text.chunks;
            // Trailing whitespace can straddle comments and spans.
            for last in chunks.iter_mut().rev() {
                if !last.flow.trims_edges() { break; }
                last.text.truncate(last.text.trim_end_matches(' ').len());
                if !last.text.is_empty() { break; }
            }
            let keep = |c: &Chunk| !c.text.is_empty() || c.x.is_some() || c.y.is_some();
            let shift = usize::from(chunks.first().is_some_and(|c| !keep(c)));
            if shift != 0 { chunks.remove(0); }
            if chunks.last().is_some_and(|c| !keep(c)) { chunks.pop(); }
            text.groups.retain_mut(|g| {
                g.start = g.start.saturating_sub(shift);
                g.end = g.end.saturating_sub(shift).min(chunks.len());
                g.start < g.end
            });
            text.lengths.retain_mut(|group| {
                group.start = group.start.saturating_sub(shift);
                group.end = group.end.saturating_sub(shift).min(chunks.len());
                group.start < group.end
            });
            text.paths.retain_mut(|p| {
                p.start = p.start.saturating_sub(shift);
                p.end = p.end.saturating_sub(shift).min(chunks.len());
                p.start < p.end
            });
            text.position_lists(positions, shift, vw, vh);
        }
        text.orient(flow);
        text
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_text(&self, n: NodeId, inherited: &Specified, is_text_root: bool, mut flow: TextFlow,
        out: &mut TextNode, pending: &mut u32, positions: &mut Vec<Positions<'a>>, vw: f32, vh: f32, depth: usize) {
        if depth > 16 {
            return;
        }
        let own = if is_text_root { Specified::default() } else { self.specified_values(n, None, None, Some(&mut flow)) };
        // A hidden span still advances the pen. A removed one has no
        // characters or positions, even if a descendant is visible.
        if own.display_none { return; }
        // Open before descending so the ranges are ordered outer to inner.
        let group = own.opacity.filter(|&o| o < 1.0).map(|opacity| {
            let i = out.groups.len();
            out.groups.push(crate::text::OpacityGroup { start: out.chunks.len(), end: 0, opacity });
            i
        });
        // Adjacent positioned spans often share all their properties.
        // Keep their source nodes and positions separate for hit testing.
        let merged = merge_specified(inherited, &own);
        let spec = match out.chunks.last() {
            Some(last) if *last.spec == merged => last.spec.clone(),
            _ => std::sync::Arc::new(merged),
        };
        let start = out.chunks.len();
        let (x, y, list) = Positions::first(positions, start, self.attr(n, "x"), self.attr(n, "y"), vw, vh);
        let dx = self.attr(n, "dx").and_then(|v| parse_length(v)).map(|l| l.resolve(vw)).unwrap_or(0.0);
        let dy = self.attr(n, "dy").and_then(|v| parse_length(v)).map(|l| l.resolve(vh)).unwrap_or(0.0);
        let mut first = true;
        for c in self.doc.children(n) {
            match &self.doc.node(c).data {
                NodeData::Text(t) => {
                    flow.split(t, pending, |mut text, breaks| {
                        // Omitted leading space consumes neither a position
                        // nor the first-character offset of an ancestor.
                        if out.chunks.is_empty() && flow.trims_edges() && text.starts_with(' ') {
                            text.remove(0);
                            if text.is_empty() { return; }
                        }
                        if breaks > 0 {
                            // A line can end just outside its last styled span.
                            if let Some(last) = out.chunks.last_mut().filter(|c| c.flow.trims_edges() && c.text.ends_with(' ')) {
                                last.text.pop();
                            }
                        }
                        let (x, y, dx, dy) = if first { (x, y, dx, dy) } else { (None, None, 0.0, 0.0) };
                        first = false;
                        out.chunks.push(Chunk { x, y, dx, dy, text, spec: spec.clone(), dom: n, source: c, flow, breaks });
                    });
                }
                NodeData::Element(el) => {
                    if el.tag == "tspan" || el.tag == "a" || el.tag.eq_ignore_ascii_case("textpath") {
                        let before = out.chunks.len();
                        let paths = out.paths.len();
                        self.collect_text(c, &spec, false, flow, out, pending, positions, vw, vh, depth + 1);
                        if el.tag.eq_ignore_ascii_case("textpath") && out.chunks.len() > before && paths == out.paths.len() {
                            out.paths.push(crate::text_path::TextPath::new(before, out.chunks.len(), c));
                        }
                        if first && out.chunks.len() > before {
                            // Apply the text element's own position to the first chunk.
                            let ch = &mut out.chunks[before];
                            if ch.x.is_none() {
                                ch.x = x;
                            }
                            if ch.y.is_none() {
                                ch.y = y;
                            }
                            ch.dx += dx;
                            ch.dy += dy;
                            first = false;
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(i) = list { positions[i].end = out.chunks.len(); }
        // Descendants are recorded first so an enclosing adjustment sees
        // their resolved lengths. The default spacing mode never scales ink.
        let end = out.chunks.len();
        if end > start {
            let basis = if flow.axis().is_some() { vh } else { vw };
            if let Some(width) = self.attr(n, "textLength").and_then(parse_length)
                .map(|length| length.resolve(basis)).filter(|&w| w.is_finite() && w >= 0.0)
            {
                let spacing = self.attr(n, "lengthAdjust").map(str::trim) != Some("spacingAndGlyphs");
                out.lengths.push(crate::text::TextLength { start, end, width, spacing });
            }
        }
        if let Some(i) = group {
            let end = out.chunks.len();
            if out.groups[i].start == end {
                out.groups.truncate(i);
            } else if out.groups.get(i + 1).is_some_and(|g| g.start == out.groups[i].start && g.end == end) {
                // A sole nested opacity group needs just one saved layer.
                let opacity = out.groups.remove(i).opacity;
                out.groups[i].opacity *= opacity;
            } else {
                out.groups[i].end = end;
            }
        }
    }
}

fn merge_specified(base: &Specified, own: &Specified) -> Specified {
    let mut s = base.clone();
    macro_rules! take {
        ($($f:ident),*) => { $( if own.$f.is_some() { s.$f = own.$f.clone(); } )* };
    }
    take!(
        fill_opacity, fill_rule, clip_rule, stroke_width, stroke_opacity, stroke_linecap, stroke_linejoin,
        stroke_miterlimit, stroke_dasharray, stroke_dashoffset, color, font_size, font_family, font_weight,
        font_italic, text_anchor, text_transform, lang, dominant_baseline, baseline_shift, visibility, paint_order_stroke_first, non_scaling_stroke, clip_path, stop_color,
        stop_opacity, overflow_visible, pointer_events
    );
    if let Some(v) = &own.fill { s.set_paint(true, v, own.fill_color_only); }
    if let Some(v) = &own.stroke { s.set_paint(false, v, own.stroke_color_only); }
    s.display_none = base.display_none || own.display_none;
    s
}

/// Rounded-rect path with elliptical corners (rx, ry).
pub fn rect_path(r: Rect, rx: f32, ry: f32) -> Vec<PathSeg> {
    if rx <= 0.0 || ry <= 0.0 {
        return vec![
            PathSeg::MoveTo(Point { x: r.x, y: r.y }),
            PathSeg::LineTo(Point { x: r.right(), y: r.y }),
            PathSeg::LineTo(Point { x: r.right(), y: r.bottom() }),
            PathSeg::LineTo(Point { x: r.x, y: r.bottom() }),
            PathSeg::Close,
        ];
    }
    let k = 0.5522848;
    let (x0, y0, x1, y1) = (r.x, r.y, r.right(), r.bottom());
    vec![
        PathSeg::MoveTo(Point { x: x0 + rx, y: y0 }),
        PathSeg::LineTo(Point { x: x1 - rx, y: y0 }),
        PathSeg::CubicTo(Point { x: x1 - rx + rx * k, y: y0 }, Point { x: x1, y: y0 + ry - ry * k }, Point { x: x1, y: y0 + ry }),
        PathSeg::LineTo(Point { x: x1, y: y1 - ry }),
        PathSeg::CubicTo(Point { x: x1, y: y1 - ry + ry * k }, Point { x: x1 - rx + rx * k, y: y1 }, Point { x: x1 - rx, y: y1 }),
        PathSeg::LineTo(Point { x: x0 + rx, y: y1 }),
        PathSeg::CubicTo(Point { x: x0 + rx - rx * k, y: y1 }, Point { x: x0, y: y1 - ry + ry * k }, Point { x: x0, y: y1 - ry }),
        PathSeg::LineTo(Point { x: x0, y: y0 + ry }),
        PathSeg::CubicTo(Point { x: x0, y: y0 + ry - ry * k }, Point { x: x0 + rx - rx * k, y: y0 }, Point { x: x0 + rx, y: y0 }),
        PathSeg::Close,
    ]
}

/// Ellipse path from four cubic Béziers.
pub fn ellipse(cx: f32, cy: f32, rx: f32, ry: f32) -> Vec<PathSeg> {
    let k = 0.5522848;
    vec![
        PathSeg::MoveTo(Point { x: cx + rx, y: cy }),
        PathSeg::CubicTo(Point { x: cx + rx, y: cy + ry * k }, Point { x: cx + rx * k, y: cy + ry }, Point { x: cx, y: cy + ry }),
        PathSeg::CubicTo(Point { x: cx - rx * k, y: cy + ry }, Point { x: cx - rx, y: cy + ry * k }, Point { x: cx - rx, y: cy }),
        PathSeg::CubicTo(Point { x: cx - rx, y: cy - ry * k }, Point { x: cx - rx * k, y: cy - ry }, Point { x: cx, y: cy - ry }),
        PathSeg::CubicTo(Point { x: cx + rx * k, y: cy - ry }, Point { x: cx + rx, y: cy - ry * k }, Point { x: cx + rx, y: cy }),
        PathSeg::Close,
    ]
}

/// The media type and bytes of a `data:` URL.
pub(crate) fn data_url_bytes(href: &str) -> Option<(String, Vec<u8>)> {
    let rest = href.strip_prefix("data:")?;
    let comma = rest.find(',')?;
    let meta = rest[..comma].to_ascii_lowercase();
    let data = &rest[comma + 1..];
    let bytes = if meta.contains(";base64") { base64_decode(data)? } else { percent_decode(data) };
    Some((meta, bytes))
}

/// Measure a data image when the outer SVG has no current raster (for
/// example a zero-height viewport). Only read the source geometry: no
/// image pixels, child SVG drawings or external resources are requested.
pub fn data_image_size(doc: &Document, node: NodeId, style: &rabbithole_style::ComputedStyle,
    viewport: Option<(f32, f32)>) -> Option<(f32, f32)>
{
    let href = attr_ci(doc, node, "href").or_else(|| attr_ci(doc, node, "xlink:href"))?.trim();
    let dimension = |name, base| {
        if let Some(length) = style.svg_length(name) {
            return style.resolve_svg_length(length, base);
        }
        let length = parse_length(attr_ci(doc, node, name)?)?;
        Some(match length { Length::Px(px) => px, Length::Percent(_) => length.resolve(base?) })
    };
    let width = dimension("width", viewport.map(|v| v.0));
    let height = dimension("height", viewport.map(|v| v.1));
    if width.is_some() && height.is_some() { return None; }
    let (meta, data) = data_url_bytes(href)?;
    let intrinsic = if meta.contains("svg") {
        let (svg, root) = crate::read_document(&String::from_utf8_lossy(&data))?;
        let view = Viewport::read(&svg, root);
        let (iw, ih) = view.intrinsic();
        (iw, ih, view.nonempty_viewbox())
    } else {
        let (w, h) = Image::encoded_size(&data)?;
        (Some(w as f32), Some(h as f32), None)
    };
    Some(crate::resolved_size(intrinsic, width, height))
}

fn decode_data_url(href: &str) -> Option<Image> {
    decode_data_image(href, None, None).map(|p| p.0)
}

fn decode_data_image(href: &str, width: Option<f32>, height: Option<f32>) -> Option<(Image, (f32, f32))> {
    let known = DATA_IMAGES.with(|c| c.borrow_mut().get(href));
    let image = match known {
        Some(image) => image,
        None => {
            let (meta, bytes) = data_url_bytes(href)?;
            if meta.contains("svg") {
                return svg_data_image(&bytes, width, height);
            }
            #[cfg(test)]
            DATA_IMAGES_DECODED.with(|c| c.set(c.get() + 1));
            let image = Image::decode(&bytes)?;
            DATA_IMAGES.with(|c| c.borrow_mut().put(href, &image));
            image
        }
    };
    let (iw, ih) = image.natural_size();
    let size = crate::resolved_size((Some(iw), Some(ih), None), width, height);
    Some((image, size))
}

/// The pictures of `data:` URLs decoded last. The tree of an animated
/// inline `<svg>` is built again for every step, and its pictures are the
/// same ones each time.
#[derive(Default)]
struct DataImages {
    /// The latest used last. The pixels are shared with the trees.
    held: Vec<(Box<str>, Image)>,
}

impl DataImages {
    const MAX_BYTES: usize = 16 << 20;
    const MAX_IMAGES: usize = 32;

    fn cost((href, image): &(Box<str>, Image)) -> usize {
        href.len() + image.rgba.len() + image.source.as_ref().map_or(0, |s| s.bytes.len())
    }

    fn get(&mut self, href: &str) -> Option<Image> {
        let at = self.held.iter().rposition(|(h, _)| **h == *href)?;
        let entry = self.held.remove(at);
        let image = entry.1.clone();
        self.held.push(entry);
        Some(image)
    }

    fn put(&mut self, href: &str, image: &Image) {
        // (An animated picture counts its time from its decoding.)
        if image.anim.is_some() {
            return;
        }
        let entry = (Box::from(href), image.clone());
        let mut total = Self::cost(&entry);
        if total > Self::MAX_BYTES {
            return;
        }
        self.held.push(entry);
        let mut keep = 1;
        for e in self.held.iter().rev().skip(1).take(Self::MAX_IMAGES - 1) {
            total += Self::cost(e);
            if total > Self::MAX_BYTES {
                break;
            }
            keep += 1;
        }
        self.held.drain(..self.held.len() - keep);
    }
}

#[cfg(test)]
rabbithole_tls::thread_local! {
    static DATA_IMAGES_DECODED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

rabbithole_tls::thread_local! {
    static DATA_IMAGES: std::cell::RefCell<DataImages> = std::cell::RefCell::new(DataImages::default());
    /// Nesting of SVG images decoded inside SVG images.
    static SVG_IMAGE_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// An SVG document used as an `<image>`: rasterized at its natural size
/// (×2), which the element's preserveAspectRatio then fits.
fn svg_data_image(bytes: &[u8], width: Option<f32>, height: Option<f32>) -> Option<(Image, (f32, f32))> {
    let depth = SVG_IMAGE_DEPTH.with(|d| d.get());
    if depth > 4 {
        return None;
    }
    SVG_IMAGE_DEPTH.with(|d| d.set(depth + 1));
    let out = (|| {
        let (doc, root) = crate::read_document(&String::from_utf8_lossy(bytes))?;
        let view = Viewport::read(&doc, root);
        let (iw, ih) = view.intrinsic();
        let size = crate::resolved_size((iw, ih, view.nonempty_viewbox()), width, height);
        let mut tree = crate::SvgTree::from_dom_in(&doc, root, &|_, _| None, size)?;
        tree.built.background = root_background(&doc, root);
        let (w, h) = tree.resolve_size(None, None);
        if w <= 0.0 || h <= 0.0 || !w.is_finite() || !h.is_finite() {
            return None;
        }
        // Without a ratio, do layout in the concrete viewport. Stretching
        // a 300x150 fallback would also stretch absolute user-space lengths.
        let no_ratio = tree.viewport_dependent();
        let (vw, vh) = if no_ratio { size } else { (w, h) };
        if !vw.is_finite() || !vh.is_finite() { return None; }
        // Retain the natural raster budget and both independent caps.
        let axis = |n: f32| (n * 2.0).round().clamp(1.0, 2048.0) as u32;
        let (pw, ph) = (axis(w.min(vw)), axis(h.min(vh)));
        let fonts = rabbithole_gfx::FontContext::new();
        let mut image = tree.rasterize_viewport_px(&fonts, vw, vh, pw, ph)
            .with_natural_size(w.round().max(1.0) as u32, h.round().max(1.0) as u32);
        image.no_ratio = no_ratio;
        Some((image, size))
    })();
    SVG_IMAGE_DEPTH.with(|d| d.set(depth));
    out
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits = 0;
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' | b' ' | b'\n' | b'\r' | b'\t' => continue,
            _ => return None,
        };
        buf = (buf << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    Some(out)
}

pub(super) fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(hi), Some(lo)) = ((b[i + 1] as char).to_digit(16), (b[i + 2] as char).to_digit(16)) {
                out.push((hi * 16 + lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

/// Bounding box of a path from its points (control points included).
pub fn path_bbox(path: &[PathSeg]) -> Option<Rect> {
    let mut x0 = f32::MAX;
    let mut y0 = f32::MAX;
    let mut x1 = f32::MIN;
    let mut y1 = f32::MIN;
    let mut any = false;
    let mut add = |p: &Point| {
        any = true;
        x0 = x0.min(p.x);
        y0 = y0.min(p.y);
        x1 = x1.max(p.x);
        y1 = y1.max(p.y);
    };
    for seg in path {
        match seg {
            PathSeg::MoveTo(p) | PathSeg::LineTo(p) => add(p),
            PathSeg::QuadTo(c, p) => {
                add(c);
                add(p);
            }
            PathSeg::CubicTo(c1, c2, p) => {
                add(c1);
                add(c2);
                add(p);
            }
            PathSeg::ArcTo { to, rx, ry, .. } => {
                add(to);
                add(&Point { x: to.x - rx.abs(), y: to.y - ry.abs() });
                add(&Point { x: to.x + rx.abs(), y: to.y + ry.abs() });
            }
            PathSeg::Close => {}
        }
    }
    if any {
        Some(Rect::new(x0, y0, x1 - x0, y1 - y0))
    } else {
        None
    }
}

fn union(a: Option<Rect>, b: Option<Rect>) -> Option<Rect> {
    match (a, b) {
        (Some(a), Some(b)) => {
            let x0 = a.x.min(b.x);
            let y0 = a.y.min(b.y);
            let x1 = a.right().max(b.right());
            let y1 = a.bottom().max(b.bottom());
            Some(Rect::new(x0, y0, x1 - x0, y1 - y0))
        }
        (Some(a), None) => Some(a),
        (None, b) => b,
    }
}

/// Compute bounding boxes bottom-up (with `use` references resolved).
fn compute_bboxes(b: &mut Built) {
    fn bbox_of(b: &Built, idx: usize, depth: usize, memo: &mut HashMap<usize, Option<Rect>>) -> Option<Rect> {
        if depth > 32 {
            return None;
        }
        if let Some(r) = memo.get(&idx) {
            return *r;
        }
        let node = &b.nodes[idx];
        let own = match &node.kind {
            Kind::Shape { path, .. } => path_bbox(path),
            Kind::Text(t) => t.approx_bbox(),
            Kind::Image { rect, .. } => Some(*rect),
            Kind::Svg { rect, .. } => Some(*rect),
            Kind::Use { href, x, y, width, height, sheet } => {
                let from = sheet.as_ref().map_or(b, |s| s.built());
                let target = from.ids.get(href).copied();
                let inner = match target {
                    Some(t) => match &from.nodes[t].kind {
                        Kind::Symbol { .. } | Kind::Svg { .. } => Some(Rect::new(0.0, 0.0, width.unwrap_or(100.0), height.unwrap_or(100.0))),
                        _ if sheet.is_some() => from.nodes[t].bbox.map(|r| transform_rect_bounds(&from.nodes[t].transform, r)),
                        _ => bbox_of(b, t, depth + 1, memo).map(|r| transform_rect_bounds(&b.nodes[t].transform, r)),
                    },
                    None => None,
                };
                inner.map(|r| r.translate(*x, *y))
            }
            Kind::Gradient(_) | Kind::ClipPath { .. } | Kind::Mask { .. } | Kind::Pattern(_) | Kind::Marker(_) | Kind::Defs => None,
            Kind::Root | Kind::Group | Kind::Symbol { .. } => None,
        };
        let mut acc = own;
        if !matches!(node.kind, Kind::Defs | Kind::Marker(_) | Kind::Gradient(_) | Kind::ClipPath { .. } | Kind::Mask { .. } | Kind::Pattern(_)) {
            for &c in &node.children {
                if matches!(b.nodes[c].kind, Kind::Defs | Kind::Marker(_) | Kind::Gradient(_) | Kind::ClipPath { .. } | Kind::Mask { .. } | Kind::Pattern(_) | Kind::Symbol { .. }) {
                    continue;
                }
                if let Some(r) = bbox_of(b, c, depth + 1, memo) {
                    let t = transform_rect_bounds(&b.nodes[c].transform, r);
                    acc = union(acc, Some(t));
                }
            }
        }
        memo.insert(idx, acc);
        acc
    }
    let mut memo = HashMap::new();
    for i in 0..b.nodes.len() {
        let r = bbox_of(b, i, 0, &mut memo);
        b.nodes[i].bbox = r;
    }
    let _ = multiply;
}

/// An attribute of `n` by ASCII case-insensitive name (exact match first).
pub(crate) fn attr_ci<'d>(doc: &'d Document, n: NodeId, name: &str) -> Option<&'d str> {
    let el = doc.element(n)?;
    el.attr(name).or_else(|| el.attrs.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str()))
}

/// The background color the root `<svg>` of a standalone document gets
/// from its internal stylesheets and `style` attribute.
pub fn root_background(doc: &Document, root: NodeId) -> Option<Color> {
    let mut value: Option<String> = None;
    let mut take = |name: &str, v: String| {
        if name.eq_ignore_ascii_case("background") || name.eq_ignore_ascii_case("background-color") {
            value = Some(v);
        }
    };
    let mut sheets = Vec::new();
    for n in doc.descendants(root) {
        if doc.is_element(n, "style") {
            sheets.push(rabbithole_css::parse_stylesheet(&doc.text_content(n)));
        }
    }
    let env = MediaEnv { width: 1000.0, height: 1000.0, screen: true, scripting: true };
    let mut rules = Vec::new();
    for s in &sheets {
        s.active_rules(&env, &mut rules);
    }
    for rule in &rules {
        if rule.selectors.iter().any(|sel| sel.pseudo_element.is_none() && matches(sel, doc, root)) {
            for d in rule.declarations.iter() {
                take(&d.name, tokens_to_string(&d.value));
            }
        }
    }
    if let Some(style) = attr_ci(doc, root, "style") {
        for d in rabbithole_css::parse_declaration_list(style) {
            take(&d.name, tokens_to_string(&d.value));
        }
    }
    let v = value?;
    let color = |s: &str| match crate::color::parse_color(s) {
        Some(crate::color::ColorSpec::Color(c)) if c.a > 0 => Some(c),
        _ => None,
    };
    color(&v).or_else(|| v.split_whitespace().find_map(color))
}

/// The user's languages for `systemLanguage` (as navigator.languages).
const USER_LANGUAGES: [&str; 2] = ["en-US", "en"];

/// Conditional processing (SVG 2 §5.8.3): `systemLanguage` matches when a
/// listed tag is one of the user's languages or a prefix of one (BCP 47
/// basic filtering); `requiredExtensions` names no supported extension.
pub(crate) fn conditions_pass(doc: &Document, n: NodeId) -> bool {
    if let Some(list) = attr_ci(doc, n, "systemlanguage") {
        let matches = list.split(',').map(str::trim).filter(|t| !t.is_empty()).any(|t| {
            USER_LANGUAGES.iter().any(|l| l.eq_ignore_ascii_case(t) || (l.len() > t.len() && l[..t.len()].eq_ignore_ascii_case(t) && l.as_bytes()[t.len()] == b'-'))
        });
        if !matches {
            return false;
        }
    }
    attr_ci(doc, n, "requiredextensions").is_none()
}

#[cfg(test)]
mod data_image_tests {
    use super::*;

    const PIXEL: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

    #[test]
    fn a_data_picture_is_decoded_once_for_the_trees_of_an_animation() {
        DATA_IMAGES.with(|c| c.borrow_mut().held.clear());
        DATA_IMAGES_DECODED.with(|c| c.set(0));
        for step in 0..5 {
            let xml = format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20"><image x="{step}" width="{}" height="4" href="{PIXEL}"/></svg>"#, step + 1);
            let tree = crate::SvgTree::parse(&xml).expect("tree");
            assert_eq!(tree.rasterize(&rabbithole_gfx::FontContext::new(), 20, 20).width, 20);
        }
        assert_eq!(DATA_IMAGES_DECODED.with(|c| c.get()), 1);
        // The size of the element is not part of what is kept.
        let a = decode_data_image(PIXEL, Some(3.0), Some(4.0)).unwrap();
        let b = decode_data_image(PIXEL, Some(7.0), None).unwrap();
        assert_eq!((a.1, b.1), ((3.0, 4.0), (7.0, 7.0)));
        assert!(std::sync::Arc::ptr_eq(&a.0.rgba, &b.0.rgba));
    }

    #[test]
    fn the_kept_data_pictures_stay_within_their_limits() {
        let mut kept = DataImages::default();
        let image = Image::decode(&data_url_bytes(PIXEL).unwrap().1).unwrap();
        for i in 0..DataImages::MAX_IMAGES + 5 {
            kept.put(&format!("{i}"), &image);
        }
        assert_eq!(kept.held.len(), DataImages::MAX_IMAGES);
        assert!(kept.get("4").is_none() && kept.get("5").is_some());
        kept.put(&"x".repeat(DataImages::MAX_BYTES - 10), &image);
        assert!(kept.held.len() < 5 && kept.get("5").is_some());
        let before = kept.held.len();
        kept.put(&"y".repeat(DataImages::MAX_BYTES), &image);
        assert_eq!(kept.held.len(), before);
    }
}
