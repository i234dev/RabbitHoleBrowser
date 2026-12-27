//! Engine side of same-document view transitions. The script crate drives the
//! state machine (`js/view_transitions.js`) and calls these hooks through
//! `HostEnv::view_transition`. This module captures the old and new state
//! (snapshots are the display items of the named elements, see
//! `rabbithole_layout::view_transition`), keeps the pseudo-element tree's
//! styles and runs the user-agent animations of the groups and images; the
//! page paints the tree over itself while the transition is active.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use rabbithole_css::selector::{vt_atom, vt_pseudo, VtKind, VtPseudo};
use rabbithole_css::Declaration;
use rabbithole_dom::{Document, NodeId};
use rabbithole_layout::view_transition::{VtGroupPaint, VtPaint, VtSnapshot};
use rabbithole_style::{VtGroupSpec, VtStyles};

use crate::{Engine, Page};

/// A named element of the old or new state.
#[derive(Debug, Clone)]
struct Named {
    node: NodeId,
    /// The `::backdrop` of `node` (a top-layer element), not the element.
    backdrop: bool,
    name: String,
    classes: Vec<String>,
    /// The name of the group this one nests in.
    parent: Option<String>,
    /// The element's `border-width`s, used `border-radius`es and corner shapes.
    frame: Frame,
    copied: Vec<(&'static str, &'static str)>,
}

/// What the box holding nested groups takes of their element.
#[derive(Debug, Clone, Default)]
struct Frame {
    widths: [f32; 4],
    radius: String,
    shapes: [rabbithole_style::CornerShape; 4],
}

/// An element captured in the old state.
#[derive(Debug, Clone)]
pub(crate) struct VtOld {
    name: String,
    classes: Vec<String>,
    snapshot: Rc<VtSnapshot>,
    parent: Option<String>,
    frame: Frame,
    copied: Vec<(&'static str, &'static str)>,
    matrix: [f32; 6],
    size: (f32, f32),
}

#[derive(Debug)]
struct Group {
    name: String,
    old: Option<VtOld>,
    new: Option<Named>,
    /// The group this one nests in (an earlier one).
    parent: Option<usize>,
    /// The box size and transform of the old state, in the coordinates of
    /// the group it nests in.
    old_local: Option<((f32, f32), [f32; 6])>,
    /// The group's box size and transform (to the viewport, or to the group
    /// it nests in) the style system was given (the new state's, else the
    /// old state's).
    geometry: Option<((f32, f32), [f32; 6])>,
}

/// The transition after the new state was captured: it animates.
#[derive(Debug)]
struct Running {
    groups: Vec<Group>,
    specs: Vec<VtGroupSpec>,
    /// The user-agent keyframes of the transition.
    keyframes: Vec<(String, Frames)>,
    hidden: HashSet<NodeId>,
    hidden_backdrops: HashSet<NodeId>,
    root: NodeId,
}

type Frames = Rc<[(Vec<f32>, Vec<Declaration>)]>;

/// The canonical selector atom of one part of the tree.
fn atom(kind: VtKind, name: Option<&str>) -> u16 {
    vt_atom(VtPseudo { kind, name: name.map(str::to_string), classes: Vec::new(), only_child: false })
}

fn declarations(list: &[(&str, String)]) -> Vec<Declaration> {
    list.iter().map(|(name, css)| Declaration { name: (*name).into(), value: rabbithole_css::Tokenizer::tokenize(css), important: false }).collect()
}

/// The user-agent keyframes (CSS View Transitions 1 §default UA style sheet,
/// and the dynamic ones of each group).
fn ua_keyframes(groups: &[Group]) -> Vec<(String, Frames)> {
    let frame = |at: &[f32], list: &[(&str, String)]| (at.to_vec(), declarations(list));
    let mut out: Vec<(String, Frames)> = vec![
        ("-ua-view-transition-fade-out".into(), vec![frame(&[1.0], &[("opacity", "0".into())])].into()),
        ("-ua-view-transition-fade-in".into(), vec![frame(&[0.0], &[("opacity", "0".into())])].into()),
        ("-ua-mix-blend-mode-plus-lighter".into(), vec![frame(&[0.0, 1.0], &[("mix-blend-mode", "plus-lighter".into())])].into()),
    ];
    for g in groups {
        let (Some(((w, h), m)), true) = (g.old_local, g.new.is_some()) else { continue };
        let t = rabbithole_style::vt_group_transform(w, h, m);
        let list = [("width", format!("{w}px")), ("height", format!("{h}px")), ("transform", format!("matrix({}, {}, {}, {}, {}, {})", t[0], t[1], t[2], t[3], t[4], t[5]))];
        out.push((format!("-ua-view-transition-group-anim-{}", g.name), vec![frame(&[0.0], &list)].into()));
    }
    out
}

/// The view transition of a page.
#[derive(Debug, Default)]
pub(crate) struct VtState {
    old: Vec<VtOld>,
    running: Option<Running>,
}

impl Page {
    /// Rendering is suppressed: a transition captured the old state and
    /// waits for its update callback (CSS View Transitions 1 §setup view
    /// transition). The document keeps showing its last frame and input
    /// hits its root element. Per document: other frames keep rendering.
    pub(crate) fn vt_suppressed(&self) -> bool {
        self.anim.vt.as_ref().is_some_and(|s| s.running.is_none())
    }
}

/// Why element `node` cannot be captured: not rendered, or its box
/// fragmented. (An inline element has no box of its own: its pieces on the
/// lines are captured together.)
fn not_captured(page: &Page, node: NodeId) -> Option<&'static str> {
    if page.layout.box_in_document(&page.doc, node).is_some() {
        return (page.fragment_boxes(node).len() > 1).then_some("a captured element is fragmented");
    }
    let inline = page.styles.get(node).is_some_and(|s| s.display == rabbithole_style::Display::Inline);
    (!inline || page.fragment_boxes(node).is_empty()).then_some("a captured element is no longer rendered")
}

/// The `view-transition-name` and `view-transition-class` values of `style`
/// (`None`: no name). Computed values are CSS text: `::view-transition-*()`
/// selectors match the identifiers they spell.
fn names_of(doc: &Document, style: &rabbithole_style::ComputedStyle, node: NodeId, backdrop: bool) -> Option<(String, Vec<String>)> {
    use rabbithole_style::props::keyword_props::computed;
    let ident = |text: &str| {
        rabbithole_css::Tokenizer::tokenize(text).into_iter().find_map(|t| match t {
            rabbithole_css::Token::Ident(i) => Some(i.to_string()),
            _ => None,
        })
    };
    let name = computed(style, "view-transition-name")?;
    let name = match name.as_str() {
        "none" => return None,
        // `auto` follows the element's ID, so that a replacement element of
        // the same ID continues it; else, like `match-element`, its
        // identity (CSS View Transitions 2 §view-transition-name).
        "auto" | "match-element" => match doc.attr(node, "id").filter(|id| name == "auto" && !id.is_empty() && !backdrop && doc.containing_shadow_root(node).is_none()) {
            Some(id) => format!("-ua-id-{id}"),
            None => format!("-ua-auto-{node}{}", if backdrop { "-backdrop" } else { "" }),
        },
        _ => ident(&name)?,
    };
    let classes = match computed(style, "view-transition-class") {
        Some(c) if c != "none" => c.split_whitespace().filter_map(ident).collect(),
        _ => Vec::new(),
    };
    Some((name, classes))
}

/// The names of the rendered elements (and the `::backdrop`s of the top
/// layer), in paint order, with the root element named by its
/// `view-transition-name` (`root` by default). `Err` on a duplicate name.
fn collect_names(page: &Page) -> Result<Vec<Named>, String> {
    let mut out = Vec::new();
    // The top layer paints last, each element over its backdrop.
    let top_layer: Vec<NodeId> = page.doc.top_layer.iter().copied().filter(|&n| page.layout.top_layer_box(&page.doc, n).is_some()).collect();
    let engine = page.incr.style_engine();
    for node in page.doc.shadow_including_descendants(Document::ROOT) {
        if page.doc.tag(node).is_none() || top_layer.contains(&node) {
            continue;
        }
        let Some(style) = page.styles.get(node) else { continue };
        let Some((name, mut classes)) = names_of(&page.doc, style, node, false) else { continue };
        let in_document = |property| engine.is_none_or(|e| e.document_view_transition_declares(&page.doc, &page.state, node, property));
        if !in_document("view-transition-name") {
            continue;
        }
        // (Classes are tree-scoped like the name they go with.)
        if !in_document("view-transition-class") {
            classes.clear();
        }
        if not_captured(page, node).is_some() {
            continue;
        }
        out.push(Named::new(page, node, false, name, classes));
    }
    // The groups follow the paint order of their elements, not the tree
    // order (CSS View Transitions 1 §4.3 "capture the old state").
    let mut keyed: Vec<_> = out.into_iter().map(|n| (page.layout.paint_order_key(&page.doc, n.node), n)).collect();
    keyed.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out: Vec<Named> = keyed.into_iter().map(|(_, n)| n).collect();
    for node in top_layer {
        if let Some(style) = page.styles.pseudo(node, rabbithole_css::PseudoElement::Marker).filter(|s| s.display != rabbithole_style::Display::None) {
            if let Some((name, classes)) = names_of(&page.doc, style, node, true) {
                out.push(Named::new(page, node, true, name, classes));
            }
        }
        if let Some((name, classes)) = page.styles.get(node).and_then(|s| names_of(&page.doc, s, node, false)) {
            out.push(Named::new(page, node, false, name, classes));
        }
    }
    nest_groups(page, &mut out);
    let mut seen = HashSet::new();
    if let Some(n) = out.iter().find(|n| !seen.insert(n.name.as_str())) {
        return Err(format!("InvalidStateError: Transition was aborted because of invalid state: duplicate view-transition-name '{}'", n.name));
    }
    Ok(out)
}

impl Named {
    fn new(page: &Page, node: NodeId, backdrop: bool, name: String, classes: Vec<String>) -> Named {
        let mut frame = Frame::default();
        if let (false, Some(style), Some(rect)) = (backdrop, page.styles.get(node), page.layout_rect_of(node)) {
            let w = style.border_width;
            frame.widths = [w.top, w.right, w.bottom, w.left];
            frame.shapes = style.corner_shape;
            let r = &style.border_radii;
            let h: Vec<String> = r.iter().map(|c| format!("{}px", c.0.resolve_or_zero(rect.w))).collect();
            let v: Vec<String> = r.iter().map(|c| format!("{}px", c.1.resolve_or_zero(rect.h))).collect();
            frame.radius = format!("{} / {}", h.join(" "), v.join(" "));
        }
        let copied = page.styles.get(node).filter(|_| !backdrop).map(|s| copied_properties(s)).unwrap_or_default();
        Named { node, backdrop, name, classes, parent: None, frame, copied }
    }
}

/// The inherited text flow properties of `s` that differ from the initial
/// ones: its group takes them.
fn copied_properties(s: &rabbithole_style::ComputedStyle) -> Vec<(&'static str, &'static str)> {
    use rabbithole_style::{Direction, TextOrientation, WritingMode};
    let mut out = Vec::new();
    match s.writing_mode {
        WritingMode::HorizontalTb => {}
        WritingMode::VerticalRl => out.push(("writing-mode", if s.writing_sideways { "sideways-rl" } else { "vertical-rl" })),
        WritingMode::VerticalLr => out.push(("writing-mode", "vertical-lr")),
        WritingMode::SidewaysLr => out.push(("writing-mode", "sideways-lr")),
    }
    if s.direction == Direction::Rtl {
        out.push(("direction", "rtl"));
    }
    match s.text_orientation {
        TextOrientation::Mixed => {}
        TextOrientation::Upright => out.push(("text-orientation", "upright")),
        TextOrientation::Sideways => out.push(("text-orientation", "sideways")),
    }
    out
}

/// The group each element of `names` nests in, per its `view-transition-group`
/// (CSS View Transitions 2 §nested view transition groups): `nearest` is the
/// closest captured ancestor, a name the captured ancestor so named, and
/// `normal` / `contain` the closest captured ancestor that contains (any
/// value but `normal`).
fn nest_groups(page: &Page, names: &mut [Named]) {
    let value = |node: NodeId| {
        page.styles.get(node).and_then(|s| rabbithole_style::props::keyword_props::computed(s, "view-transition-group")).unwrap_or_default()
    };
    let captured: HashMap<NodeId, (String, String)> = names.iter().filter(|n| !n.backdrop).map(|n| (n.node, (n.name.clone(), value(n.node)))).collect();
    for n in names.iter_mut().filter(|n| !n.backdrop) {
        let own = captured.get(&n.node).map(|c| c.1.as_str()).unwrap_or_default();
        if own == "none" {
            continue;
        }
        let ancestors = std::iter::successors(page.doc.flat_parent(n.node), |&a| page.doc.flat_parent(a)).filter_map(|a| captured.get(&a));
        let contains = |v: &str| !matches!(v, "" | "normal" | "none");
        let found = match own {
            "nearest" => ancestors.clone().next(),
            "" | "normal" | "contain" => None,
            name => ancestors.clone().find(|c| c.0 == name),
        };
        n.parent = found.or_else(|| ancestors.clone().find(|c| contains(&c.1))).map(|c| c.0.clone());
    }
}

/// `groups` with each one after the group it nests in (`parent`: its name),
/// keeping the order otherwise.
fn nest_order(groups: Vec<Group>) -> Vec<Group> {
    let parent_of = |g: &Group| g.new.as_ref().map(|n| &n.parent).or_else(|| g.old.as_ref().map(|o| &o.parent)).cloned().flatten();
    let names: HashSet<String> = groups.iter().map(|g| g.name.clone()).collect();
    let mut left: Vec<(Option<String>, Group)> = groups.into_iter().map(|g| (parent_of(&g).filter(|p| names.contains(p) && *p != g.name), g)).collect();
    let mut out: Vec<Group> = Vec::with_capacity(left.len());
    while !left.is_empty() {
        let mut waiting = Vec::new();
        let before = out.len();
        for (parent, mut g) in left {
            match parent {
                None => out.push(g),
                Some(p) => match out.iter().position(|o| o.name == p) {
                    Some(i) => {
                        g.parent = Some(i);
                        out.push(g);
                    }
                    None => waiting.push((Some(p), g)),
                },
            }
        }
        // (Old and new nesting can disagree into a cycle.)
        if out.len() == before {
            out.extend(waiting.drain(..).map(|w| w.1));
        }
        left = waiting;
    }
    out
}

/// The border box `(size, matrix to the viewport)` of a nested group's state
/// in the coordinates of the padding box of the box it nests in.
fn local_of(parent: Option<(((f32, f32), [f32; 6]), [f32; 4])>, own: ((f32, f32), [f32; 6])) -> ((f32, f32), [f32; 6]) {
    let Some(((_, p), widths)) = parent else { return own };
    let det = p[0] * p[3] - p[1] * p[2];
    if det == 0.0 {
        return own;
    }
    let inverse = [p[3] / det, -p[1] / det, -p[2] / det, p[0] / det, (p[2] * p[5] - p[3] * p[4]) / det, (p[1] * p[4] - p[0] * p[5]) / det];
    let inside = rabbithole_style::multiply_matrix(inverse, own.1);
    (own.0, rabbithole_style::multiply_matrix([1.0, 0.0, 0.0, 1.0, -widths[3], -widths[0]], inside))
}

/// The viewport box of the group at `i` and its element's border widths, in
/// the old or the new state (the other one where it lacks that state).
fn frame_of(page: &Page, groups: &[Group], i: usize, old: bool) -> Option<(((f32, f32), [f32; 6]), [f32; 4])> {
    let g = &groups[i];
    let from_old = || g.old.as_ref().map(|o| ((o.size, o.matrix), o.frame.widths));
    let from_new = || g.new.as_ref().and_then(|n| geometry(page, n).map(|b| (b, n.frame.widths)));
    if old { from_old().or_else(from_new) } else { from_new().or_else(from_old) }
}

/// The elements and the backdrops `names` paint through their groups only.
fn hidden_sets(names: &[Named]) -> (HashSet<NodeId>, HashSet<NodeId>) {
    let pick = |backdrop: bool| names.iter().filter(|n| n.backdrop == backdrop).map(|n| n.node).collect();
    (pick(false), pick(true))
}

/// The styles of the pseudo-element tree for `specs` (see
/// `StyleEngine::view_transition_styles`).
fn vt_styles(page: &Page, root: NodeId, specs: &[VtGroupSpec]) -> Option<VtStyles> {
    let se = page.incr.style_engine()?;
    let opts = rabbithole_style::StyleOptions { state: &page.state, resolve_url: &crate::resolve_url, document_base: &page.base_url.to_string() };
    se.view_transition_styles(&page.doc, &opts, &page.styles, root, specs)
}

/// The size and the viewport transform of the border box of a named
/// element or backdrop.
fn geometry(page: &Page, named: &Named) -> Option<((f32, f32), [f32; 6])> {
    let node = named.node;
    if named.backdrop {
        let style = page.styles.pseudo(node, rabbithole_css::PseudoElement::Marker)?;
        let viewport = rabbithole_gfx::Rect::new(0.0, 0.0, page.viewport.width, page.viewport.height);
        let rect = rabbithole_layout::view_transition::abs_box(style, viewport, None).border;
        return Some(((rect.w, rect.h), [1.0, 0.0, 0.0, 1.0, rect.x, rect.y]));
    }
    if Some(node) == page.doc.html_element() {
        return Some(((page.viewport.width, page.viewport.height), [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]));
    }
    let rect = page.layout_rect_of(node)?;
    Some(((rect.w, rect.h), crate::geometry::border_box_to_viewport(page, node, rect)))
}

impl Running {
    fn paint(&self, page: &Page) -> Option<VtPaint> {
        let style = |kind, name: Option<&str>| page.styles.vt.get(&atom(kind, name)).cloned().flatten();
        let mut groups = Vec::with_capacity(self.groups.len());
        for g in &self.groups {
            let name = Some(g.name.as_str());
            groups.push(VtGroupPaint {
                parent: g.parent,
                children: style(VtKind::Children, name),
                group: style(VtKind::Group, name)?,
                pair: style(VtKind::ImagePair, name)?,
                old: style(VtKind::Old, name),
                new: style(VtKind::New, name),
                old_snapshot: g.old.as_ref().map(|o| o.snapshot.clone()),
                new_node: g.new.as_ref().map(|n| n.node),
                new_backdrop: g.new.as_ref().is_some_and(|n| n.backdrop),
            });
        }
        Some(VtPaint { root_style: style(VtKind::Root, None)?, root_node: self.root, groups, hidden: self.hidden.clone(), hidden_backdrops: self.hidden_backdrops.clone(), opaque_canvas: page.frame_depth == 0 })
    }
}

impl Engine {
    /// The pseudo-element tree to paint at this frame, while a transition animates.
    pub(crate) fn vt_paint(&self, page: &Page) -> Option<VtPaint> {
        page.anim.vt.as_ref()?.running.as_ref()?.paint(page)
    }

    /// The style of a pseudo-element of the active transition (see
    /// `rabbithole_css::selector::vt_pseudo`): the group of the name it
    /// selects (the first one for `*`), `None` when no transition runs or
    /// has the part (the rules alone style it then).
    pub(crate) fn vt_pseudo_style(&self, page: &Page, selector: u16) -> Option<Rc<rabbithole_style::ComputedStyle>> {
        let r = page.anim.vt.as_ref()?.running.as_ref()?;
        let d = vt_pseudo(selector);
        let name = match d.kind {
            VtKind::Root => None,
            _ => r.groups.iter().find(|g| d.name.as_deref().map_or(true, |n| n == g.name)).map(|g| g.name.as_str()),
        };
        if d.kind != VtKind::Root && name.is_none() {
            return None;
        }
        page.styles.vt.get(&atom(d.kind, name)).cloned().flatten()
    }

    /// Give the parts of the tree their current styles: the rules, the
    /// elements' live geometry and then the animations over them.
    pub(crate) fn vt_update_styles(&self, page: &mut Page) {
        let Some(mut r) = page.anim.vt.as_mut().and_then(|s| s.running.take()) else { return };
        for i in 0..r.groups.len() {
            let parent = r.groups[i].parent;
            let Some(n) = r.groups[i].new.as_ref() else { continue };
            if let Some(own) = geometry(page, n) {
                r.specs[i].geometry = Some(local_of(parent.and_then(|p| frame_of(page, &r.groups, p, false)), own));
            }
        }
        if let (Some(styles), Some(html)) = (vt_styles(page, r.root, &r.specs), page.doc.html_element()) {
            page.styles.vt_keyframes = r.keyframes.iter().cloned().collect();
            let mut parts = vec![(atom(VtKind::Root, None), styles.root)];
            for (g, s) in r.groups.iter().zip(styles.groups) {
                let name = Some(g.name.as_str());
                parts.push((atom(VtKind::Group, name), s.group));
                parts.extend(s.children.map(|c| (atom(VtKind::Children, name), c)));
                parts.push((atom(VtKind::ImagePair, name), s.pair));
                parts.extend(s.old.map(|o| (atom(VtKind::Old, name), o)));
                parts.extend(s.new.map(|n| (atom(VtKind::New, name), n)));
            }
            let changes = parts
                .into_iter()
                .filter_map(|(a, style)| {
                    let key = rabbithole_script::pseudo_key(html, Some(rabbithole_css::PseudoElement::ViewTransition(a)))?;
                    let old = page.styles.vt.insert(a, Some(style.clone())).flatten();
                    Some((key, old, Some(style)))
                })
                .collect();
            if let Some(s) = page.anim.vt.as_mut() {
                s.running = Some(r);
            }
            self.animations_after_style(page, changes, false);
        } else if let Some(s) = page.anim.vt.as_mut() {
            s.running = Some(r);
        }
        page.incr.dl_dirty = true;
    }

    /// Capture the old state: flush style and layout, collect the named elements.
    pub(crate) fn vt_capture_old(&self, page: &mut Page) -> Result<(), String> {
        // The snapshots and the frame held on screen show the child frames
        // as they are now, and this document's current rendering.
        self.vt_sync_frames(page);
        self.flush_display_list(page);
        let names = collect_names(page)?;
        let Some(root) = page.doc.html_element() else { return Ok(()) };
        let (hidden, hidden_backdrops) = hidden_sets(&names);
        let nodes: Vec<(NodeId, bool)> = names.iter().map(|n| (n.node, n.backdrop)).collect();
        let snaps = self.vt_snapshots(page, root, &hidden, &hidden_backdrops, &nodes);
        let mut old = Vec::new();
        for (n, snap) in names.iter().zip(snaps) {
            let (Some(snapshot), Some((size, matrix))) = (snap, geometry(page, n)) else { continue };
            old.push(VtOld { name: n.name.clone(), classes: n.classes.clone(), snapshot: Rc::new(snapshot), parent: n.parent.clone(), frame: n.frame.clone(), copied: n.copied.clone(), matrix, size });
        }
        page.anim.vt = Some(Box::new(VtState { old, running: None }));
        Ok(())
    }

    /// Capture the new state and start the pseudo-element animations.
    pub(crate) fn vt_capture_new(&self, page: &mut Page) -> Result<(), String> {
        self.vt_sync_frames(page);
        self.flush_layout(page);
        let names = collect_names(page)?;
        let Some(root) = page.doc.html_element() else { return Ok(()) };
        let old = page.anim.vt.as_mut().map(|s| std::mem::take(&mut s.old)).unwrap_or_default();
        // The old elements in order, then the names only the new state has.
        let mut groups: Vec<Group> = old.into_iter().map(|o| Group { name: o.name.clone(), old: Some(o), new: None, parent: None, old_local: None, geometry: None }).collect();
        for n in &names {
            match groups.iter_mut().find(|g| g.name == n.name) {
                Some(g) => g.new = Some(n.clone()),
                None => groups.push(Group { name: n.name.clone(), old: None, new: Some(n.clone()), parent: None, old_local: None, geometry: None }),
            }
        }
        let mut groups = nest_order(groups);
        for i in 0..groups.len() {
            let parent = groups[i].parent;
            let old_local = groups[i].old.as_ref().map(|o| local_of(parent.and_then(|p| frame_of(page, &groups, p, true)), (o.size, o.matrix)));
            let new_local = groups[i].new.as_ref().and_then(|n| geometry(page, n)).map(|g| local_of(parent.and_then(|p| frame_of(page, &groups, p, false)), g));
            groups[i].old_local = old_local;
            groups[i].geometry = new_local.or(old_local);
        }
        let (hidden, hidden_backdrops) = hidden_sets(&names);
        let specs: Vec<VtGroupSpec> = groups
            .iter()
            .enumerate()
            .map(|(i, g)| VtGroupSpec {
                parent: g.parent,
                children_box: groups.iter().any(|c| c.parent == Some(i)).then(|| {
                    let frame = g.new.as_ref().map(|n| &n.frame).or_else(|| g.old.as_ref().map(|o| &o.frame)).cloned().unwrap_or_default();
                    (frame.widths, frame.radius, frame.shapes)
                }),
                name: g.name.clone(),
                group_classes: g.new.as_ref().map(|n| n.classes.clone()).or_else(|| g.old.as_ref().map(|o| o.classes.clone())).unwrap_or_default(),
                old: g.old.as_ref().map(|o| o.classes.clone()),
                new: g.new.as_ref().map(|n| n.classes.clone()),
                geometry: g.geometry,
                copied: g.new.as_ref().map(|n| n.copied.clone()).or_else(|| g.old.as_ref().map(|o| o.copied.clone())).unwrap_or_default(),
            })
            .collect();
        if vt_styles(page, root, &specs).is_none() {
            return Err("InvalidStateError: no root element style".into());
        }
        let keyframes = ua_keyframes(&groups);
        page.anim.vt = Some(Box::new(VtState { old: Vec::new(), running: Some(Running { groups, specs, keyframes, hidden, hidden_backdrops, root }) }));
        self.vt_update_styles(page);
        Ok(())
    }

    /// Whether the pseudo-element animations still run; `Err` when the
    /// transition has to be skipped: an element of the new state got
    /// fragmented (CSS View Transitions 1 §4.4).
    pub(crate) fn vt_running(&self, page: &mut Page) -> Result<bool, String> {
        let lost = page.anim.vt.as_ref().and_then(|s| s.running.as_ref()).map(|r| {
            let mut news = r.groups.iter().filter_map(|g| g.new.as_ref());
            // No box any more (not rendered, its content skipped) or fragmented.
            news.find_map(|n| {
                if n.backdrop {
                    (!page.doc.top_layer.contains(&n.node)).then_some("a captured element is no longer rendered")
                } else {
                    not_captured(page, n.node)
                }
            })
        });
        if let Some(Some(why)) = lost {
            return Err(format!("InvalidStateError: Skipped view transition because {why}"));
        }
        // The elements may have moved since the last frame.
        self.flush_layout(page);
        self.vt_update_styles(page);
        Ok(self.view_transition_animating(page))
    }

    /// Tear down: drop the pseudo-element tree and stop render suppression.
    pub(crate) fn vt_end(&self, page: &mut Page) {
        if page.anim.vt.take().is_some() {
            self.drop_view_transition_styles(page);
            page.incr.dl_dirty = true;
        }
    }
}
