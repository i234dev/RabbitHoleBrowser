//! Pointer (mouse) interaction shared by every embedder (GUI, CLI, MCP,
//! tests): hit testing at viewport coordinates, the DOM event sequence
//! (`pointerover`/`mouseenter`/`mousemove`/`pointerdown`/`mousedown`/focus/
//! `pointerup`/`mouseup`/`click`) and the activation behaviour that follows
//! an uncancelled click (links, submit/reset buttons, checkboxes and radios,
//! labels, `<details>`/`<summary>`).

use rabbithole_dom::{BoundaryPoint, Document, NodeId};
use rabbithole_net::Url;
use rabbithole_script::{buttons_mask, AuxWindowOpen, EventDetail, EventInit, HostEnv, Navigable, NO_BUTTON};
use rabbithole_style::{Display, Position, ReadingFlow, Visibility};

use crate::forms::{control_kind, set_attr, ControlKind};
use crate::select::SelectStart;
use crate::scripting::{plain_init, EngineEnv, ScriptOutcome};
use crate::{Engine, Page};

/// Keyboard modifiers held during a pointer event.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub meta: bool,
}

/// Mouse buttons (DOM `MouseEvent.button` numbering).
pub const BUTTON_PRIMARY: u8 = 0;
pub const BUTTON_AUXILIARY: u8 = 1;
pub const BUTTON_SECONDARY: u8 = 2;

const SELECTION_DRAG_DISTANCE: f32 = 4.0;

#[derive(Debug, Clone)]
struct SelectionPress {
    contain: Option<NodeId>,
    focus: Option<NodeId>,
    document: rabbithole_dom::DocumentWeak,
}

/// Pointer state kept per page.
#[derive(Debug, Clone, Default)]
pub struct PointerState {
    pub(crate) controls: crate::control_input::ControlInput,
    /// Where a key left the caret.
    pub(crate) caret_place: Option<crate::caret_keys::CaretPlace>,
    /// The word an on-screen keyboard is composing.
    pub(crate) composition: Option<crate::ime::Composition>,
    /// Element under the pointer (target of the last move).
    pub hover: Option<NodeId>,
    /// Elements that received `mouseenter`/`pointerenter` for the current
    /// over target, innermost first.
    enter_chain: Vec<NodeId>,
    /// Last viewport position of the pointer, for hover refreshes after
    /// the layout or tree changes under a still pointer.
    pub(crate) last_pos: Option<(f32, f32)>,
    /// What the last frame-driven refresh looked at: layout generation,
    /// scroll offset and the over target's state. The next one only hit-tests
    /// when it differs.
    refresh_key: Option<(u64, u32, u32, bool, u64)>,
    /// Bumped by every element scroll-offset change.
    pub scroll_gen: u64,
    /// Hit-tests done by frame-driven refreshes (idle frames do none).
    pub frame_refreshes: u32,
    /// Element of the last press: keyboard scrolling starts there when
    /// nothing is focused (browsers' "scroll target").
    pub scroll_target: Option<NodeId>,
    /// Where the steps of the user's scroll in progress start.
    pub(crate) scroll_from: Option<crate::userscroll::ScrollFrom>,
    /// Where the next Tab search starts after a non-focusable click.
    pub(crate) sequential_focus_start: Option<NodeId>,
    /// Target and button of the press in progress.
    pub down: Option<(NodeId, u8)>,
    /// Bitmask of the buttons held down.
    pub(crate) buttons: u8,
    /// Keyboard modifiers at the last pointer or key input.
    pub(crate) modifiers: Modifiers,
    /// Presses on an anonymous summary, whose events target its details host.
    details_summary_press: bool,
    summary_space_press: Option<NodeId>,
    /// A physical mouse press can remain active after its hit node is removed.
    pub(crate) pressed: bool,
    pub(crate) capture: Option<NodeId>,
    /// The open popover related to the initial press (None for an outside press).
    popover_press: Option<NodeId>,
    /// The open dialog related to the initial press.
    dialog_press: Option<NodeId>,
    /// `pointerdown` was cancelled: compatibility mouse events
    /// (`mousedown`/`mouseup`) are suppressed until release.
    pub suppress_mouse: bool,
    /// The last user input was a pointer press (not the keyboard): focus
    /// it moves matches `:focus-visible` only on text-entry controls.
    /// Embedders clear it on key presses.
    pub pointer_modality: bool,
    /// Iframe under the pointer (its document got the last move).
    pub frame_hover: Option<NodeId>,
    /// Iframe the press in progress started in.
    pub frame_press: Option<NodeId>,
    primary_press_at: Option<(f32, f32)>,
    selection_press: Option<SelectionPress>,
    dragged: bool,
    /// Touch input drives this page (set once by the embedder, Android
    /// only): moves and leaves only update `:hover`, and presses and
    /// releases fire the compatibility mouse events of a tap, never
    /// pointer events (those come from [`Engine::touch`]).
    pub touch_compat: bool,
    /// The browser is clicking by itself: links open no tabs.
    pub(crate) automatic: bool,
    /// The browser clicks a consent dialog: what it ticks is not the user's.
    pub(crate) by_browser: bool,
    /// The element the last compatibility `mouseover` went to.
    compat_over: Option<NodeId>,
    pub(crate) touch: crate::touch::TouchState,
    pub(crate) touch_action_cache: std::cell::Cell<Option<(u64, bool)>>,
    pub(crate) touch_areas_cache: crate::touch::TouchAreasCache,
}

impl PointerState {
    pub(crate) fn tracks_capture(&self, doc: &Document) -> bool {
        self.capture.is_some() || doc.pending_pointer_capture().is_some()
    }
}

fn related_dialog(page: &Page, target: NodeId, x: f32, y: f32) -> Option<NodeId> {
    let mut node = Some(target);
    while let Some(candidate) = node {
        if page.doc.is_element(candidate, "dialog") && page.doc.attr(candidate, "open").is_some() {
            if candidate != target || !page.doc.is_modal(candidate)
                || page.layout_rect_of(candidate).is_some_and(|rect| rect.contains(x + page.page_scroll.0, y + page.page_scroll.1)) {
                return Some(candidate);
            }
            // A modal's backdrop is hit-tested as the dialog, even though
            // a click on it is outside for the dismissal algorithm.
            return None;
        }
        node = page.doc.flat_parent(candidate);
    }
    None
}

pub(crate) fn pointer_target(page: &Page, x: f32, y: f32) -> Option<NodeId> {
    page.node_at_viewport(x, y).or_else(|| {
        if !(0.0..page.viewport.width).contains(&x) || !(0.0..page.viewport.height).contains(&y) {
            return None;
        }
        // A blank part of the viewport can have no painted hit region.
        // A showing top layer still receives the pointer interaction.
        if let Some((dialog, _)) = page.doc.last_open_dialog() {
            if page.doc.is_modal(dialog) { return Some(Document::ROOT); }
            if page.doc.dialog_closed_by(dialog) == "any" { return page.doc.html_element(); }
        }
        if page.doc.light_dismiss_popovers().next().is_some() {
            return page.doc.html_element();
        }
        None
    })
}

#[derive(Clone, Copy)]
enum ClickTarget {
    Element(NodeId),
    DefaultSummary(NodeId),
}

/// What the embedder should do after a click.
#[derive(Debug, Clone, PartialEq)]
pub enum ClickAction {
    None,
    /// Follow a link. `new_tab` for modifier clicks and `target=_blank`.
    /// `referrer_policy` is the link's own, over the document's.
    Navigate { url: Url, new_tab: bool, referrer_policy: Option<rabbithole_net::ReferrerPolicy> },
    /// Submit a form (the embedder dispatches `submit` and navigates).
    Submit { form: NodeId, submitter: Option<NodeId> },
    /// Focus / start editing a text control or open a `<select>` (e.g. a
    /// click on its `<label>`).
    FocusControl(NodeId),
    /// The page changed in place (checkbox toggled, details opened, form
    /// reset): repaint.
    Changed,
}

/// A link's `rel=noreferrer`, else its `referrerpolicy`.
pub(crate) fn link_referrer_policy(doc: &rabbithole_dom::Document, a: NodeId) -> Option<rabbithole_net::ReferrerPolicy> {
    if doc.attr(a, "rel").is_some_and(|r| r.split_ascii_whitespace().any(|t| t.eq_ignore_ascii_case("noreferrer"))) {
        return Some(rabbithole_net::ReferrerPolicy::NoReferrer);
    }
    doc.attr(a, "referrerpolicy").and_then(rabbithole_net::ReferrerPolicy::parse)
}

/// Result of a button press.
#[derive(Debug, Default)]
pub struct PointerDown {
    pub target: Option<NodeId>,
    /// `mousedown` (or `pointerdown`) was cancelled: no focus change, no
    /// text selection.
    pub prevented: bool,
    /// The embedder should suppress the default menu for a secondary press.
    pub context_menu_prevented: bool,
    pub outcome: ScriptOutcome,
}

/// Result of a button release.
#[derive(Debug)]
pub struct PointerUp {
    pub target: Option<NodeId>,
    /// Element the `click` was dispatched to (None: no click).
    pub clicked: Option<NodeId>,
    pub action: ClickAction,
    pub outcome: ScriptOutcome,
}

impl ScriptOutcome {
    /// Fold the side effects of a later dispatch into this one.
    pub fn merge(&mut self, o: ScriptOutcome) {
        self.relayout |= o.relayout;
        if self.navigation.is_none() {
            self.navigation = o.navigation;
        }
        self.new_windows.extend(o.new_windows);
        self.dialogs.extend(o.dialogs);
        if o.scroll_to.is_some() {
            self.scroll_to = o.scroll_to;
        }
        self.visual_to = o.visual_to.or(self.visual_to);
    }
}

rabbithole_tls::thread_local! {
    /// Bitmask of the mouse buttons held down (`MouseEvent.buttons`).
    static PRESSED_BUTTONS: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

fn set_pressed_buttons(mask: u8) {
    PRESSED_BUTTONS.with(|b| b.set(mask));
}

fn mouse(x: f32, y: f32, button: u8, m: Modifiers, bubbles: bool, cancelable: bool) -> EventInit {
    EventInit {
        bubbles,
        cancelable,
        detail: Some(EventDetail::Mouse { x, y, button, buttons: PRESSED_BUTTONS.with(|b| b.get()), ctrl: m.ctrl, shift: m.shift, alt: m.alt, meta: m.meta }),
    }
}

/// A click or auxclick with its consecutive-click count; 0 marks one that no
/// pointing device made (keyboard activation).
fn counted_mouse(x: f32, y: f32, button: u8, m: Modifiers, count: u8) -> EventInit {
    if count == 1 { return mouse(x, y, button, m, true, true); }
    EventInit { bubbles: true, cancelable: true, detail: Some(EventDetail::MouseClick {
        x, y, button, buttons: PRESSED_BUTTONS.with(|b| b.get()), ctrl: m.ctrl, shift: m.shift, alt: m.alt, meta: m.meta, count,
    }) }
}

/// Inclusive ancestors of `n`, innermost first.
pub(crate) fn chain(doc: &Document, n: NodeId) -> Vec<NodeId> {
    let mut v = vec![n];
    let mut cur = doc.parent(n);
    while let Some(p) = cur {
        if p == Document::ROOT {
            break;
        }
        v.push(p);
        cur = doc.parent(p);
    }
    v
}

pub(crate) fn is_disabled_control(doc: &Document, n: NodeId) -> bool {
    if matches!(doc.tag(n), Some("button" | "input" | "select" | "textarea" | "option" | "optgroup" | "fieldset")) && doc.attr(n, "disabled").is_some() {
        return true;
    }
    if !matches!(doc.tag(n), Some("button" | "input" | "select" | "textarea")) {
        return false;
    }
    let mut ancestor = doc.parent(n);
    while let Some(a) = ancestor {
        if doc.is_element(a, "fieldset") && doc.attr(a, "disabled").is_some() {
            let legend = doc.child_elements(a).find(|&c| doc.is_element(c, "legend"));
            let in_first_legend = legend.is_some_and(|legend| doc.ancestor_or_self(n, |c| c == legend).is_some());
            if !in_first_legend {
                return true;
            }
        }
        ancestor = doc.parent(a);
    }
    false
}

/// Can the element receive focus from a click?
pub fn is_focusable(doc: &Document, n: NodeId) -> bool {
    let Some(el) = doc.element(n) else { return false };
    if is_disabled_control(doc, n) || doc.is_inert(n) {
        return false;
    }
    match el.tag.as_str() {
        "a" | "area" if el.attr("href").is_some() => true,
        "button" | "select" | "textarea" | "iframe" | "summary" => true,
        "input" => !el.attr("type").map(|t| t.eq_ignore_ascii_case("hidden")).unwrap_or(false),
        _ => doc.explicit_tab_index(n).is_some() || el.attr("contenteditable").map(|v| !v.eq_ignore_ascii_case("false")).unwrap_or(false),
    }
}

fn owns_focus_scope(doc: &Document, node: NodeId) -> bool {
    doc.shadow_root(node).is_some() || doc.is_element(node, "slot") && doc.containing_shadow_root(node).is_some()
}

fn shadow_delegates_focus(doc: &Document, node: NodeId) -> bool {
    doc.shadow_root(node).and_then(|root| doc.shadow_info.get(&root)).is_some_and(|info| info.delegates_focus)
}

fn focus_rank(index: i32) -> (bool, i32) {
    (index <= 0, index.max(0))
}

struct FocusCandidate {
    rank: (bool, i32),
    node: NodeId,
    include: bool,
    enter_scope: bool,
}

#[derive(Default)]
struct PopoverFocusScopes {
    parents: std::collections::HashMap<NodeId, NodeId>,
    children: std::collections::HashMap<NodeId, Vec<NodeId>>,
}

impl PopoverFocusScopes {
    fn new(doc: &Document) -> Self {
        let mut scopes = Self::default();
        for &popover in &doc.top_layer {
            let Some(source) = doc.popover_invoker(popover) else { continue };
            if !doc.is_connected(source) || doc.is_inert(source) { continue; }
            // An unassigned source cannot participate in focus navigation.
            // Reject a link if it would make a popover its own ancestor.
            let chain = std::iter::successors(Some(source), |&node| scopes.parent(doc, node));
            if !chain.take_while(|&node| node != popover).any(|node| node == Document::ROOT) {
                continue;
            }
            scopes.parents.insert(popover, source);
            scopes.children.entry(source).or_default().push(popover);
        }
        if scopes.children.values().any(|children| children.len() > 1) {
            let order: std::collections::HashMap<_, _> = doc.shadow_including_descendants(Document::ROOT)
                .into_iter().enumerate().map(|(index, node)| (node, index)).collect();
            for children in scopes.children.values_mut() {
                children.sort_by_key(|node| order.get(node).copied().unwrap_or(usize::MAX));
            }
        }
        scopes
    }

    fn parent(&self, doc: &Document, node: NodeId) -> Option<NodeId> {
        self.parents.get(&node).copied().or_else(|| doc.flat_parent(node))
    }

    fn flat_children(&self, doc: &Document, node: NodeId) -> Vec<NodeId> {
        let mut children = doc.flat_children(node);
        if !self.parents.is_empty() {
            children.retain(|node| !self.parents.contains_key(node));
        }
        children
    }

    fn popovers(&self, source: NodeId) -> &[NodeId] {
        self.children.get(&source).map_or(&[], Vec::as_slice)
    }
}

impl Page {
    /// Local sequential-focus candidates, with positive tabindex values first.
    /// Hidden and inert subtrees do not enter the keyboard navigation order.
    pub fn sequential_focus_order(&self) -> Vec<NodeId> {
        self.sequential_focus_order_with(&PopoverFocusScopes::new(&self.doc))
    }

    fn sequential_focus_order_with(&self, popovers: &PopoverFocusScopes) -> Vec<NodeId> {
        if popovers.parents.is_empty() && self.doc.shadow_roots.is_empty() && !self.styles.any_reading_flow {
            let mut candidates: Vec<_> = self.doc.descendants(Document::ROOT)
                .filter_map(|node| self.sequential_tab_index(node).map(|index| (focus_rank(index), node))).collect();
            candidates.sort_by_key(|&(rank, _)| rank);
            return candidates.into_iter().map(|(_, node)| node).collect();
        }

        self.sequential_focus_scope(Document::ROOT, popovers)
    }

    fn reading_flow(&self, node: NodeId) -> Option<ReadingFlow> {
        let style = self.styles.get(node)?;
        style.reading_flow.applies(style.display).then_some(style.reading_flow)
    }

    fn focusable_reading_flow_wrapper(&self, node: NodeId) -> bool {
        self.doc.explicit_tab_index(node).is_some_and(|index| index >= 0)
            && self.styles.get(node).is_some_and(|style| style.visibility == Visibility::Visible)
            && !self.doc.is_inert(node) && !shadow_delegates_focus(&self.doc, node)
    }

    fn focus_scope_owner(&self, node: NodeId) -> bool {
        owns_focus_scope(&self.doc, node) || self.styles.any_reading_flow && self.reading_flow(node).is_some()
    }

    // Ordinary tabindex ranking is local to each focus scope. A reading
    // flow container orders whole item scopes, each with its own local rank.
    fn local_focus_scope(&self, owner: NodeId, popovers: &PopoverFocusScopes) -> Vec<FocusCandidate> {
        if let Some(flow) = self.reading_flow(owner) {
            return self.reading_flow_scope(owner, flow, popovers);
        }
        self.local_focus_candidates(popovers.flat_children(&self.doc, owner), popovers)
    }

    fn local_focus_candidates(&self, mut walk: Vec<NodeId>, popovers: &PopoverFocusScopes) -> Vec<FocusCandidate> {
        let doc = &self.doc;
        walk.reverse();
        let mut candidates = Vec::new();
        while let Some(node) = walk.pop() {
            let scope = self.focus_scope_owner(node);
            let focusable = self.sequential_tab_index(node).is_some();
            let index = doc.explicit_tab_index(node).unwrap_or(0);
            if scope || !popovers.popovers(node).is_empty() {
                if index >= 0 {
                    candidates.push(FocusCandidate {
                        rank: focus_rank(index),
                        node,
                        include: focusable && !shadow_delegates_focus(doc, node),
                        enter_scope: scope,
                    });
                }
            } else if focusable {
                candidates.push(FocusCandidate { rank: focus_rank(index), node, include: true, enter_scope: false });
            }
            if !scope {
                walk.extend(popovers.flat_children(doc, node).into_iter().rev());
            }
        }
        candidates.sort_by_key(|candidate| candidate.rank);
        candidates
    }

    fn reading_flow_scope(&self, owner: NodeId, flow: ReadingFlow, popovers: &PopoverFocusScopes) -> Vec<FocusCandidate> {
        let doc = &self.doc;
        let mut walk = doc.flat_child_elements(owner);
        walk.reverse();
        let mut items = Vec::new();
        while let Some(node) = walk.pop() {
            if popovers.parents.contains_key(&node) { continue; }
            let Some(style) = self.styles.get(node) else { continue };
            if style.display == Display::None {
                continue;
            }
            if owns_focus_scope(doc, node) && doc.explicit_tab_index(node).is_some_and(|index| index < 0) {
                continue;
            }
            if style.display == Display::Contents {
                // Slots and other boxless wrappers expose their composed
                // children as items in the same CSS formatting context.
                walk.extend(doc.flat_child_elements(node).into_iter().rev());
                continue;
            }
            let order_modified = flow != ReadingFlow::SourceOrder;
            let positioned = order_modified && matches!(style.position, Position::Absolute | Position::Fixed);
            let order = if order_modified && !positioned { style.order } else { 0 };
            items.push(((positioned, style.reading_order, order), node));
        }
        items.sort_by_key(|&(rank, _)| rank);

        let mut candidates = Vec::new();
        let mut seen_wrappers = std::collections::HashSet::new();
        for (_, node) in items {
            let mut contents = Vec::new();
            let mut ancestor = doc.flat_parent(node).filter(|&node| node != owner);
            while let Some(wrapper) = ancestor {
                if !seen_wrappers.insert(wrapper) {
                    break;
                }
                let include = self.focusable_reading_flow_wrapper(wrapper);
                if include || !popovers.popovers(wrapper).is_empty() {
                    contents.push((wrapper, include));
                }
                ancestor = doc.flat_parent(wrapper).filter(|&node| node != owner);
            }
            for (wrapper, include) in contents.into_iter().rev() {
                candidates.push(FocusCandidate { rank: focus_rank(0), node: wrapper, include, enter_scope: false });
            }
            candidates.push(FocusCandidate {
                rank: focus_rank(0),
                node,
                include: self.sequential_tab_index(node).is_some() && !shadow_delegates_focus(doc, node),
                enter_scope: true,
            });
        }
        candidates
    }

    fn sequential_focus_scope(&self, owner: NodeId, popovers: &PopoverFocusScopes) -> Vec<NodeId> {
        let mut pending = self.local_focus_scope(owner, popovers);
        pending.reverse();
        pending.extend(self.local_focus_candidates(popovers.popovers(owner).to_vec(), popovers).into_iter().rev());
        let mut candidates = Vec::new();
        while let Some(FocusCandidate { node, include, enter_scope, .. }) = pending.pop() {
            if include {
                candidates.push(node);
            }
            if enter_scope {
                pending.extend(self.local_focus_scope(node, popovers).into_iter().rev());
            }
            if !popovers.popovers(node).is_empty() && self.doc.explicit_tab_index(node).unwrap_or(0) >= 0 {
                pending.extend(self.local_focus_candidates(popovers.popovers(node).to_vec(), popovers).into_iter().rev());
            }
        }
        candidates
    }

    /// The next or previous candidate in the current page's focus order.
    pub fn next_sequential_focus(&self, current: Option<NodeId>, forward: bool) -> Option<NodeId> {
        let current = current.or_else(|| self.pointer.sequential_focus_start.filter(|&node| {
            node < self.doc.node_count() && self.doc.is_connected(node)
        }));
        let popovers = PopoverFocusScopes::new(&self.doc);
        let mut candidates = self.sequential_focus_order_with(&popovers);
        self.one_stop_per_radio_group(&mut candidates, current, forward);
        let position = current.and_then(|node| candidates.iter().position(|&n| n == node));
        if position.is_none() {
            if let Some(next) = current.and_then(|node| self.focus_after_dom_position(node, forward, &popovers)) {
                return Some(next);
            }
        }
        if candidates.is_empty() {
            return None;
        }
        let index = match (position, forward) {
            (Some(p), true) => (p + 1) % candidates.len(),
            (Some(p), false) => (p + candidates.len() - 1) % candidates.len(),
            (None, true) => 0,
            (None, false) => candidates.len() - 1,
        };
        Some(candidates[index])
    }

    /// A script can focus an area omitted from the sequential order. Use
    /// tree order from that area, finishing its current focus scopes before
    /// leaving them. An unrelated scope with negative tabindex stays closed.
    fn focus_after_dom_position(&self, current: NodeId, forward: bool, popovers: &PopoverFocusScopes) -> Option<NodeId> {
        let doc = &self.doc;
        if current >= doc.node_count() {
            return None;
        }
        let current_ancestors: Vec<_> = std::iter::successors(Some(current), |&node| popovers.parent(doc, node)).collect();
        let mut walk = vec![Document::ROOT];
        let mut found = false;
        let mut previous = None;
        while let Some(node) = walk.pop() {
            let focusable = || self.sequential_tab_index(node).is_some() && !shadow_delegates_focus(doc, node);
            if self.focus_scope_owner(node) && !current_ancestors.contains(&node) {
                if doc.explicit_tab_index(node).is_some_and(|index| index < 0) || forward && !found {
                    continue;
                }
                // Enter a different scope through its ordinary sequential end.
                let owner = focusable().then_some(node);
                if forward {
                    if let Some(first) = owner.or_else(|| self.sequential_focus_scope(node, popovers).first().copied()) {
                        return Some(first);
                    }
                } else {
                    previous = self.sequential_focus_scope(node, popovers).last().copied().or(owner).or(previous);
                }
                continue;
            }
            if node == current {
                if !forward {
                    return previous;
                }
                found = true;
            } else if focusable() {
                if found {
                    return Some(node);
                }
                previous = Some(node);
            }
            walk.extend(popovers.flat_children(doc, node).into_iter().rev());
            if doc.explicit_tab_index(node).unwrap_or(0) >= 0 || current_ancestors.contains(&node) {
                walk.extend(popovers.popovers(node).iter().rev().copied());
            }
        }
        None
    }

    fn sequential_tab_index(&self, n: NodeId) -> Option<i32> {
        let index = self.doc.explicit_tab_index(n).unwrap_or(0);
        (index >= 0 && self.rendered_focusable(n)).then_some(index)
    }

    pub(crate) fn rendered_focusable(&self, n: NodeId) -> bool {
        let doc = &self.doc;
        let Some(style) = self.styles.get(n) else { return false };
        let focusable = is_focusable(doc, n)
            || doc.has_default_details_summary(n) && !(style.content_visibility_hidden && !style.content_visibility_auto) && !doc.is_inert(n);
        focusable && style.display != Display::Contents && self.focus_target_is_rendered(n)
    }

    pub(crate) fn focus_target_is_rendered(&self, n: NodeId) -> bool {
        let doc = &self.doc;
        let Some(style) = self.styles.get(n) else { return false };
        if style.visibility != Visibility::Visible || style.display == Display::None {
            return false;
        }
        if style.display == Display::Contents {
            // Reading-flow keeps eligible boxless item wrappers in its
            // focus order. They can retain focus without their own box.
            if !self.styles.any_reading_flow || !self.focusable_reading_flow_wrapper(n) {
                return false;
            }
            let owner = std::iter::successors(doc.flat_parent(n), |&node| doc.flat_parent(node))
                .find(|&node| !self.styles.get(node).is_some_and(|style| style.display == Display::Contents));
            if owner.and_then(|node| self.reading_flow(node)).is_none() {
                return false;
            }
        }
        let mut child = n;
        while let Some(parent) = doc.flat_parent(child) {
            if parent == Document::ROOT {
                return true;
            }
            if self.styles.get(parent).is_some_and(|s| s.display == Display::None || s.content_visibility_hidden && !s.content_visibility_auto) {
                return false;
            }
            if doc.is_element(parent, "details") && doc.attr(parent, "open").is_none() {
                let summary = doc.child_elements(parent).find(|&c| doc.is_element(c, "summary"));
                if summary != Some(child) {
                    return false;
                }
            }
            child = parent;
        }
        false
    }

    pub(crate) fn document_autofocus_target(&self, node: NodeId) -> Option<NodeId> {
        let doc = &self.doc;
        if !doc.is_connected(node) || !doc.has_autofocus_attribute(node) {
            return None;
        }
        // Dialog and popover autofocus is scoped to the element's own
        // focusing steps, including when a candidate is inside its shadow.
        let mut ancestor = Some(node);
        while let Some(node) = ancestor {
            if doc.element(node).is_some_and(|el| el.ns == rabbithole_dom::Namespace::Html
                && (el.tag == "dialog" || el.attr("popover").is_some()))
            {
                return None;
            }
            ancestor = doc.parent(node).or_else(|| doc.shadow_host(node));
        }
        let rendered = |child| self.rendered_focusable(child);
        if shadow_delegates_focus(doc, node) {
            doc.shadow_focus_delegate(node, &rendered)
        } else {
            rendered(node).then_some(node)
        }
    }

    fn click_focus_target(&self, target: NodeId) -> Option<NodeId> {
        let doc = &self.doc;
        if doc.shadow_roots.is_empty() {
            return chain(doc, target).into_iter().find(|&node| is_focusable(doc, node));
        }
        let mut ancestor = Some(target);
        while let Some(node) = ancestor {
            if shadow_delegates_focus(doc, node) {
                if let Some(focused) = self.state.focused.filter(|&focused| doc.is_shadow_including_inclusive_ancestor(node, focused)) {
                    return Some(focused);
                }
                if let Some(delegate) = doc.shadow_focus_delegate(node, &|child| self.rendered_focusable(child)) {
                    return Some(delegate);
                }
            } else if self.rendered_focusable(node) {
                return Some(node);
            }
            ancestor = doc.flat_parent(node);
            // Slotted editable text belongs to its light-tree editing host.
            if ancestor.is_some_and(|parent| doc.parent(node) != Some(parent) && doc.is_element(parent, "slot")) {
                if let Some(editor) = doc.editing_host(target).filter(|&editor| self.rendered_focusable(editor)) {
                    return Some(editor);
                }
            }
        }
        None
    }

    fn hits_default_summary(&self, node: NodeId, x: f32, y: f32) -> bool {
        self.doc.has_default_details_summary(node)
            && self.display_list.hits.hits_details_summary(node, x, y, self.page_scroll)
    }
}

/// Does the element take typed text (so focusing it by any means shows a
/// focus indicator, `:focus-visible`)?
pub fn is_text_entry(doc: &Document, n: NodeId) -> bool {
    match doc.tag(n) {
        Some("textarea") => true,
        Some("input") => !matches!(
            doc.attr(n, "type").map(|t| t.to_ascii_lowercase()).as_deref(),
            Some("button" | "submit" | "reset" | "checkbox" | "radio" | "image" | "file" | "hidden" | "range" | "color")
        ),
        _ => doc.attr(n, "contenteditable").map(|v| !v.eq_ignore_ascii_case("false")).unwrap_or(false),
    }
}

/// The control a `<label>` is for (`for` attribute or first labelable
/// descendant).
pub fn labeled_control(doc: &Document, label: NodeId) -> Option<NodeId> {
    let labelable = |n: NodeId| match doc.tag(n) {
        Some("button" | "select" | "textarea" | "meter" | "output" | "progress") => true,
        Some("input") => !doc.attr(n, "type").map(|t| t.eq_ignore_ascii_case("hidden")).unwrap_or(false),
        _ => false,
    };
    if let Some(id) = doc.attr(label, "for") {
        return doc.element_by_id(id).filter(|&n| labelable(n));
    }
    doc.descendants(label).find(|&n| n != label && labelable(n))
}

fn is_javascript_url(href: &str) -> bool {
    let h = href.trim_start();
    h.get(..11).is_some_and(|prefix| prefix.eq_ignore_ascii_case("javascript:"))
}

/// Element with activation behaviour at or above `target`.
fn activation_element(doc: &Document, target: NodeId) -> Option<NodeId> {
    for n in chain(doc, target) {
        let Some(el) = doc.element(n) else { continue };
        match el.tag.as_str() {
            "a" | "area" if el.attr("href").is_some() => return Some(n),
            "button" => return Some(n),
            // Only a label that can forward the click has a default action.
            "label" if labeled_control(doc, n).is_some() => return Some(n),
            "input" => return Some(n),
            "summary" => {
                let parent = doc.parent(n)?;
                if doc.is_element(parent, "details") && doc.first_details_summary(parent) == Some(n) {
                    return Some(n);
                }
            }
            _ => {}
        }
    }
    None
}

/// The link a click follows once its listeners have run: they may have given
/// one its address, or taken it. Only the elements the click went through
/// count, and a button or label (`act`) before the link keeps the click.
fn link_after_click(doc: &Document, path: &[NodeId], act: Option<NodeId>) -> Option<NodeId> {
    let link = |n: NodeId| matches!(doc.tag(n), Some("a" | "area"));
    for &n in path {
        if link(n) && doc.attr(n, "href").is_some() {
            return Some(n);
        }
        if act == Some(n) && !link(n) {
            break;
        }
    }
    None
}

struct FocusInput<'a> {
    engine: &'a Engine,
    page: &'a mut Page,
    document: rabbithole_dom::DocumentWeak,
    outcome: ScriptOutcome,
}

impl rabbithole_script::focus::FocusContext for FocusInput<'_> {
    fn focused(&mut self) -> Option<NodeId> {
        let page = &mut *self.page;
        let local = page.state.focused;
        crate::scripting::EngineEnv { engine: self.engine, page }.focused_node(None).unwrap_or(local)
    }

    fn focused_context(&mut self) -> Option<u64> {
        self.engine.frames.borrow().focused_context(self.page.frame_id)
    }

    fn focus_is_in_descendant(&mut self) -> bool {
        self.engine.frames.borrow().focus_is_in_descendant(self.page.frame_id)
    }

    fn set_focused(&mut self, node: Option<NodeId>, update: rabbithole_script::focus::FocusUpdate) {
        self.outcome.relayout |= self.engine.set_focus_with_update(self.page, node, update);
        if let Some(host) = self.page.script.host.as_mut() {
            host.set_focused(node);
        }
    }

    fn dispatch_focus_event(&mut self, node: NodeId, related: Option<NodeId>, event_type: &str) {
        if event_type == "blur" {
            if let Some(text) = self.page.take_composition(node) {
                let init = EventInit { bubbles: true, cancelable: false, detail: Some(EventDetail::Composition { data: text }) };
                self.outcome.merge(self.engine.dispatch_event(self.page, node, "compositionend", init));
            }
        }
        if self.document.is_for(&self.page.doc) {
            self.outcome.merge(self.engine.dispatch_event(
                self.page, node, event_type, EventInit::focus(event_type, related),
            ));
        }
    }

    fn can_focus(&mut self, node: NodeId) -> bool {
        self.document.is_for(&self.page.doc)
            && self.page.doc.is_connected(node)
            && !self.page.doc.is_inert(node)
    }
}

impl Engine {
    pub(crate) fn dispatch_into(&self, page: &mut Page, out: &mut ScriptOutcome, target: NodeId, ty: &str, init: EventInit) -> bool {
        let init = if page.pointer.touch_compat && matches!(ty, "click" | "auxclick" | "contextmenu") {
            crate::touch::touch_click_init(init, page.pointer.touch.last_pointer_id.max(2))
        } else {
            init
        };
        if !page.doc.is_connected(target) {
            return false;
        }
        let o = self.dispatch_event(page, target, ty, init);
        let prevented = o.default_prevented;
        out.merge(o);
        prevented
    }

    /// Apply capture changes before the next trusted pointer event, or
    /// after releasing the last button. Dispatch each transition once.
    fn update_pointer_capture(&self, page: &mut Page, out: &mut ScriptOutcome, at: (f32, f32), button: u8, m: Modifiers) {
        if !page.pointer.tracks_capture(&page.doc) {
            return;
        }
        let (x, y) = at;
        let document = page.doc.weak_identity();
        let previous = page.pointer.capture;
        if previous == page.doc.pending_pointer_capture() {
            return;
        }
        if let Some(target) = previous {
            let target = if page.doc.is_connected(target) { target } else { Document::ROOT };
            self.dispatch_into(page, out, target, "lostpointercapture", mouse(x, y, NO_BUTTON, m, true, false));
            if !document.is_for(&page.doc) {
                return;
            }
        }
        let pending = page.doc.pending_pointer_capture();
        // Mark this transition before calling script: that callback can
        // remove, release or change the requested target for the next event.
        page.pointer.capture = pending;
        if let Some(target) = pending {
            self.update_pointer_hover(page, out, Some(target), x, y, m);
            if !document.is_for(&page.doc) {
                return;
            }
            if !page.doc.is_connected(target) {
                // A boundary event removed the target before it received capture.
                page.pointer.capture = None;
                return;
            }
            self.dispatch_into(page, out, target, "gotpointercapture", mouse(x, y, NO_BUTTON, m, true, false));
            if document.is_for(&page.doc) && !page.doc.is_connected(target) {
                // The got listener has returned. Resolve the disconnected
                // override before dispatching this input's next pointer event.
                page.pointer.capture = None;
                self.dispatch_into(page, out, Document::ROOT, "lostpointercapture", mouse(x, y, NO_BUTTON, m, true, false));
            }
        }
    }

    /// Move focus to `node` (None = blur), dispatching `blur`/`focusout`
    /// and `focus`/`focusin`. No-op when it already has focus.
    pub fn focus_element(&self, page: &mut Page, node: Option<NodeId>) -> ScriptOutcome {
        if node.is_some_and(|node| page.doc.is_inert(node)) {
            return ScriptOutcome::default();
        }
        let mut input = FocusInput {
            engine: self,
            document: page.doc.weak_identity(),
            page,
            outcome: ScriptOutcome::default(),
        };
        rabbithole_script::focus::transition(&mut input, node);
        input.outcome
    }

    /// The pointer moved to viewport point `(x, y)`: update hover state and
    /// dispatch `pointerout`/`mouseout`, `pointerleave`/`mouseleave`,
    /// `pointerover`/`mouseover`, `pointerenter`/`mouseenter` (when the
    /// target changed) and `pointermove`/`mousemove`.
    pub fn pointer_move(&self, page: &mut Page, x: f32, y: f32, m: Modifiers) -> ScriptOutcome {
        let mut out = ScriptOutcome::default();
        if page.pointer.touch_compat {
            let document = page.doc.weak_identity();
            self.frame_pointer_move(page, x, y, m, None, &mut out);
            if document.is_for(&page.doc) {
                let target = pointer_target(page, x, y);
                self.silent_hover(page, &mut out, target);
            }
            return out;
        }
        set_pressed_buttons(page.pointer.buttons);
        page.pointer.modifiers = m;
        if page.pointer.down.is_some() && page.pointer.primary_press_at.is_some_and(|(px, py)| (x - px).hypot(y - py) > SELECTION_DRAG_DISTANCE) {
            page.pointer.dragged = true;
        }
        self.extend_pointer_selection(page, x, y, &mut out);
        let document = page.doc.weak_identity();
        self.refresh_pointer_hover(page, &mut out, m, false);
        if !document.is_for(&page.doc) {
            return out;
        }
        page.pointer.last_pos = Some((x, y));
        self.update_pointer_capture(page, &mut out, (x, y), BUTTON_PRIMARY, m);
        if !document.is_for(&page.doc) {
            return out;
        }
        let target = if let Some(target) = page.pointer.capture.filter(|&target| page.doc.is_connected(target)) {
            Some(target)
        } else {
            let captured_frame = page.captured_pointer_frame();
            if self.frame_pointer_move(page, x, y, m, captured_frame, &mut out) && captured_frame.is_some() {
                return out;
            }
            pointer_target(page, x, y)
        };
        self.update_pointer_hover(page, &mut out, target, x, y, m);
        if let Some(hover) = page.pointer.hover.filter(|_| document.is_for(&page.doc)) {
            // A boundary listener can have removed the over target: no
            // pointermove then, but the compatibility mousemove still goes
            // to what is under the pointer now.
            if page.doc.is_connected(hover) {
                self.dispatch_into(page, &mut out, hover, "pointermove", mouse(x, y, NO_BUTTON, m, true, true));
            }
            if !page.pointer.suppress_mouse && document.is_for(&page.doc) {
                // Likewise when a pointermove listener removed its target.
                if let Some(t) = Some(hover).filter(|&t| page.doc.is_connected(t)).or_else(|| pointer_target(page, x, y)) {
                    self.dispatch_into(page, &mut out, t, "mousemove", mouse(x, y, 0, m, true, true));
                }
            }
        }
        if page.pointer.pressed {
            self.slider_move(page, &mut out, x, y);
        }
        out
    }

    /// The pointer left the page (a touch ended or turned into a scroll):
    /// `pointerout`/`mouseout`/`leave` events and `:hover` cleared.
    pub fn pointer_leave(&self, page: &mut Page, m: Modifiers) -> ScriptOutcome {
        let mut out = ScriptOutcome::default();
        self.update_pointer_hover(page, &mut out, None, -1.0, -1.0, m);
        page.pointer.last_pos = None;
        out
    }

    /// Touch compatibility mode: only `:hover` follows the finger.
    fn silent_hover(&self, page: &mut Page, out: &mut ScriptOutcome, target: Option<NodeId>) {
        // A tap may set :hover, but it does not leave a stationary mouse
        // behind. A later layout must not synthesize mouse boundaries in
        // addition to the ones sent by the next compatibility tap.
        page.pointer.last_pos = None;
        let old = page.pointer.hover.filter(|&o| page.doc.is_connected(o));
        if old != target {
            page.pointer.hover = target;
            if self.set_hover(page, target) {
                out.relayout = true;
            }
        }
    }

    /// Mouse boundary events (`mouseout`/`mouseleave`/`mouseover`/
    /// `mouseenter`) from the element of the last compatibility mouse
    /// event to `target`, then `mousemove` there.
    fn compat_mouse_move(&self, page: &mut Page, out: &mut ScriptOutcome, target: NodeId, x: f32, y: f32, m: Modifiers) {
        let old = page.pointer.compat_over.filter(|&o| page.doc.is_connected(o));
        if old != Some(target) {
            let old_chain = old.map(|o| chain(&page.doc, o)).unwrap_or_default();
            let new_chain = chain(&page.doc, target);
            if let Some(o) = old {
                self.dispatch_into(page, out, o, "mouseout", mouse(x, y, 0, m, true, true));
                for &n in old_chain.iter().filter(|n| !new_chain.contains(n)) {
                    self.dispatch_into(page, out, n, "mouseleave", mouse(x, y, 0, m, false, false));
                }
            }
            page.pointer.compat_over = Some(target);
            self.dispatch_into(page, out, target, "mouseover", mouse(x, y, 0, m, true, true));
            for &n in new_chain.iter().rev().filter(|n| !old_chain.contains(n)) {
                self.dispatch_into(page, out, n, "mouseenter", mouse(x, y, 0, m, false, false));
            }
        }
        self.dispatch_into(page, out, target, "mousemove", mouse(x, y, 0, m, true, true));
    }

    fn update_pointer_hover(&self, page: &mut Page, out: &mut ScriptOutcome, target: Option<NodeId>, x: f32, y: f32, m: Modifiers) {
        self.update_pointer_hover_for(page, out, target, x, y, m, false);
    }

    /// `layout_only`: the pointer did not act, a layout or tree change moved
    /// things under it. Re-appending the element it is over is then silent.
    fn update_pointer_hover_for(&self, page: &mut Page, out: &mut ScriptOutcome, target: Option<NodeId>, x: f32, y: f32, m: Modifiers, layout_only: bool) {
        if page.pointer.touch_compat {
            self.silent_hover(page, out, target);
            return;
        }
        let hover = page.pointer.hover;
        // The over target counts as gone when it was removed, even if it
        // was inserted again: the pointer no longer is over what it entered.
        let removed = hover.is_some_and(|h| !page.doc.is_connected(h) || page.doc.pointer_over_removed());
        let old = hover.filter(|_| !removed);
        let kept: Vec<NodeId> = std::mem::take(&mut page.pointer.enter_chain)
            .into_iter()
            .filter(|&n| page.doc.is_connected(n) && (old.is_some() || Some(n) != hover))
            .collect();
        let new_chain = target.map(|t| chain(&page.doc, t)).unwrap_or_default();
        let settle = |page: &mut Page, chain: Vec<NodeId>| {
            page.pointer.hover = target;
            page.doc.set_pointer_over(target);
            page.pointer.enter_chain = chain;
        };
        if hover.is_some() && hover == target {
            // Still (or again) under the pointer: only entered ancestors it
            // no longer has are corrected, or, after a real pointer event,
            // a removed and re-inserted target is entered again.
            let stale: Vec<NodeId> = kept.iter().copied().filter(|n| Some(*n) != target && !new_chain.contains(n)).collect();
            if stale.is_empty() && !(removed && !layout_only) {
                settle(page, new_chain);
                return;
            }
            for &n in &stale {
                self.dispatch_into(page, out, n, "pointerleave", mouse(x, y, NO_BUTTON, m, false, false));
                self.dispatch_into(page, out, n, "mouseleave", mouse(x, y, 0, m, false, false));
            }
            let t = target.unwrap();
            let entered: Vec<NodeId> = kept.iter().copied().filter(|n| !stale.contains(n) && *n != t).collect();
            settle(page, new_chain.clone());
            self.dispatch_into(page, out, t, "pointerover", mouse(x, y, NO_BUTTON, m, true, true));
            self.dispatch_into(page, out, t, "mouseover", mouse(x, y, 0, m, true, true));
            for &n in new_chain.iter().rev().filter(|n| !entered.contains(n)) {
                self.dispatch_into(page, out, n, "pointerenter", mouse(x, y, NO_BUTTON, m, false, false));
                self.dispatch_into(page, out, n, "mouseenter", mouse(x, y, 0, m, false, false));
            }
            page.doc.set_pointer_over(page.pointer.hover);
            return;
        }
        if hover.is_none() && target.is_none() {
            return;
        }
        if let Some(o) = old {
            self.dispatch_into(page, out, o, "pointerout", mouse(x, y, NO_BUTTON, m, true, true));
            self.dispatch_into(page, out, o, "mouseout", mouse(x, y, 0, m, true, true));
        }
        for &n in kept.iter().filter(|n| !new_chain.contains(n)) {
            self.dispatch_into(page, out, n, "pointerleave", mouse(x, y, NO_BUTTON, m, false, false));
            self.dispatch_into(page, out, n, "mouseleave", mouse(x, y, 0, m, false, false));
        }
        let entered: Vec<NodeId> = kept.iter().copied().filter(|n| new_chain.contains(n)).collect();
        settle(page, new_chain.clone());
        if self.set_hover(page, target) {
            out.relayout = true;
        }
        if let Some(t) = target {
            self.dispatch_into(page, out, t, "pointerover", mouse(x, y, NO_BUTTON, m, true, true));
            self.dispatch_into(page, out, t, "mouseover", mouse(x, y, 0, m, true, true));
            for &n in new_chain.iter().rev().filter(|n| !entered.contains(n)) {
                self.dispatch_into(page, out, n, "pointerenter", mouse(x, y, NO_BUTTON, m, false, false));
                self.dispatch_into(page, out, n, "mouseenter", mouse(x, y, 0, m, false, false));
            }
        }
        // A removal by a boundary listener is settled by what follows it.
        page.doc.set_pointer_over(page.pointer.hover);
    }

    /// Fire the boundary events a layout or tree change under a still
    /// pointer causes: the pointer is hit-tested again at its last position.
    /// `layout_only`: no pointer input triggers it (a frame did), so
    /// re-inserting the element it is over stays silent.
    pub(crate) fn refresh_pointer_hover(&self, page: &mut Page, out: &mut ScriptOutcome, m: Modifiers, layout_only: bool) {
        let Some((x, y)) = page.pointer.last_pos else { return };
        if page.pointer.hover.is_none() {
            return;
        }
        if page.pointer.tracks_capture(&page.doc) || page.pointer.frame_hover.is_some() || page.pointer.frame_press.is_some() {
            return;
        }
        if layout_only {
            let hover_state = page.pointer.hover.is_some_and(|h| !page.doc.is_connected(h)) || page.doc.pointer_over_removed();
            let key = (page.incr.generation(), page.page_scroll.0.to_bits(), page.page_scroll.1.to_bits(), hover_state, page.pointer.scroll_gen);
            if page.pointer.refresh_key == Some(key) {
                return;
            }
            page.pointer.frame_refreshes += 1;
            let target = pointer_target(page, x, y);
            self.update_pointer_hover_for(page, out, target, x, y, m, layout_only);
            // Listeners may have changed the page: look again next frame.
            let hover_state = page.pointer.hover.is_some_and(|h| !page.doc.is_connected(h)) || page.doc.pointer_over_removed();
            page.pointer.refresh_key = Some((page.incr.generation(), page.page_scroll.0.to_bits(), page.page_scroll.1.to_bits(), hover_state, page.pointer.scroll_gen));
            return;
        }
        let target = pointer_target(page, x, y);
        self.update_pointer_hover_for(page, out, target, x, y, m, layout_only);
    }

    /// A wheel turned (or a trackpad scrolled) by `(dx, dy)` CSS px over
    /// viewport point `(x, y)`: a cancelable `wheel` event at the element
    /// there. Returns whether a listener cancelled it (the embedder then
    /// does not scroll) and the dispatch's side effects.
    pub fn wheel(&self, page: &mut Page, x: f32, y: f32, dx: f32, dy: f32, m: Modifiers) -> (bool, ScriptOutcome) {
        let mut out = ScriptOutcome::default();
        let Some(target) = page.node_at_viewport(x, y).or_else(|| page.doc.html_element()) else {
            return (false, out);
        };
        let init = EventInit { bubbles: true, cancelable: true, detail: Some(EventDetail::Wheel { x, y, dx, dy, ctrl: m.ctrl, shift: m.shift, alt: m.alt, meta: m.meta }) };
        let prevented = self.dispatch_into(page, &mut out, target, "wheel", init);
        (prevented, out)
    }

    fn popover_action(&self, page: &mut Page, node: NodeId, dismiss: bool, restore_focus: bool) -> ScriptOutcome {
        if let Some(mut host) = page.script.host.take() {
            let mut env = EngineEnv { engine: self, page };
            host.realm().begin_task();
            host.popover_action(&mut env, node, dismiss, restore_focus);
            host.run_jobs(&mut env);
            host.realm().set_deadline(None);
            page.script.host = Some(host);
            return self.settle(page, false);
        }
        let target = if dismiss { Some(node) } else { page.doc.popover_target(node) };
        if let Some(target) = target.filter(|&t| page.doc.attr(t, "popover").is_some() && !page.doc.is_modal(t)) {
            let action = page.doc.attr(node, "popovertargetaction").unwrap_or("toggle");
            let open = !dismiss && (action.eq_ignore_ascii_case("show") || !action.eq_ignore_ascii_case("hide") && !page.doc.popover_open(target));
            page.doc.set_popover_open_from(target, open, (!dismiss).then_some(node));
            self.restyle(page);
            return ScriptOutcome { relayout: true, ..ScriptOutcome::default() };
        }
        ScriptOutcome::default()
    }

    fn activate_button_command(&self, page: &mut Page, button: NodeId) -> Option<ScriptOutcome> {
        let mut host = page.script.host.take()?;
        let handled = {
            let mut env = EngineEnv { engine: self, page };
            host.realm().begin_task();
            let handled = host.activate_button_command(&mut env, button);
            host.run_jobs(&mut env);
            host.realm().set_deadline(None);
            handled
        };
        page.script.host = Some(host);
        handled.then(|| self.settle(page, false))
    }

    fn toggle_details_from_user(&self, page: &mut Page, node: NodeId) -> ScriptOutcome {
        let Some(mut host) = page.script.host.take() else {
            let open = page.doc.attr(node, "open").is_some();
            set_attr(&mut page.doc, node, "open", if open { None } else { Some("") });
            self.restyle(page);
            return ScriptOutcome { relayout: true, ..ScriptOutcome::default() };
        };
        {
            let mut env = EngineEnv { engine: self, page };
            host.realm().begin_task();
            host.toggle_details(&mut env, node);
            host.run_jobs(&mut env);
            host.realm().set_deadline(None);
        }
        page.script.host = Some(host);
        self.settle(page, false)
    }

    /// Is there something that a close request of the user closes: a dialog, a
    /// popover or a script close watcher?
    pub fn has_close_target(&self, page: &Page) -> bool {
        page.doc.last_close_request_target().is_some_and(|(node, _)| page.doc.popover_open(node) || page.doc.dialog_closed_by(node) != "none")
            || page.script.host.as_ref().is_some_and(|host| host.has_close_watcher())
    }

    /// Escape, or Back on a phone, requests closure of the top layer or a script close watcher.
    pub fn cancel_modal(&self, page: &mut Page) -> Option<ScriptOutcome> {
        let target = page.doc.last_close_request_target();
        if let Some(outcome) = self.close_request(page, None, target.map_or(0, |(_, sequence)| sequence)) {
            return Some(outcome);
        }
        let (target, _) = target?;
        if page.doc.popover_open(target) {
            return Some(self.popover_action(page, target, true, true));
        }
        if page.doc.dialog_closed_by(target) == "none" {
            return Some(ScriptOutcome::default());
        }
        Some(self.request_dialog_close(page, target))
    }

    fn request_dialog_close(&self, page: &mut Page, target: NodeId) -> ScriptOutcome {
        if let Some(outcome) = self.close_request(page, Some(target), 0) { return outcome; }
        page.doc.top_layer.retain(|&node| node != target);
        set_attr(&mut page.doc, target, "open", None);
        self.restyle(page);
        ScriptOutcome { relayout: true, ..ScriptOutcome::default() }
    }

    /// Is the viewport's user scrolling locked along (x, y)? The root's
    /// `overflow` decides, or the first body's when the root's is
    /// `visible` (CSS Overflow 3 §3.3): `hidden` and `clip` there stop
    /// scrolling by the user, not by scripts (e.g. a consent dialog that
    /// locks the page behind it).
    /// A page the user freed (`overlays`) scrolls down whatever it says.
    pub fn viewport_scroll_lock(&self, page: &Page) -> (bool, bool) {
        let (x, y) = self.declared_scroll_lock(page);
        (x, y && !page.overlays_freed())
    }

    pub(crate) fn declared_scroll_lock(&self, page: &Page) -> (bool, bool) {
        use rabbithole_style::Overflow::{Clip, Hidden};
        let doc = &page.doc;
        let Some(html) = doc.child_elements(rabbithole_dom::Document::ROOT).find(|&c| doc.tag(c) == Some("html")) else { return (false, false) };
        let locks = |node| page.layout.box_of(doc, node).map(|b| (matches!(b.style.overflow_x, Hidden | Clip), matches!(b.style.overflow_y, Hidden | Clip), b.style.overflow_x.clips() || b.style.overflow_y.clips(), b.style.has_containment()));
        let Some((hx, hy, h_clips, h_contained)) = locks(html) else { return (false, false) };
        if h_clips || h_contained {
            return (hx, hy);
        }
        match doc.child_elements(html).find(|&c| doc.tag(c) == Some("body")).and_then(locks) {
            Some((bx, by, _, false)) => (bx, by),
            _ => (false, false),
        }
    }

    /// Do scripts listen for `wheel` (any listener; `blocking`: one that
    /// may cancel it)?
    pub fn wheel_listeners(&self, page: &Page) -> (bool, bool) {
        match page.script.host.as_ref() {
            Some(h) => (h.any_listener_for("wheel"), h.any_blocking_listener_for("wheel")),
            None => (false, false),
        }
    }

    /// A button was pressed at viewport point `(x, y)`: `pointerdown`,
    /// `mousedown`, then (unless cancelled, primary button) focus moves to
    /// the nearest focusable ancestor of the target, or is cleared.
    pub fn pointer_down(&self, page: &mut Page, x: f32, y: f32, button: u8, m: Modifiers) -> PointerDown {
        self.pointer_down_counted(page, x, y, button, m, 1)
    }

    /// A pointer press with an embedder-supplied consecutive-click count.
    pub fn pointer_down_counted(&self, page: &mut Page, x: f32, y: f32, button: u8, m: Modifiers, count: u8) -> PointerDown {
        page.pointer.frame_press = None;
        page.pointer.primary_press_at = None;
        page.pointer.selection_press = None;
        page.pointer.dragged = false;
        page.pointer.details_summary_press = false;
        if button == BUTTON_PRIMARY {
            self.slider_end(page, &mut ScriptOutcome::default());
        }
        if page.pointer.touch_compat && page.pointer.touch.swallow == 1 {
            // The page cancelled the touch sequence: no mouse events, no
            // focus change, no click.
            page.pointer.touch.swallow = 2;
            page.pointer.down = None;
            page.pointer.pressed = false;
            return PointerDown { prevented: true, ..PointerDown::default() };
        }
        if let Some(d) = self.frame_pointer_down(page, x, y, button, m, count) {
            return d;
        }
        let mut out = ScriptOutcome::default();
        set_pressed_buttons(page.pointer.buttons);
        page.pointer.modifiers = m;
        let document = page.doc.weak_identity();
        self.refresh_pointer_hover(page, &mut out, m, false);
        if !document.is_for(&page.doc) {
            return PointerDown { prevented: true, outcome: out, ..PointerDown::default() };
        }
        page.pointer.last_pos = (!page.pointer.touch_compat).then_some((x, y));
        let Some(target) = pointer_target(page, x, y) else {
            page.pointer.down = None;
            page.pointer.pressed = false;
            return PointerDown { outcome: out, ..PointerDown::default() };
        };
        let summary = button == BUTTON_PRIMARY && page.hits_default_summary(target, x, y);
        page.pointer.scroll_target = Some(target);
        page.pointer.popover_press = page.doc.related_open_popover(target);
        page.pointer.dialog_press = related_dialog(page, target, x, y);
        let disabled = chain(&page.doc, target).into_iter().any(|n| is_disabled_control(&page.doc, n));
        let mut prevented = false;
        // Only a press on something that takes focus (or on its label) says
        // the pointer is moving focus: after a press elsewhere, focus a
        // script moves still shows `:focus-visible`, as in other browsers.
        page.pointer.pointer_modality = page.click_focus_target(target).is_some()
            || chain(&page.doc, target).into_iter().any(|n| page.doc.is_element(n, "label"));
        page.pointer.suppress_mouse = false;
        if page.pointer.touch_compat {
            let hover = Some(target);
            self.silent_hover(page, &mut out, hover);
            if page.pointer.touch.pointerdown_prevented {
                page.pointer.suppress_mouse = true;
                prevented = true;
            } else {
                self.compat_mouse_move(page, &mut out, target, x, y, m);
            }
            // The synthesized move precedes the press, so its buttons
            // still reflect the previous state. It may also navigate.
            if !document.is_for(&page.doc) {
                return PointerDown { prevented: true, outcome: out, ..PointerDown::default() };
            }
        }
        page.pointer.pressed = true;
        page.pointer.buttons |= buttons_mask(button);
        set_pressed_buttons(page.pointer.buttons);
        // The element is :active (with its ancestors) from the press on,
        // also inside the pointerdown and mousedown listeners (HTML "the
        // :active pseudo-class"; every button activates it).
        page.state.active = Some(target);
        if !page.pointer.touch_compat && self.dispatch_into(page, &mut out, target, "pointerdown", mouse(x, y, button, m, true, true)) {
            page.pointer.suppress_mouse = true;
            prevented = true;
        }
        if !document.is_for(&page.doc) {
            page.pointer.down = None;
            page.state.active = None;
            return PointerDown { prevented: true, outcome: out, ..PointerDown::default() };
        }
        // A pointerdown listener removed the target: the press continues on
        // what is under the pointer now.
        let target = if page.doc.is_connected(target) { target } else {
            match pointer_target(page, x, y) {
                Some(t) => t,
                None => {
                    page.pointer.down = None;
                    return PointerDown { prevented: true, outcome: out, ..PointerDown::default() };
                }
            }
        };
        if !page.pointer.suppress_mouse && !disabled && self.dispatch_into(page, &mut out, target, "mousedown", counted_mouse(x, y, button, m, count)) {
            prevented = true;
        }
        if !document.is_for(&page.doc) || !page.doc.is_connected(target) {
            page.pointer.down = None;
            return PointerDown { prevented: true, outcome: out, ..PointerDown::default() };
        }
        page.pointer.down = Some((target, button));
        page.pointer.details_summary_press = summary;
        if button != BUTTON_PRIMARY && page.has_dynamic_rules {
            self.restyle(page);
            out.relayout = true;
        }
        if button == BUTTON_SECONDARY {
            // Cancelled pointerdown suppresses compatibility mouse events,
            // but contextmenu is a PointerEvent with a separate default.
            let context_menu_prevented = out.navigation.is_some()
                || self.dispatch_into(page, &mut out, target, "contextmenu", mouse(x, y, button, m, true, true));
            let navigating = out.navigation.is_some();
            let target = (!navigating && document.is_for(&page.doc) && page.doc.is_connected(target)).then_some(target);
            if target.is_none() {
                page.pointer.down = None;
            }
            return PointerDown { target, prevented, context_menu_prevented: context_menu_prevented || navigating, outcome: out };
        }
        if button == BUTTON_PRIMARY {
            page.pointer.primary_press_at = Some((x, y));
            page.state.active = Some(target);
            if page.has_dynamic_rules {
                self.restyle(page);
                out.relayout = true;
            }
            if !prevented {
                if let Some(control) = page.control_of(target).filter(|_| !disabled) {
                    self.slider_press(page, &mut out, control, x, y);
                }
                let focus = if summary && page.doc.has_default_details_summary(target) {
                    Some(target)
                } else {
                    page.click_focus_target(target)
                };
                out.merge(self.focus_element(page, focus));
                if out.navigation.is_none() && document.is_for(&page.doc) && page.doc.is_connected(target) {
                    page.pointer.sequential_focus_start = page.state.focused.is_none().then_some(target);
                    self.begin_pointer_selection(page, (x, y), target, m.shift, count, &mut out);
                }
            }
        }
        PointerDown { target: Some(target), prevented, outcome: out, ..PointerDown::default() }
    }

    /// A button was released at viewport point `(x, y)`: `pointerup`,
    /// `mouseup`, then `click` (primary) or `auxclick` (other buttons) at
    /// the common ancestor of the press and release targets, followed by
    /// the activation behaviour when not cancelled.
    pub fn pointer_up(&self, page: &mut Page, x: f32, y: f32, button: u8, m: Modifiers) -> PointerUp {
        self.pointer_up_counted(page, x, y, button, m, 1)
    }

    /// A pointer release belonging to the supplied consecutive-click count.
    pub fn pointer_up_counted(&self, page: &mut Page, x: f32, y: f32, button: u8, m: Modifiers, count: u8) -> PointerUp {
        self.finish_pointer_up(page, x, y, button, m, count, true)
    }

    /// Release with the supplied click count, leaving double-click dispatch
    /// to the embedder after it has resolved the click's default action.
    pub fn pointer_up_before_double_click(&self, page: &mut Page, x: f32, y: f32, count: u8) -> PointerUp {
        self.finish_pointer_up(page, x, y, BUTTON_PRIMARY, Modifiers::default(), count, false)
    }

    pub(crate) fn finish_pointer_up(&self, page: &mut Page, x: f32, y: f32, button: u8, m: Modifiers, count: u8, dispatch_double_click: bool) -> PointerUp {
        if page.pointer.touch_compat && page.pointer.touch.swallow == 2 {
            page.pointer.touch.swallow = 0;
            page.pointer.primary_press_at = None;
            page.pointer.selection_press = None;
            page.pointer.dragged = false;
            page.pointer.pressed = false;
            page.pointer.down = None;
            return PointerUp { target: None, clicked: None, action: ClickAction::None, outcome: ScriptOutcome::default() };
        }
        page.pointer.primary_press_at = None;
        page.pointer.selection_press = None;
        let dragged = std::mem::take(&mut page.pointer.dragged);
        if let Some(up) = self.frame_pointer_up(page, x, y, button, m, count, dispatch_double_click) {
            return up;
        }
        let mut out = ScriptOutcome::default();
        let document = page.doc.weak_identity();
        let summary_press = std::mem::take(&mut page.pointer.details_summary_press);
        page.pointer.pressed = false;
        page.pointer.modifiers = m;
        page.pointer.buttons &= !buttons_mask(button);
        set_pressed_buttons(page.pointer.buttons);
        self.refresh_pointer_hover(page, &mut out, m, false);
        if !document.is_for(&page.doc) {
            return PointerUp { target: None, clicked: None, action: ClickAction::None, outcome: out };
        }
        page.pointer.last_pos = (!page.pointer.touch_compat).then_some((x, y));
        let had_capture = page.pointer.tracks_capture(&page.doc);
        self.update_pointer_capture(page, &mut out, (x, y), button, m);
        if !document.is_for(&page.doc) {
            return PointerUp { target: None, clicked: None, action: ClickAction::None, outcome: out };
        }
        let captured = page.pointer.capture.filter(|&target| page.doc.is_connected(target));
        // A held slider gets the release wherever the pointer is.
        let slider = self.held_slider(page).filter(|_| button == BUTTON_PRIMARY);
        if slider.is_some() {
            self.slider_move(page, &mut out, x, y);
        }
        let target = slider.or(captured).or_else(|| pointer_target(page, x, y));
        if had_capture {
            self.update_pointer_hover(page, &mut out, target, x, y, m);
            if !document.is_for(&page.doc) {
                return PointerUp { target: None, clicked: None, action: ClickAction::None, outcome: out };
            }
        }
        let down = page.pointer.down.take().filter(|_| !dragged || captured.is_some() || slider.is_some());
        // A captured up targets the capturing element itself, even when
        // its coordinates land on that element's anonymous summary.
        let summary_release = captured.is_none() && summary_press
            && target.is_some_and(|node| page.hits_default_summary(node, x, y));
        if page.state.active.take().is_some() && page.has_dynamic_rules {
            self.restyle(page);
            out.relayout = true;
        }
        let suppress = std::mem::take(&mut page.pointer.suppress_mouse);
        let press_popover = page.pointer.popover_press.take();
        let press_dialog = page.pointer.dialog_press.take();
        if let Some(t) = target {
            if button == BUTTON_PRIMARY && down.is_some_and(|(_, pressed)| pressed == button) && !page.doc.top_layer.is_empty() &&
                page.doc.related_open_popover(t) == press_popover {
                let dismiss: Vec<_> = page.doc.popovers_to_dismiss(press_popover).collect();
                for p in dismiss {
                    if !document.is_for(&page.doc) { break; }
                    if page.doc.popover_open(p) { out.merge(self.popover_action(page, p, true, false)); }
                }
                if !document.is_for(&page.doc) || !page.doc.is_connected(t) {
                    if document.is_for(&page.doc) {
                        self.finish_pointer_capture(page, &mut out, (x, y), button, m);
                    }
                    return PointerUp { target: None, clicked: None, action: ClickAction::None, outcome: out };
                }
            }
            if button == BUTTON_PRIMARY && down.is_some_and(|(_, pressed)| pressed == button) {
                let related = related_dialog(page, t, x, y);
                if press_dialog == related {
                    if let Some((dialog, _)) = page.doc.last_open_dialog() {
                        if related != Some(dialog) && page.doc.dialog_closed_by(dialog) == "any" {
                            out.merge(self.request_dialog_close(page, dialog));
                            if !document.is_for(&page.doc) || !page.doc.is_connected(t) {
                                if document.is_for(&page.doc) {
                                    self.finish_pointer_capture(page, &mut out, (x, y), button, m);
                                }
                                return PointerUp { target: None, clicked: None, action: ClickAction::None, outcome: out };
                            }
                        }
                    }
                }
            }
            let disabled = chain(&page.doc, t).into_iter().any(|n| is_disabled_control(&page.doc, n));
            if !page.pointer.touch_compat {
                self.dispatch_into(page, &mut out, t, "pointerup", mouse(x, y, button, m, true, true));
            }
            if document.is_for(&page.doc) {
                self.finish_pointer_capture(page, &mut out, (x, y), button, m);
            }
            if !document.is_for(&page.doc) {
                return PointerUp { target: None, clicked: None, action: ClickAction::None, outcome: out };
            }
            if !page.doc.is_connected(t) {
                // A pointerup listener removed the target: the compatibility
                // event goes to what is under the pointer now.
                if !suppress && !disabled {
                    if let Some(now) = pointer_target(page, x, y) {
                        self.dispatch_into(page, &mut out, now, "mouseup", counted_mouse(x, y, button, m, count));
                    }
                }
                return PointerUp { target: None, clicked: None, action: ClickAction::None, outcome: out };
            }
            if !suppress && !disabled {
                self.dispatch_into(page, &mut out, t, "mouseup", counted_mouse(x, y, button, m, count));
            }
            if !document.is_for(&page.doc) || !page.doc.is_connected(t) {
                return PointerUp { target: None, clicked: None, action: ClickAction::None, outcome: out };
            }
        } else {
            self.finish_pointer_capture(page, &mut out, (x, y), button, m);
        }
        if slider.is_some() {
            self.slider_end(page, &mut out);
            if !document.is_for(&page.doc) {
                return PointerUp { target: None, clicked: None, action: ClickAction::None, outcome: out };
            }
        }
        // The click goes to the nearest common inclusive ancestor of the
        // press and release targets, or to the captured pointerup target.
        let mut clicked = match (down, target) {
            (Some((_, pressed)), Some(target)) if pressed == button && captured.is_some() => Some(target),
            (Some((d, b)), Some(t)) if b == button && page.doc.is_connected(d) => {
                let dc = chain(&page.doc, d);
                chain(&page.doc, t).into_iter().find(|n| dc.contains(n))
            }
            _ => None,
        };
        let mut action = ClickAction::None;
        if let Some(c) = clicked {
            if button == BUTTON_PRIMARY {
                let mut dispatched = false;
                let target = if summary_release && target == Some(c) && down == Some((c, button)) {
                    ClickTarget::DefaultSummary(c)
                } else {
                    ClickTarget::Element(c)
                };
                let over = (page.frame_depth == 0).then(|| self.over_page(page));
                page.overlays_pressed(c);
                let (a, o) = self.click_element_depth(page, target, Some((x, y)), m, 0, count.max(1), &mut dispatched);
                if let Some(over) = over.filter(|_| document.is_for(&page.doc)) { self.note_opened(page, over); }
                // mouseup may have disabled the candidate. Report an actual
                // click, not merely the common press/release ancestor.
                if !dispatched { clicked = None; }
                action = a;
                out.merge(o);
                if dispatch_double_click && count == 2 && dispatched && out.navigation.is_none()
                    && document.is_for(&page.doc) && page.doc.is_connected(c)
                    && !chain(&page.doc, c).into_iter().any(|n| is_disabled_control(&page.doc, n))
                {
                    self.dispatch_into(page, &mut out, c, "dblclick", counted_mouse(x, y, button, m, count));
                }
            } else if button == BUTTON_AUXILIARY {
                let prevented = self.dispatch_into(page, &mut out, c, "auxclick", counted_mouse(x, y, button, m, count));
                if !prevented && out.navigation.is_none() {
                    if let Some(url) = page.link_of(c).filter(|url| !page.refuses_local(url)) {
                        let link = page.doc.ancestor_or_self(c, |n| page.doc.element(n).is_some_and(|e| matches!(e.tag.as_str(), "a" | "area") && e.attr("href").is_some()));
                        action = ClickAction::Navigate { url, new_tab: true, referrer_policy: link.and_then(|a| link_referrer_policy(&page.doc, a)) };
                    }
                }
            }
        }
        if captured.is_some() && document.is_for(&page.doc) {
            let hover = pointer_target(page, x, y);
            self.update_pointer_hover(page, &mut out, hover, x, y, m);
        }
        PointerUp { target, clicked, action, outcome: out }
    }

    fn finish_pointer_capture(&self, page: &mut Page, out: &mut ScriptOutcome, at: (f32, f32), button: u8, m: Modifiers) {
        page.doc.set_pending_pointer_capture(None);
        self.update_pointer_capture(page, out, at, button, m);
    }

    pub(crate) fn change_document_selection(&self, page: &mut Page, out: &mut ScriptOutcome, update: impl FnOnce(&mut Document)) {
        let generation = page.doc.selection_generation();
        update(&mut page.doc);
        if page.doc.selection_generation() != generation {
            out.relayout |= self.sync_selection(page);
            self.dispatch_into(page, out, Document::ROOT, "selectionchange", EventInit::simple(false, false));
        }
    }

    /// The caret goes where a text control of a frame is pressed; twice
    /// selects a word there and three times everything.
    fn press_in_control(&self, page: &mut Page, control: NodeId, (x, y): (f32, f32), shift: bool, count: u8, out: &mut ScriptOutcome) {
        use rabbithole_dom::ControlDirection;
        let text = page.control_text(control);
        let at = page.control_index_at(control, x, y);
        let old = page.doc.control_selection(control);
        let units = |byte: usize| crate::ime::units(&text[..byte]);
        let (anchor, focus) = match count {
            0 | 1 if shift => (if old.direction == ControlDirection::Backward { old.end } else { old.start }, units(at)),
            0 | 1 => (units(at), units(at)),
            2 => {
                let begins = at < text.len() && text[..at].ends_with(char::is_whitespace);
                let start = if begins { at } else { crate::caret_keys::word_before(&text, at) };
                (units(start), units(crate::caret_keys::word_after(&text, start)))
            }
            _ => (0, units(text.len())),
        };
        let direction = match focus.cmp(&anchor) {
            std::cmp::Ordering::Less => ControlDirection::Backward,
            std::cmp::Ordering::Equal => ControlDirection::None,
            std::cmp::Ordering::Greater => ControlDirection::Forward,
        };
        page.doc.set_control_selection(control, anchor.min(focus), anchor.max(focus), direction);
        out.relayout = true;
        let new = page.doc.control_selection(control);
        if (new.start, new.end, new.direction) != (old.start, old.end, old.direction) {
            self.dispatch_into(page, out, control, "selectionchange", EventInit::simple(true, false));
        }
    }

    fn begin_pointer_selection(&self, page: &mut Page, at: (f32, f32), target: NodeId, shift: bool, count: u8, out: &mut ScriptOutcome) {
        let (dx, dy) = (at.0 + page.page_scroll.0, at.1 + page.page_scroll.1);
        if let Some(control) = page.control_of(target).filter(|&c| matches!(page.control_kind(c), ControlKind::Text | ControlKind::Password | ControlKind::TextArea | ControlKind::Other | ControlKind::Select)) {
            // (The embedder places the caret in the fields of its own page.)
            // (A listener may have sent the focus elsewhere.)
            if page.frame_depth > 0 && page.state.focused == Some(control) && page.takes_text(control) {
                self.press_in_control(page, control, (dx, dy), shift, count, out);
            }
            return;
        }
        if shift {
            if let (Some(selection), Some(point)) = (page.doc.selection(), page.position_at(&page.fonts, dx, dy)) {
                let contain = page.select_contain_root(selection.anchor().node);
                self.start_selection_press(page, contain, out, |doc| doc.extend_selection(point));
                return;
            }
        }
        if count >= 2 {
            let range = if count >= 3 { page.block_range_at(&page.fonts, dx, dy) } else { page.word_range_at(&page.fonts, dx, dy) };
            let outside = page.doc.editing_host(target).filter(|&host| {
                range.is_none_or(|(a, b)| page.doc.editing_host(a.node) != Some(host) || page.doc.editing_host(b.node) != Some(host))
            });
            if let Some(host) = outside {
                let caret = page.host_press_caret(&page.fonts, dx, dy, target, host);
                self.change_document_selection(page, out, |doc| doc.set_selection(caret, caret));
            } else if let Some((start, end)) = range {
                self.change_document_selection(page, out, |doc| doc.set_selection(start, end));
            }
            return;
        }
        let document = page.doc.weak_identity();
        let host = page.doc.editing_host(target);
        let mut start = page.selection_start_at(&page.fonts, dx, dy, Some(target));
        if let Some(host) = host {
            let replace = match start {
                SelectStart::At(_) => true,
                SelectStart::None => page.position_at(&page.fonts, dx, dy).is_none(),
                SelectStart::All(..) => false,
            };
            if replace {
                start = SelectStart::At(page.host_press_caret(&page.fonts, dx, dy, target, host));
            }
        }
        if !matches!(start, SelectStart::None) {
            let prevented = self.dispatch_into(page, out, target, "selectstart", plain_init(true));
            if out.navigation.is_some() || !document.is_for(&page.doc) || !page.doc.is_connected(target) {
                return;
            }
            if prevented {
                self.change_document_selection(page, out, Document::clear_selection);
                return;
            }
        }
        match start {
            SelectStart::None => self.change_document_selection(page, out, Document::clear_selection),
            SelectStart::All(a, b) => self.change_document_selection(page, out, |doc| doc.set_selection(a, b)),
            SelectStart::At(point) if page.doc.is_connected(point.node) => {
                // A selection begun in an editor stays in it.
                let contain = page.select_contain_root(point.node).or(host);
                self.start_selection_press(page, contain, out, |doc| doc.set_selection(point, point));
            }
            SelectStart::At(_) => {}
        }
    }

    fn start_selection_press(&self, page: &mut Page, contain: Option<NodeId>, out: &mut ScriptOutcome, update: impl FnOnce(&mut Document)) {
        let press = SelectionPress { contain, focus: page.state.focused, document: page.doc.weak_identity() };
        self.change_document_selection(page, out, update);
        if out.navigation.is_none() && press.document.is_for(&page.doc) && !self.selection_focus_changed(page, &press, out) {
            page.pointer.selection_press = Some(press);
        }
    }

    fn selection_focus_changed(&self, page: &mut Page, press: &SelectionPress, out: &mut ScriptOutcome) -> bool {
        if page.state.focused == press.focus {
            return false;
        }
        if let Some(control) = page.state.focused.filter(|&node| page.doc.supports_control_selection(node)) {
            if let Some(parent) = page.doc.parent(control) {
                let caret = BoundaryPoint { node: parent, offset: page.doc.index_of(control) };
                self.change_document_selection(page, out, |doc| doc.set_selection(caret, caret));
            }
        }
        true
    }

    fn extend_pointer_selection(&self, page: &mut Page, x: f32, y: f32, out: &mut ScriptOutcome) {
        let Some(press) = page.pointer.selection_press.take() else { return };
        if page.pointer.down.is_none() || !press.document.is_for(&page.doc) || self.selection_focus_changed(page, &press, out) {
            return;
        }
        if page.pointer.dragged {
            let (dx, dy) = (x + page.page_scroll.0, y + page.page_scroll.1);
            if let Some(mut point) = page.position_at(&page.fonts, dx, dy) {
                if let Some(root) = press.contain.filter(|&root| page.doc.is_connected(root) && point.node != root && !page.doc.is_ancestor(root, point.node)) {
                    let start = BoundaryPoint { node: root, offset: 0 };
                    point = if page.doc.compare_points(point, start).is_lt() { start } else { BoundaryPoint { node: root, offset: page.doc.node_length(root) } };
                }
                if page.doc.selection().map(|s| s.focus()) != Some(point) {
                    self.change_document_selection(page, out, |doc| doc.extend_selection(point));
                }
            }
        }
        if out.navigation.is_none() && press.document.is_for(&page.doc) && !self.selection_focus_changed(page, &press, out) {
            page.pointer.selection_press = Some(press);
        }
    }

    /// Press and release the primary button at viewport point `(x, y)`.
    pub fn click_at(&self, page: &mut Page, x: f32, y: f32, m: Modifiers) -> PointerUp {
        let mut out = self.pointer_move(page, x, y, m);
        let down = self.pointer_down(page, x, y, BUTTON_PRIMARY, m);
        out.merge(down.outcome);
        let mut up = self.pointer_up(page, x, y, BUTTON_PRIMARY, m);
        out.merge(std::mem::take(&mut up.outcome));
        up.outcome = out;
        up
    }

    /// Dispatch a `click` to `target` and run its activation behaviour if
    /// it was not cancelled. `at` = viewport coordinates of the pointer
    /// (None for synthetic clicks: the element's centre is used).
    pub fn click_element(&self, page: &mut Page, target: NodeId, at: Option<(f32, f32)>, m: Modifiers) -> (ClickAction, ScriptOutcome) {
        self.click_element_depth(page, ClickTarget::Element(target), at, m, 0, u8::from(at.is_some()), &mut false)
    }

    /// Run the same activation behaviour, with an explicit MouseEvent.detail.
    pub fn click_element_counted(&self, page: &mut Page, target: NodeId, at: Option<(f32, f32)>, m: Modifiers, count: u8) -> (ClickAction, ScriptOutcome) {
        self.click_element_depth(page, ClickTarget::Element(target), at, m, 0, count.max(1), &mut false)
    }

    /// Native Enter or Space activation of a focused disclosure summary.
    pub fn summary_key_default(&self, page: &mut Page, key: &str, pressed: bool, prevented: bool, modifiers: Modifiers) -> Option<ScriptOutcome> {
        let space = matches!(key, " " | "Spacebar");
        if !space && !(key == "Enter" && pressed) {
            return None;
        }
        let space_press = if space { page.pointer.summary_space_press.take() } else { None };
        if prevented || modifiers.ctrl || modifiers.alt || modifiers.meta {
            return None;
        }
        let node = page.state.focused.filter(|&n| page.doc.is_connected(n))?;
        let target = if page.doc.has_default_details_summary(node) {
            ClickTarget::DefaultSummary(node)
        } else if page.doc.is_element(node, "summary") && activation_element(&page.doc, node) == Some(node) {
            ClickTarget::Element(node)
        } else {
            return None;
        };
        if !page.rendered_focusable(node) {
            return None;
        }
        if space && pressed {
            page.pointer.summary_space_press = Some(node);
            return Some(ScriptOutcome::default());
        }
        if space && space_press != Some(node) {
            return None;
        }
        Some(self.click_element_depth(page, target, None, modifiers, 0, 0, &mut false).1)
    }

    /// The user follows link `a`: its `target` selects the browsing context
    /// as it does for a script's click. The current one and a new tab are
    /// left to the embedder.
    fn follow_user_link(&self, page: &mut Page, a: NodeId, url: Url, m: Modifiers) -> ClickAction {
        let referrer_policy = link_referrer_policy(&page.doc, a);
        // The user's own "open in a new tab" takes no notice of the target,
        // and `allow-popups` covers only what the document asks for.
        if m.ctrl || m.meta {
            return ClickAction::Navigate { url, new_tab: true, referrer_policy };
        }
        let (target, noopener, noreferrer) = rabbithole_script::link_target(&page.doc, a);
        let name = target.unwrap_or_default();
        let pressed = std::mem::replace(&mut page.script.user_press, true);
        let mut env = EngineEnv { engine: self, page };
        let action = match rabbithole_script::choose_navigable(&env, &name, noopener) {
            Navigable::Current => ClickAction::Navigate { url, new_tab: false, referrer_policy },
            Navigable::Frame(id) => {
                env.navigate_frame(id, &url.to_string(), referrer_policy);
                ClickAction::Changed
            }
            Navigable::New if env.sandbox_flags() & rabbithole_script::SANDBOX_NO_POPUPS != 0 => ClickAction::None,
            Navigable::New => {
                let request = AuxWindowOpen { url: Some(url.clone()), name, noopener, noreferrer, referrer_policy, geometry: Default::default() };
                match env.open_aux_window(request) {
                    Some(_) => ClickAction::Changed,
                    None => ClickAction::Navigate { url, new_tab: true, referrer_policy },
                }
            }
        };
        page.script.user_press = pressed;
        action
    }

    fn click_element_depth(&self, page: &mut Page, click: ClickTarget, at: Option<(f32, f32)>, m: Modifiers, depth: u32, count: u8, dispatched: &mut bool) -> (ClickAction, ScriptOutcome) {
        let (target, default_summary) = match click {
            ClickTarget::Element(target) => (target, false),
            ClickTarget::DefaultSummary(target) => (target, true),
        };
        let mut out = ScriptOutcome::default();
        let document = page.doc.weak_identity();
        if chain(&page.doc, target).into_iter().any(|n| is_disabled_control(&page.doc, n)) {
            return (ClickAction::None, out);
        }
        let (x, y) = at.unwrap_or_else(|| {
            page.rect_of(target)
                .map(|r| (r.x + r.w / 2.0 - page.page_scroll.0, r.y + r.h / 2.0 - page.page_scroll.1))
                .unwrap_or((0.0, 0.0))
        });
        let act = if default_summary { Some(target) } else { activation_element(&page.doc, target) };
        let kind = act.map(|a| control_kind(&page.doc, a)).unwrap_or(ControlKind::Other);
        let image_coordinates = act.filter(|&node| {
            page.doc.is_image_submit_button(node) && page.images.get(&node).is_some_and(|image| !image.broken)
        }).zip(at)
            .and_then(|(node, (x, y))| EngineEnv { engine: self, page: &mut *page }.mouse_offset(node, x, y))
            .map(|(x, y)| (x as i32, y as i32));
        let is_input_or_button = act.map(|a| matches!(page.doc.tag(a), Some("input" | "button"))).unwrap_or(false);
        // Legacy pre-activation: checkboxes and radios change before the
        // click is dispatched and revert if it is cancelled.
        let mut saved: Vec<(NodeId, bool)> = Vec::new();
        let mut indeterminate = None;
        if let (Some(a), true, ControlKind::Checkbox | ControlKind::Radio) = (act, is_input_or_button, kind) {
            saved.push((a, page.doc.is_checked(a)));
            if kind == ControlKind::Radio {
                let name = page.doc.attr(a, "name").map(|s| s.to_string());
                if let Some(name) = name {
                    let scope = page.form_of(a).unwrap_or(Document::ROOT);
                    for n in page.doc.descendants(scope).collect::<Vec<_>>() {
                        if n != a && control_kind(&page.doc, n) == ControlKind::Radio && page.doc.attr(n, "name") == Some(name.as_str()) {
                            saved.push((n, page.doc.is_checked(n)));
                        }
                    }
                }
            }
            page.toggle_control(a);
            if kind == ControlKind::Checkbox && page.doc.attr(a, "data-rh-indeterminate").is_some() {
                page.doc.set_state_attr(a, "data-rh-indeterminate", None);
                indeterminate = Some(a);
            }
            self.restyle(page);
            out.relayout = true;
        }
        *dispatched = true;
        let path = chain(&page.doc, target);
        let prevented = self.dispatch_into(page, &mut out, target, "click", counted_mouse(x, y, BUTTON_PRIMARY, m, count));
        out.default_prevented = prevented;
        // Do not apply old activation nodes or roll back their checked state
        // into a replacement document with recycled NodeIds.
        if !document.is_for(&page.doc) { return (ClickAction::None, out); }
        if prevented {
            if !saved.is_empty() {
                if let Some(n) = indeterminate {
                    page.doc.set_state_attr(n, "data-rh-indeterminate", Some(""));
                }
                for (n, checked) in saved {
                    page.doc.set_checked(n, Some(checked));
                }
                self.restyle(page);
                out.relayout = true;
            }
            return (ClickAction::None, out);
        }
        // A script-requested navigation from the click handler wins.
        if out.navigation.is_some() {
            return (ClickAction::None, out);
        }
        if at.is_some() && self.activate_carousel(page, target, x, y) {
            out.relayout = true;
            return (ClickAction::None, out);
        }
        let act = if default_summary { act } else { link_after_click(&page.doc, &path, act).or(act) };
        let Some(a) = act else { return (ClickAction::None, out) };
        if !page.doc.is_connected(a) {
            return (ClickAction::None, out);
        }
        let tag = page.doc.tag(a).unwrap_or("").to_string();
        if tag == "button" && page.doc.attr(a, "commandfor").is_some() {
            if let Some(command) = self.activate_button_command(page, a) {
                out.merge(command);
                return (ClickAction::Changed, out);
            }
        }
        if page.doc.popover_click_activates(a, target) && page.doc.attr(a, "disabled").is_none()
            && (kind == ControlKind::Button || matches!(kind, ControlKind::Reset | ControlKind::Submit) && page.form_of(a).is_none()) {
            out.merge(self.popover_action(page, a, false, true));
            return (ClickAction::Changed, out);
        }
        let details = if default_summary && page.doc.has_default_details_summary(a) {
            Some(a)
        } else if tag == "summary" {
            page.doc.parent(a)
        } else {
            None
        };
        if let Some(details) = details {
            out.merge(self.toggle_details_from_user(page, details));
            return (ClickAction::Changed, out);
        }
        let action = match tag.as_str() {
            "a" | "area" if is_javascript_url(page.doc.attr(a, "href").unwrap_or("")) => {
                // `javascript:` links run their code in the page.
                let href = page.doc.attr(a, "href").unwrap_or("").trim().to_string();
                if self.scripting && !page.frame_scripts_disabled && !self.csp_blocks_javascript_url(page, a, &href) {
                    let code = rabbithole_net::url::percent_decode(&href["javascript:".len()..]);
                    let (_, o) = self.eval_with_outcome(page, &code);
                    out.merge(o);
                }
                ClickAction::Changed
            }
            "a" | "area" => match page.link_of(a).filter(|url| !page.refuses_local(url)) {
                Some(url) => self.follow_user_link(page, a, url, m),
                None => ClickAction::None,
            },
            "label" => {
                // Clicks on interactive content inside the label are theirs.
                let inner_interactive = chain(&page.doc, target).into_iter().take_while(|&n| n != a).any(|n| {
                    matches!(page.doc.tag(n), Some("button" | "input" | "select" | "textarea"))
                        || page.doc.tag(n) == Some("a") && page.doc.attr(n, "href").is_some()
                });
                match labeled_control(&page.doc, a) {
                    Some(c) if !inner_interactive && c != target && depth < 2 => {
                        match control_kind(&page.doc, c) {
                            ControlKind::Text | ControlKind::Password | ControlKind::TextArea | ControlKind::Select | ControlKind::Other => {
                                out.merge(self.focus_element(page, Some(c)));
                                ClickAction::FocusControl(c)
                            }
                            _ => {
                                let (act, o) = self.click_element_depth(page, ClickTarget::Element(c), None, m, depth + 1, count, dispatched);
                                out.merge(o);
                                act
                            }
                        }
                    }
                    _ => ClickAction::None,
                }
            }
            _ => match kind {
                ControlKind::Checkbox | ControlKind::Radio => {
                    let changed = saved.first().map(|&(n, was)| page.doc.is_checked(n) != was).unwrap_or(false);
                    if changed {
                        self.dispatch_into(page, &mut out, a, "input", crate::scripting::input_init(None));
                        if !document.is_for(&page.doc) { return (ClickAction::None, out); }
                        self.dispatch_into(page, &mut out, a, "change", plain_init(false));
                        if !document.is_for(&page.doc) { return (ClickAction::None, out); }
                    }
                    ClickAction::Changed
                }
                ControlKind::Submit => match page.form_of(a) {
                    Some(form) if page.doc.is_submit_button(a) && !page.doc.form_control_disabled(a) => {
                        if let Some(coordinates) = image_coordinates.filter(|_| page.doc.is_image_submit_button(a)) {
                            page.doc.set_image_submit_coordinates(a, coordinates);
                        }
                        let submission = self.submit_form_from_user(page, form, Some(a));
                        out.default_prevented = submission.default_prevented;
                        out.merge(submission);
                        ClickAction::Changed
                    }
                    _ => ClickAction::None,
                },
                ControlKind::Reset => match page.form_of(a) {
                    Some(form) => {
                        let prevented = self.dispatch_into(page, &mut out, form, "reset", plain_init(true));
                        if !document.is_for(&page.doc) { return (ClickAction::None, out); }
                        if !prevented {
                            page.reset_form(form);
                            self.restyle(page);
                            out.relayout = true;
                        }
                        ClickAction::Changed
                    }
                    None => ClickAction::None,
                },
                _ => ClickAction::None,
            },
        };
        (action, out)
    }
}
