//! Engine side of same-document view transitions. The script crate drives the
//! state machine (`js/view_transitions.js`) and calls these hooks through
//! `HostEnv::view_transition`. This module captures the old and new state
//! (snapshots are the display items of the named elements, see
//! `rabbithole_layout::view_transition`), keeps the pseudo-element tree's
//! styles and runs the user-agent animations of the groups and images; the
//! page paints the tree over itself while the transition is active.

use std::collections::HashSet;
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
    name: String,
    classes: Vec<String>,
}

/// An element captured in the old state.
#[derive(Debug, Clone)]
pub(crate) struct VtOld {
    name: String,
    classes: Vec<String>,
    snapshot: Rc<VtSnapshot>,
    matrix: [f32; 6],
    size: (f32, f32),
}

#[derive(Debug)]
struct Group {
    name: String,
    old: Option<VtOld>,
    new: Option<Named>,
    /// The group's box size and transform to the viewport the style system
    /// was given (the new state's, else the old state's).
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
    root: NodeId,
}

/// The view transition of a page.
#[derive(Debug, Default)]
pub(crate) struct VtState {
    old: Vec<VtOld>,
    running: Option<Running>,
}

/// The names of the rendered elements, in paint order, with the root element
/// named by its `view-transition-name` (`root` by default). `Err` on a
/// duplicate name.
fn collect_names(page: &Page) -> Result<Vec<Named>, String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for node in page.doc.descendants(Document::ROOT) {
        if page.doc.tag(node).is_none() {
            continue;
        }
        let Some(style) = page.styles.get(node) else { continue };
        let Some(name) = rabbithole_style::props::keyword_props::computed(style, "view-transition-name") else { continue };
        // (A fragmented element is not captured.)
        if name == "none" || page.layout.box_in_document(&page.doc, node).is_none() || page.fragment_boxes(node).len() > 1 {
            continue;
        }
        let name = match name.as_str() {
            "auto" | "match-element" => format!("-ua-auto-{}", node),
            _ => name,
        };
        if !seen.insert(name.clone()) {
            return Err(format!("InvalidStateError: Transition was aborted because of invalid state: duplicate view-transition-name '{name}'"));
        }
        let classes = match rabbithole_style::props::keyword_props::computed(style, "view-transition-class") {
            Some(c) if c != "none" => c.split_whitespace().map(str::to_string).collect(),
            _ => Vec::new(),
        };
        out.push(Named { node, name, classes });
    }
    // The groups follow the paint order of their elements, not the tree
    // order (CSS View Transitions 1 §4.3 "capture the old state").
    let mut keyed: Vec<_> = out.into_iter().map(|n| (page.layout.paint_order_key(&page.doc, n.node), n)).collect();
    keyed.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(keyed.into_iter().map(|(_, n)| n).collect())
}

/// The styles of the pseudo-element tree for `specs` (see
/// `StyleEngine::view_transition_styles`).
fn vt_styles(page: &Page, root: NodeId, specs: &[VtGroupSpec]) -> Option<VtStyles> {
    let se = page.incr.style_engine()?;
    let opts = rabbithole_style::StyleOptions { state: &page.state, resolve_url: &crate::resolve_url, document_base: &page.base_url.to_string() };
    se.view_transition_styles(&page.doc, &opts, &page.styles, root, specs)
}

/// The size and the viewport transform of the border box of `node`.
fn geometry(page: &Page, node: NodeId) -> Option<((f32, f32), [f32; 6])> {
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
            let new_geometry = g.new.as_ref().and_then(|n| geometry(page, n.node));
            let old_geometry = g.old.as_ref().map(|o| (o.size, o.matrix));
            let (progress, _) = animation_at(s.group.animations.first().filter(|a| a.name.starts_with("-ua-view-transition-group-anim-")), elapsed);
            let (size, matrix) = match (old_geometry, new_geometry, progress) {
                (Some((os, om)), Some((ns, nm)), Some(p)) => ((os.0 + (ns.0 - os.0) * p, os.1 + (ns.1 - os.1) * p), lerp_matrix(om, nm, p)),
                (_, Some(n), _) => n,
                (Some(o), None, _) => o,
                (None, None, _) => ((0.0, 0.0), [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]),
            };
            // Author rules for the group's box and transform win over the
            // user-agent ones, unless the animation controls them.
            let overridden = progress.is_none() && g.geometry.is_some_and(|((w, h), m)| {
                let gs = &s.group;
                let ours = rabbithole_style::vt_group_transform(w, h, m);
                let theirs = rabbithole_style::transform_matrix(&gs.transform_ops(), w, h, gs.font_size);
                let near = |a: f32, b: f32| (a - b).abs() < 1e-3;
                !(matches!(gs.width, rabbithole_style::Length::Px(x) if near(x, w))
                    && matches!(gs.height, rabbithole_style::Length::Px(y) if near(y, h))
                    && ours.iter().zip(theirs.iter()).all(|(a, b)| near(*a, *b)))
            });
            let fade = |style: &Option<Rc<rabbithole_style::ComputedStyle>>, name: &str, rising: bool| {
                let a = style.as_ref().and_then(|st| st.animations.first()).filter(|a| a.name == name);
                // The UA keyframes give only one end (`from` 0 / `to` 0): the
                // other is the underlying `opacity` the author may have set
                // (CSS View Transitions 1 §3.2 default UA style sheet).
                let base = style.as_ref().map_or(1.0, |st| st.opacity);
                animation_at(a, elapsed).0.map(|p| if rising { base * p } else { base * (1.0 - p) })
            };
            groups.push(VtGroupPaint {
                group: s.group.clone(),
                pair: s.pair.clone(),
                old: s.old.clone(),
                new: s.new.clone(),
                size: (!overridden).then_some(size),
                matrix: (!overridden).then_some(matrix),
                old_snapshot: g.old.as_ref().map(|o| o.snapshot.clone()),
                new_node: g.new.as_ref().map(|n| n.node),
                old_opacity: fade(&s.old, "-ua-view-transition-fade-out", false),
                new_opacity: fade(&s.new, "-ua-view-transition-fade-in", true),
            });
        }
        VtPaint { root_style: self.styles.root.clone(), root_node: self.root, groups, hidden: self.hidden.clone() }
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
            VtKind::ImagePair => Some(s.pair.clone()),
            VtKind::Old => s.old.clone(),
            _ => s.new.clone(),
        }
    }

    /// Capture the old state: flush style and layout, collect the named elements.
    pub(crate) fn vt_capture_old(&self, page: &mut Page) -> Result<(), String> {
        self.flush_layout(page);
        let names = collect_names(page)?;
        let Some(root) = page.doc.html_element() else { return Ok(()) };
        let hidden: HashSet<NodeId> = names.iter().map(|n| n.node).collect();
        let nodes: Vec<NodeId> = names.iter().map(|n| n.node).collect();
        let snaps = self.vt_snapshots(page, root, &hidden, &nodes);
        let mut old = Vec::new();
        for (n, snap) in names.iter().zip(snaps) {
            let (Some(snapshot), Some((size, matrix))) = (snap, geometry(page, n.node)) else { continue };
            old.push(VtOld { name: n.name.clone(), classes: n.classes.clone(), snapshot: Rc::new(snapshot), matrix, size });
        }
        page.anim.vt = Some(Box::new(VtState { old, running: None }));
        Ok(())
    }

    /// Capture the new state and start the pseudo-element animations.
    pub(crate) fn vt_capture_new(&self, page: &mut Page) -> Result<(), String> {
        self.flush_layout(page);
        let names = collect_names(page)?;
        let Some(root) = page.doc.html_element() else { return Ok(()) };
        let old = page.anim.vt.as_mut().map(|s| std::mem::take(&mut s.old)).unwrap_or_default();
        // The old elements in order, then the names only the new state has.
        let mut groups: Vec<Group> = old.into_iter().map(|o| Group { name: o.name.clone(), old: Some(o), new: None, geometry: None }).collect();
        for n in &names {
            match groups.iter_mut().find(|g| g.name == n.name) {
                Some(g) => g.new = Some(n.clone()),
                None => groups.push(Group { name: n.name.clone(), old: None, new: Some(n.clone()), geometry: None }),
            }
        }
        for g in &mut groups {
            g.geometry = g.new.as_ref().and_then(|n| geometry(page, n.node)).or_else(|| g.old.as_ref().map(|o| (o.size, o.matrix)));
        }
        let hidden: HashSet<NodeId> = names.iter().map(|n| n.node).collect();
        let specs: Vec<VtGroupSpec> = groups
            .iter()
            .map(|g| VtGroupSpec {
                name: g.name.clone(),
                group_classes: g.new.as_ref().map(|n| n.classes.clone()).or_else(|| g.old.as_ref().map(|o| o.classes.clone())).unwrap_or_default(),
                old: g.old.as_ref().map(|o| o.classes.clone()),
                new: g.new.as_ref().map(|n| n.classes.clone()),
                geometry: g.geometry,
            })
            .collect();
        let styles = vt_styles(page, root, &specs).ok_or("InvalidStateError: no root element style")?;
        page.anim.vt = Some(Box::new(VtState { old: Vec::new(), running: Some(Running { start: Instant::now(), groups, styles, specs, hidden, root }) }));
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
                if page.layout.box_in_document(&page.doc, n.node).is_none() {
                    Some("a captured element is no longer rendered")
                } else if page.fragment_boxes(n.node).len() > 1 {
                    Some("a captured element is fragmented")
                } else {
                    None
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
