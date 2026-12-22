//! Engine side of same-document view transitions. The script crate drives the
//! state machine (`js/view_transitions.js`) and calls these hooks through
//! `HostEnv::view_transition`. This module captures the old and new state
//! (snapshots are the display items of the named elements, see
//! `rabbithole_layout::view_transition`), keeps the pseudo-element tree's
//! styles and runs the user-agent animations of the groups and images; the
//! page paints the tree over itself while the transition is active.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Instant;

use rabbithole_dom::{Document, NodeId};
use rabbithole_layout::view_transition::{VtGroupPaint, VtPaint, VtSnapshot};
use rabbithole_style::{Animation, VtGroupSpec, VtStyles};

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
    /// The element's `border-width`s and used `border-radius`es.
    frame: Frame,
}

/// What the box holding nested groups takes of their element.
#[derive(Debug, Clone, Default)]
struct Frame {
    widths: [f32; 4],
    radius: String,
}

/// An element captured in the old state.
#[derive(Debug, Clone)]
pub(crate) struct VtOld {
    name: String,
    classes: Vec<String>,
    snapshot: Rc<VtSnapshot>,
    parent: Option<String>,
    frame: Frame,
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
    start: Instant,
    groups: Vec<Group>,
    styles: VtStyles,
    specs: Vec<VtGroupSpec>,
    hidden: HashSet<NodeId>,
    hidden_backdrops: HashSet<NodeId>,
    root: NodeId,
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
        let Some((name, classes)) = names_of(&page.doc, style, node, false) else { continue };
        if !engine.is_none_or(|e| e.document_view_transition_name(&page.doc, &page.state, node)) {
            continue;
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
            let r = &style.border_radii;
            let h: Vec<String> = r.iter().map(|c| format!("{}px", c.0.resolve_or_zero(rect.w))).collect();
            let v: Vec<String> = r.iter().map(|c| format!("{}px", c.1.resolve_or_zero(rect.h))).collect();
            frame.radius = format!("{} / {}", h.join(" "), v.join(" "));
        }
        Named { node, backdrop, name, classes, parent: None, frame }
    }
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
        let rect = rabbithole_layout::view_transition::abs_box(style, viewport, None, None).border;
        return Some(((rect.w, rect.h), [1.0, 0.0, 0.0, 1.0, rect.x, rect.y]));
    }
    if Some(node) == page.doc.html_element() {
        return Some(((page.viewport.width, page.viewport.height), [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]));
    }
    let rect = page.layout_rect_of(node)?;
    Some(((rect.w, rect.h), crate::geometry::border_box_to_viewport(page, node, rect)))
}

/// A matrix between `a` and `b` (CSS Transforms 1 §decomposing a 2D matrix).
fn lerp_matrix(a: [f32; 6], b: [f32; 6], t: f32) -> [f32; 6] {
    struct D { tx: f32, ty: f32, angle: f32, sx: f32, sy: f32, skew: f32 }
    fn decompose([mut a, mut b, mut c, mut d, e, f]: [f32; 6]) -> Option<D> {
        if a * d - b * c == 0.0 {
            return None;
        }
        let mut sx = (a * a + b * b).sqrt();
        a /= sx;
        b /= sx;
        let mut skew = a * c + b * d;
        c -= a * skew;
        d -= b * skew;
        let sy = (c * c + d * d).sqrt();
        c /= sy;
        d /= sy;
        skew /= sy;
        if a * d < b * c {
            a = -a;
            b = -b;
            skew = -skew;
            sx = -sx;
        }
        Some(D { tx: e, ty: f, angle: b.atan2(a), sx, sy, skew })
    }
    let (Some(x), Some(y)) = (decompose(a), decompose(b)) else { return if t < 0.5 { a } else { b } };
    let mut ya = y.angle;
    if (ya - x.angle).abs() > std::f32::consts::PI {
        if ya > x.angle { ya -= 2.0 * std::f32::consts::PI } else { ya += 2.0 * std::f32::consts::PI }
    }
    let mix = |p: f32, q: f32| p + (q - p) * t;
    let (angle, sx, sy, skew) = (mix(x.angle, ya), mix(x.sx, y.sx), mix(x.sy, y.sy), mix(x.skew, y.skew));
    let (cos, sin) = (angle.cos(), angle.sin());
    [sx * cos, sx * sin, sy * (skew * cos - sin), sy * (skew * sin + cos), mix(x.tx, y.tx), mix(x.ty, y.ty)]
}

/// The output progress of the first animation of a pseudo-element at
/// `elapsed` seconds (`None`: it has no effect at that time), and whether
/// it is still running.
fn animation_at(animation: Option<&Animation>, elapsed: f32) -> (Option<f32>, bool) {
    let Some(a) = animation.filter(|a| a.name != "none") else { return (None, false) };
    let fills_before = matches!(a.fill_mode.as_str(), "backwards" | "both");
    let fills_after = matches!(a.fill_mode.as_str(), "forwards" | "both");
    // (A paused animation stays at its start.)
    let time = if a.paused { 0.0 } else { elapsed } - a.delay;
    let iterations = a.iterations.unwrap_or(f32::INFINITY);
    let duration = a.duration.max(0.0);
    let end = duration * iterations;
    let directed = |iteration: f32, fraction: f32| {
        let reverse = match a.direction.as_str() {
            "reverse" => true,
            "alternate" => iteration % 2.0 == 1.0,
            "alternate-reverse" => iteration % 2.0 == 0.0,
            _ => false,
        };
        crate::animations::timing_progress(&a.timing, if reverse { 1.0 - fraction } else { fraction })
    };
    if time < 0.0 {
        return (fills_before.then(|| directed(0.0, 0.0)), true);
    }
    if duration > 0.0 && time < end {
        let total = time / duration;
        return (Some(directed(total.floor(), total.fract())), true);
    }
    // After the active interval (a paused animation never gets here).
    let last = if duration > 0.0 { (iterations - 1.0).max(0.0).floor() } else { 0.0 };
    let fraction = if iterations.fract() == 0.0 { 1.0 } else { iterations.fract() };
    (fills_after.then(|| directed(last, fraction)), false)
}

impl Running {
    fn paint(&self, page: &Page) -> VtPaint {
        let elapsed = self.start.elapsed().as_secs_f32();
        let mut groups = Vec::with_capacity(self.groups.len());
        for (g, s) in self.groups.iter().zip(&self.styles.groups) {
            let new_geometry = g.new.as_ref().and_then(|n| geometry(page, n)).map(|own| local_of(g.parent.and_then(|p| frame_of(page, &self.groups, p, false)), own));
            let old_geometry = g.old_local;
            let (progress, _) = animation_at(s.group.animations.first().filter(|a| a.name.starts_with("-ua-view-transition-group-anim-")), elapsed);
            let (size, matrix) = match (old_geometry, new_geometry, progress) {
                (Some((os, om)), Some((ns, nm)), Some(p)) => ((os.0 + (ns.0 - os.0) * p, os.1 + (ns.1 - os.1) * p), lerp_matrix(om, nm, p)),
                (_, Some(n), _) => n,
                (Some(o), None, _) => o,
                (None, None, _) => ((0.0, 0.0), [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]),
            };
            // Author rules for the group's box, placement or transform win
            // over the user-agent ones, unless the animation controls them.
            let overridden = progress.is_none() && s.group.vt_author_box;
            let fade = |style: &Option<Rc<rabbithole_style::ComputedStyle>>, name: &str, rising: bool| {
                let a = style.as_ref().and_then(|st| st.animations.first()).filter(|a| a.name == name);
                // The UA keyframes give only one end (`from` 0 / `to` 0): the
                // other is the underlying `opacity` the author may have set
                // (CSS View Transitions 1 §3.2 default UA style sheet).
                let base = style.as_ref().map_or(1.0, |st| st.opacity);
                animation_at(a, elapsed).0.map(|p| if rising { base * p } else { base * (1.0 - p) })
            };
            groups.push(VtGroupPaint {
                parent: g.parent,
                children: s.children.clone(),
                group: s.group.clone(),
                pair: s.pair.clone(),
                old: s.old.clone(),
                new: s.new.clone(),
                size: (!overridden).then_some(size),
                matrix: (!overridden).then_some(matrix),
                old_snapshot: g.old.as_ref().map(|o| o.snapshot.clone()),
                new_node: g.new.as_ref().map(|n| n.node),
                new_backdrop: g.new.as_ref().is_some_and(|n| n.backdrop),
                old_opacity: fade(&s.old, "-ua-view-transition-fade-out", false),
                new_opacity: fade(&s.new, "-ua-view-transition-fade-in", true),
            });
        }
        VtPaint { root_style: self.styles.root.clone(), root_node: self.root, groups, hidden: self.hidden.clone(), hidden_backdrops: self.hidden_backdrops.clone(), opaque_canvas: page.frame_depth == 0 }
    }

    /// Whether any animation of the pseudo-element tree is still running.
    fn running(&self) -> bool {
        let elapsed = self.start.elapsed().as_secs_f32();
        let live = |a: Option<&Animation>| animation_at(a, elapsed).1;
        self.styles.groups.iter().any(|s| {
            live(s.group.animations.first())
                || live(s.pair.animations.first())
                || s.old.as_ref().is_some_and(|o| live(o.animations.first()))
                || s.new.as_ref().is_some_and(|n| live(n.animations.first()))
        }) || live(self.styles.root.animations.first())
    }
}

impl Engine {
    /// The pseudo-element tree to paint at this frame, while a transition animates.
    pub(crate) fn vt_paint(&self, page: &Page) -> Option<VtPaint> {
        page.anim.vt.as_ref()?.running.as_ref().map(|r| r.paint(page))
    }

    /// The style of a pseudo-element of the active transition (see
    /// `rabbithole_css::selector::vt_pseudo`): the group of the name it
    /// selects (the first one for `*`), `None` when no transition runs or
    /// has no such part.
    pub(crate) fn vt_pseudo_style(&self, page: &Page, atom: u16) -> Option<Rc<rabbithole_style::ComputedStyle>> {
        use rabbithole_css::selector::{vt_pseudo, VtKind};
        let r = page.anim.vt.as_ref()?.running.as_ref()?;
        let d = vt_pseudo(atom);
        if d.kind == VtKind::Root {
            return Some(r.styles.root.clone());
        }
        let i = r.groups.iter().position(|g| d.name.as_deref().map_or(true, |n| n == g.name))?;
        let s = &r.styles.groups[i];
        match d.kind {
            VtKind::Group => Some(s.group.clone()),
            VtKind::Children => s.children.clone(),
            VtKind::ImagePair => Some(s.pair.clone()),
            VtKind::Old => s.old.clone(),
            _ => s.new.clone(),
        }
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
            old.push(VtOld { name: n.name.clone(), classes: n.classes.clone(), snapshot: Rc::new(snapshot), parent: n.parent.clone(), frame: n.frame.clone(), matrix, size });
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
                    (frame.widths, frame.radius)
                }),
                name: g.name.clone(),
                group_classes: g.new.as_ref().map(|n| n.classes.clone()).or_else(|| g.old.as_ref().map(|o| o.classes.clone())).unwrap_or_default(),
                old: g.old.as_ref().map(|o| o.classes.clone()),
                new: g.new.as_ref().map(|n| n.classes.clone()),
                geometry: g.geometry,
            })
            .collect();
        let styles = vt_styles(page, root, &specs).ok_or("InvalidStateError: no root element style")?;
        page.anim.vt = Some(Box::new(VtState { old: Vec::new(), running: Some(Running { start: Instant::now(), groups, styles, specs, hidden, hidden_backdrops, root }) }));
        page.incr.dl_dirty = true;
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
        // Rules and classes may have changed since the last frame.
        if let Some((root, specs)) = page.anim.vt.as_ref().and_then(|s| s.running.as_ref()).map(|r| (r.root, r.specs.clone())) {
            self.flush_layout(page);
            if let Some(styles) = vt_styles(page, root, &specs) {
                if let Some(r) = page.anim.vt.as_mut().and_then(|s| s.running.as_mut()) {
                    r.styles = styles;
                }
            }
        }
        let running = page.anim.vt.as_ref().and_then(|s| s.running.as_ref()).is_some_and(Running::running);
        // The tree repaints at each frame.
        page.incr.dl_dirty = true;
        Ok(running)
    }

    /// Tear down: drop the pseudo-element tree and stop render suppression.
    pub(crate) fn vt_end(&self, page: &mut Page) {
        if page.anim.vt.take().is_some() {
            page.incr.dl_dirty = true;
        }
    }
}
