//! Touch input: Pointer Events with `pointerType` "touch" (implicit pointer
//! capture), Touch Events, the effective CSS `touch-action`, and the hand-off
//! to the compatibility mouse events of a tap (see
//! `PointerState::touch_compat` in the pointer module).
//!
//! Every finger that is down is tracked, each with its own pointer, capture
//! and hover; the compatibility mouse events belong to the primary one (the
//! finger that went down when no other was). The embedder decides who owns
//! the gesture: it calls
//! [`Engine::touch_pointer_cancel`] when the browser takes it (pan/scroll),
//! after which touch events continue but pointer events stop.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rabbithole_dom::{Document, DocumentWeak, NodeId};
use rabbithole_gfx::Rect;
use rabbithole_layout::LayoutBox;
use rabbithole_style::{ComputedStyle, Position};
use rabbithole_script::{EventDetail, EventInit, PointerDetail, TouchDetail, TouchPoint};

use crate::control_input::Slide;
use crate::pointer::{chain, pointer_target, Modifiers};
use crate::scripting::ScriptOutcome;
use crate::{Engine, Page};

/// The touch behaviours a page allows (CSS `touch-action`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TouchAction(pub u8);

impl TouchAction {
    pub const PAN_X: TouchAction = TouchAction(1);
    pub const PAN_Y: TouchAction = TouchAction(2);
    pub const PINCH: TouchAction = TouchAction(4);
    pub const DOUBLE_TAP: TouchAction = TouchAction(8);
    pub const AUTO: TouchAction = TouchAction(15);
    pub const NONE: TouchAction = TouchAction(0);
    pub const MANIPULATION: TouchAction = TouchAction(7);

    pub fn bits(self) -> u8 {
        self.0
    }

    pub fn from_bits(bits: u8) -> TouchAction {
        TouchAction(bits & 15)
    }

    pub fn contains(self, other: TouchAction) -> bool {
        self.0 & other.0 == other.0
    }

    /// May the browser pan along the vertical (`true`) or horizontal axis?
    pub fn allows_pan(self, vertical: bool) -> bool {
        self.contains(if vertical { TouchAction::PAN_Y } else { TouchAction::PAN_X })
    }

    /// The value of one element's `touch-action` declaration.
    fn parse(value: &str) -> TouchAction {
        match value {
            "auto" => return TouchAction::AUTO,
            "none" => return TouchAction::NONE,
            "manipulation" => return TouchAction::MANIPULATION,
            _ => {}
        }
        let mut bits = 0;
        for word in value.split_ascii_whitespace() {
            bits |= match word {
                "pan-x" | "pan-left" | "pan-right" => TouchAction::PAN_X.0,
                "pan-y" | "pan-up" | "pan-down" => TouchAction::PAN_Y.0,
                "pinch-zoom" => TouchAction::PINCH.0,
                _ => 0,
            };
        }
        TouchAction(bits)
    }
}

impl Default for TouchAction {
    fn default() -> TouchAction {
        TouchAction::AUTO
    }
}

impl std::ops::BitAnd for TouchAction {
    type Output = TouchAction;
    fn bitand(self, rhs: TouchAction) -> TouchAction {
        TouchAction(self.0 & rhs.0)
    }
}

impl std::ops::BitOr for TouchAction {
    type Output = TouchAction;
    fn bitor(self, rhs: TouchAction) -> TouchAction {
        TouchAction(self.0 | rhs.0)
    }
}

/// The most areas a frame carries (see [`TouchAreas::add`]).
pub const MAX_TOUCH_AREAS: usize = 64;

/// What `TouchArea::action` tells: the pans and the pinch zoom `touch-action`
/// allows. (The double tap is left to the page's own answer.)
const PLACED: u8 = TouchAction::PAN_X.0 | TouchAction::PAN_Y.0 | TouchAction::PINCH.0;

/// A box where a finger needs more than the browser's own answer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TouchArea {
    /// Document CSS px, or viewport CSS px when `fixed`.
    pub rect: Rect,
    pub fixed: bool,
    /// A listener that may cancel the touch hears a finger here.
    pub listener: bool,
    /// The pans and the pinch zoom `touch-action` allows here (`TouchAction` bits).
    pub action: u8,
    /// Some `touch-action` in this box could not be placed: only the page
    /// knows it.
    pub unknown: bool,
}

/// Where a touch can be cancelled, and where `touch-action` forbids a pan:
/// elsewhere a pan need not wait for the page.
#[derive(Debug, Clone, PartialEq)]
pub struct TouchAreas {
    /// A listener that may cancel can be anywhere.
    pub everywhere: bool,
    /// The same everywhere (that of the root or body).
    pub action: u8,
    /// Some `touch-action` could not be placed: only the page knows it.
    pub action_unknown: bool,
    pub areas: Vec<TouchArea>,
    /// Boxes (`true`: fixed) of the elements whose `touchstart` or
    /// `pointerdown` listeners may add a blocking one as the finger goes
    /// down. Those of the window, the document and the body are left out:
    /// every finger would wait for them.
    pub starts: Vec<(Rect, bool)>,
    /// Such an element can be anywhere.
    pub start_everywhere: bool,
}

/// Nothing known: ask.
impl Default for TouchAreas {
    fn default() -> TouchAreas {
        TouchAreas { everywhere: true, action_unknown: true, start_everywhere: true, ..TouchAreas::nowhere() }
    }
}

impl TouchAreas {
    pub fn nowhere() -> TouchAreas {
        TouchAreas { everywhere: false, action: PLACED, action_unknown: false, areas: Vec::new(), starts: Vec::new(), start_everywhere: false }
    }

    fn at(&self, css: (f32, f32), scroll: (f32, f32)) -> impl Iterator<Item = &TouchArea> {
        self.areas.iter().filter(move |a| {
            if a.fixed { a.rect.contains(css.0, css.1) } else { a.rect.contains(css.0 + scroll.0, css.1 + scroll.1) }
        })
    }

    /// Can a listener cancel a finger that goes down at viewport point `css`
    /// of a page scrolled to `scroll`?
    pub fn listens_at(&self, css: (f32, f32), scroll: (f32, f32)) -> bool {
        self.everywhere || self.at(css, scroll).any(|a| a.listener)
    }

    /// Can only the page say what `touch-action` allows there?
    pub fn unknown_at(&self, css: (f32, f32), scroll: (f32, f32)) -> bool {
        self.action_unknown || self.at(css, scroll).any(|a| a.unknown)
    }

    /// The pans the placed `touch-action` allows there.
    pub fn action_at(&self, css: (f32, f32), scroll: (f32, f32)) -> u8 {
        self.at(css, scroll).fold(self.action, |bits, a| bits & a.action)
    }

    /// May the page add a listener that cancels as a finger goes down there?
    pub fn may_add_at(&self, css: (f32, f32), scroll: (f32, f32)) -> bool {
        self.start_everywhere || self.starts.iter().any(|(r, fixed)| {
            if *fixed { r.contains(css.0, css.1) } else { r.contains(css.0 + scroll.0, css.1 + scroll.1) }
        })
    }

    fn start_anywhere(&mut self) {
        self.start_everywhere = true;
        self.starts.clear();
    }

    fn add_start(&mut self, r: Rect, fixed: bool) {
        if self.start_everywhere || r.w <= 0.0 || r.h <= 0.0 {
            return;
        }
        let covered = |(a, f): &(Rect, bool)| *f == fixed && a.x <= r.x && a.y <= r.y && a.right() >= r.right() && a.bottom() >= r.bottom();
        if self.starts.iter().any(covered) {
            return;
        }
        if self.starts.len() >= MAX_TOUCH_AREAS || ![r.x, r.y, r.w, r.h].iter().all(|v| v.is_finite()) {
            self.start_anywhere();
            return;
        }
        self.starts.push((r, fixed));
    }

    /// Listeners can no longer be placed.
    fn listen_everywhere(&mut self) {
        self.everywhere = true;
        self.areas.retain(|a| a.action != PLACED || a.unknown);
        self.areas.iter_mut().for_each(|a| a.listener = false);
    }

    /// Add an area. Past `MAX_TOUCH_AREAS`, or for one that is not a number,
    /// what it says is said of the whole page.
    fn add(&mut self, mut area: TouchArea) {
        area.listener &= !self.everywhere;
        let r = area.rect;
        if (!area.listener && area.action == PLACED && !area.unknown) || r.w <= 0.0 || r.h <= 0.0 {
            return;
        }
        if ![r.x, r.y, r.w, r.h].iter().all(|v| v.is_finite()) {
            self.lose(area);
            return;
        }
        let covered = |a: &TouchArea| a.fixed == area.fixed && (a.listener || !area.listener) && (a.unknown || !area.unknown) && a.action & area.action == a.action
            && a.rect.x <= r.x && a.rect.y <= r.y && a.rect.right() >= r.right() && a.rect.bottom() >= r.bottom();
        if self.areas.iter().any(covered) {
            return;
        }
        if self.areas.len() >= MAX_TOUCH_AREAS {
            if area.listener {
                self.listen_everywhere();
                area.listener = false;
            }
            if area.action == PLACED && !area.unknown {
                return;
            }
            if self.areas.len() >= MAX_TOUCH_AREAS {
                self.action_unknown = true;
                return;
            }
        }
        self.areas.push(area);
    }

    /// An area that cannot be placed.
    fn lose(&mut self, area: TouchArea) {
        if area.listener {
            self.listen_everywhere();
        }
        self.action_unknown |= area.unknown || area.action != PLACED;
    }
}

/// The kept answer of `Engine::touch_areas`: the counts of style and layout
/// updates, the listeners and the child documents it was computed for.
pub(crate) type TouchAreasCache = std::cell::RefCell<Option<((u64, (u64, u64), Vec<ChildTouch>), Arc<TouchAreas>)>>;

/// What the document in a frame, and those below it, do with a finger.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ChildTouch {
    /// The frame's element.
    owner: NodeId,
    /// A listener may cancel a touch.
    listener: bool,
    /// A listener hears a finger go down.
    starts: bool,
    /// Some element has a `touch-action`.
    action: bool,
}

/// What a node's place in the tree says about its boxes.
#[derive(Clone, Copy)]
struct Reach {
    /// It or an ancestor has a listener.
    listener: bool,
    /// It or an ancestor below the body hears a finger go down.
    starts: bool,
    /// The pans `touch-action` allows on it and its ancestors.
    action: u8,
    /// It is a frame whose document has a `touch-action`.
    unknown: bool,
    /// It or an ancestor can be painted away from its layout box
    /// (transformed, sticky, animated).
    unplaceable: bool,
}

impl Default for Reach {
    fn default() -> Reach {
        Reach { listener: false, starts: false, action: PLACED, unknown: false, unplaceable: false }
    }
}

/// Is a box with this style painted somewhere else than it was laid out, or
/// can it be without a new layout?
fn moves(s: &ComputedStyle) -> bool {
    s.has_transform() || s.position == Position::Sticky || s.animations.iter().any(|a| a.name != "none")
}

/// The `touch-action` of `node` alone, if it says anything. A slider leaves
/// the browser only the pans across its track, as in other browsers.
fn own_touch_action(page: &Page, node: NodeId) -> Option<TouchAction> {
    // (The user freed the page.)
    if page.overlays_freed() && (Some(node) == page.doc.html_element() || Some(node) == page.doc.body()) { return None; }
    let declared = page.styles.get(node)
        .and_then(|s| rabbithole_style::props::keyword_props::declared(s, "touch-action"))
        .map(TouchAction::parse);
    let across = page.upright_slider(node)
        .map(|tall| TouchAction(TouchAction::PINCH.0 | if tall { TouchAction::PAN_X.0 } else { TouchAction::PAN_Y.0 }));
    match (declared, across) {
        (Some(a), Some(b)) => Some(a & b),
        (a, b) => a.or(b),
    }
}

/// The pans `node`'s own `touch-action` allows.
fn declared_pans(page: &Page, node: NodeId) -> u8 {
    own_touch_action(page, node).map_or(PLACED, |a| a.0 & PLACED)
}

struct AreaWalk<'a> {
    page: &'a Page,
    listeners: HashSet<NodeId>,
    starts: HashSet<NodeId>,
    /// Frames whose document has a `touch-action`.
    unknown: HashSet<NodeId>,
    reach: HashMap<NodeId, Reach>,
    /// Some element forbids a pan.
    forbids: bool,
    out: TouchAreas,
}

/// Where the walk of the box tree is.
#[derive(Clone, Copy, Default)]
struct Place {
    fixed: bool,
    /// The box of the outermost scroll container around: what is in it is
    /// scrolled and clipped to it.
    scroller: Option<Rect>,
    /// That box may be painted somewhere else than it was laid out.
    moved: bool,
    /// The pans `touch-action` allows on it.
    action: u8,
    /// It is the containing block of the absolutely positioned boxes in it.
    contains: bool,
    /// Below an out-of-flow box inside a scroll container, which may not
    /// be scrolled or clipped with it.
    escapes: bool,
}

impl AreaWalk<'_> {
    /// Has `node`, or its shadow tree, a listener?
    fn listens(&self, set: &HashSet<NodeId>, node: NodeId) -> bool {
        set.contains(&node) || self.page.doc.shadow_root(node).is_some_and(|r| set.contains(&r))
    }

    fn reach(&mut self, node: NodeId) -> Reach {
        let mut chain = Vec::new();
        let mut cur = Some(node);
        let mut reach = Reach::default();
        while let Some(n) = cur {
            if let Some(r) = self.reach.get(&n) {
                reach = *r;
                break;
            }
            chain.push(n);
            cur = self.page.doc.flat_parent(n);
        }
        for n in chain.into_iter().rev() {
            reach.listener |= self.listens(&self.listeners, n);
            reach.starts |= self.listens(&self.starts, n);
            reach.action &= declared_pans(self.page, n);
            reach.unknown |= self.unknown.contains(&n);
            reach.unplaceable |= self.page.styles.get(n).is_some_and(|s| moves(s));
            self.reach.insert(n, reach);
        }
        reach
    }

    /// Does a box of a node that reaches `reach` need an area?
    fn wanted(&self, reach: &Reach) -> bool {
        reach.listener || reach.starts || reach.unknown || reach.action != self.out.action
    }

    fn add(&mut self, rect: Rect, reach: Reach, place: Place) {
        if reach.starts {
            self.out.add_start(place.scroller.unwrap_or(rect), place.fixed);
            if place.escapes {
                self.out.add_start(rect, place.fixed);
            }
        }
        let area = |rect| TouchArea { rect, fixed: place.fixed, listener: reach.listener, action: reach.action, unknown: reach.unknown };
        match place.scroller {
            None => self.out.add(area(rect)),
            Some(clip) => {
                // Somewhere in it (a scroll moves what it holds): what this box forbids is not
                // forbidden to the rest, so there the page is asked. What the clip itself
                // allows is in its own area.
                let unknown = reach.unknown || reach.action != place.action;
                self.out.add(TouchArea { action: PLACED, unknown, ..area(clip) });
                if place.escapes {
                    self.out.add(area(rect));
                }
            }
        }
    }

    /// A box that cannot be placed: it is at most in what clips it.
    fn lose(&mut self, rect: Rect, reach: Reach, place: Place) {
        if let Some(clip) = place.scroller.filter(|_| !place.moved && !place.escapes) {
            if reach.starts {
                self.out.add_start(clip, place.fixed);
            }
            // What the clip itself allows is in its own area.
            let unknown = reach.unknown || reach.action != place.action;
            self.out.add(TouchArea { rect: clip, fixed: place.fixed, listener: reach.listener, action: PLACED, unknown });
            return;
        }
        if reach.starts {
            self.out.start_anywhere();
        }
        self.out.lose(TouchArea { rect, fixed: place.fixed, listener: reach.listener, action: reach.action, unknown: reach.unknown });
    }

    /// Nothing more to learn.
    fn done(&self) -> bool {
        self.out.everywhere && ((!self.forbids && self.unknown.is_empty()) || self.out.action_unknown) && (self.starts.is_empty() || self.out.start_everywhere)
    }

    fn walk(&mut self, b: &LayoutBox, mut place: Place) {
        if self.done() {
            return;
        }
        if b.fixed {
            place = Place { fixed: true, ..Place::default() };
        }
        place.escapes |= place.scroller.is_some()
            && (b.style.overlay || b.style.position == Position::Fixed || b.style.position == Position::Absolute && !place.contains);
        if place.scroller.is_none() {
            place.moved |= b.moves_contents() || b.is_fragmented();
        }
        let inherited = b.node.map(|n| self.reach(n));
        if let Some(reach) = inherited.filter(|r| self.wanted(r)) {
            let mut r = b.rect;
            if b.marker.is_some() {
                // The marker is outside the box.
                let w = 3.0 * b.style.font_size;
                r = Rect::new(r.x - w, r.y, r.w + 2.0 * w, r.h);
            }
            if reach.unplaceable || moves(&b.style) || b.moves_contents() || b.is_fragmented() {
                self.lose(r, reach, place);
            } else {
                self.add(r, reach, place);
            }
        }
        for line in &b.lines {
            for f in &line.fragments {
                let Some(reach) = f.node.map(|n| self.reach(n)).or(inherited).filter(|r| self.wanted(r)) else { continue };
                if reach.unplaceable || b.moves_contents() {
                    self.lose(f.rect, reach, place);
                } else {
                    self.add(f.rect, reach, place);
                }
            }
        }
        if b.scroll_container && place.scroller.is_none() {
            place.scroller = Some(b.rect);
            place.contains = b.style.establishes_abs_containing_block();
            place.moved |= inherited.is_none_or(|r| r.unplaceable);
            place.action = inherited.map_or(PLACED, |r| r.action);
        }
        for c in &b.children {
            self.walk(c, place);
        }
    }
}

/// `nodes` have listeners that may cancel a touch; `anywhere`: so has the
/// window or another document. `starts` hear a finger go down. What a child
/// document does is said of its frame.
fn areas_of(page: &Page, anywhere: bool, mut nodes: Vec<NodeId>, mut starts: Vec<NodeId>, children: &[ChildTouch]) -> TouchAreas {
    let doc = &page.doc;
    let root = [Some(Document::ROOT), doc.html_element(), doc.body()];
    let declared: Vec<NodeId> = if uses_touch_action_in(page) {
        page.styles.styles.iter().enumerate()
            .filter(|(n, s)| s.is_some() && declared_pans(page, *n) != PLACED)
            .map(|(n, _)| n).collect()
    } else {
        Vec::new()
    };
    let mut out = TouchAreas::nowhere();
    if anywhere || nodes.iter().any(|&n| root.contains(&Some(n))) {
        out.listen_everywhere();
    }
    for &n in declared.iter().filter(|&&n| root.contains(&Some(n))) {
        out.action &= declared_pans(page, n);
    }
    starts.retain(|n| !root.contains(&Some(*n)));
    nodes.extend(children.iter().filter(|c| c.listener).map(|c| c.owner));
    starts.extend(children.iter().filter(|c| c.starts).map(|c| c.owner));
    let unknown: HashSet<NodeId> = children.iter().filter(|c| c.action).map(|c| c.owner).collect();
    let starts: HashSet<NodeId> = starts.into_iter().collect();
    let mut walk = AreaWalk { page, listeners: nodes.iter().copied().collect(), starts: starts.clone(), unknown, reach: HashMap::new(), forbids: !declared.is_empty(), out };
    // (node, listener, hears the start)
    let seeds = nodes.iter().map(|&n| (n, true, false)).chain(declared.iter().map(|&n| (n, false, false))).chain(starts.iter().map(|&n| (n, false, true)));
    for (n, listener, start) in seeds {
        if n >= doc.nodes.len() || !doc.is_connected(n) {
            continue;
        }
        // An image map's area and the shapes inside an `<svg>` are hit
        // where no box of the layout tree says.
        let tag = |n: NodeId| doc.element(n).map(|e| e.tag.as_str());
        let mut hidden = tag(n) == Some("area");
        let mut cur = doc.flat_parent(n);
        while let Some(p) = cur {
            hidden |= tag(p) == Some("svg");
            cur = doc.flat_parent(p);
        }
        if hidden && start {
            walk.out.start_anywhere();
        } else if hidden {
            walk.out.lose(TouchArea { rect: Rect::new(0.0, 0.0, 0.0, 0.0), fixed: false, listener, action: if listener { PLACED } else { declared_pans(page, n) }, unknown: false });
        }
    }
    if !nodes.is_empty() || !declared.is_empty() || !walk.starts.is_empty() || !walk.unknown.is_empty() {
        walk.walk(&page.layout.root, Place::default());
    }
    walk.out
}

/// A step of a finger's sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TouchPhase {
    Start,
    Move,
    End,
    Cancel,
}

/// What a touch step did.
#[derive(Debug, Default)]
pub struct TouchResult {
    /// Element the sequence is delivered to (the iframe owner for a
    /// sequence handled inside an in-process frame).
    pub target: Option<NodeId>,
    /// A cancelable touch event of this step was cancelled.
    pub prevented: bool,
    /// Effective `touch-action` at the touchstart target.
    pub touch_action: TouchAction,
    pub outcome: ScriptOutcome,
}

#[derive(Debug, Clone)]
pub(crate) struct TouchSeq {
    id: u32,
    pointer_id: i32,
    /// No other finger was down when this one went down (`isPrimary`).
    primary: bool,
    /// The finger's pointer capture, current and requested, while another
    /// finger's is in the page (see [`TouchState::resident`]).
    capture: Option<NodeId>,
    pub(crate) pending: Option<NodeId>,
    /// The touchstart target: every touch event of the sequence goes there.
    target: NodeId,
    last: (f32, f32),
    touch_action: TouchAction,
    /// In-process iframe owner handling the whole sequence.
    frame: Option<NodeId>,
    pub(crate) pointer_cancelled: bool,
    /// `pointerup` was dispatched: later pointer events report no buttons.
    released: bool,
    start_prevented: bool,
    /// The finger went down on a slider.
    slide: Option<Slide>,
    /// Element the touch pointer is over (boundary events).
    hover: Option<NodeId>,
    document: DocumentWeak,
}

/// Touch state kept per page.
#[derive(Debug, Clone, Default)]
pub(crate) struct TouchState {
    /// The fingers that are down, in the order they went down.
    fingers: Vec<TouchSeq>,
    /// The finger whose capture is in `PointerState::capture` and the
    /// document's pending capture: the last one that stepped.
    resident: Option<u32>,
    /// 1: swallow the next compatibility press, 2: swallow its release.
    pub(crate) swallow: u8,
    /// `pointerdown` of the last sequence was cancelled: its compatibility
    /// `mousedown`/`mouseup` are not sent (the `click` still is).
    pub(crate) pointerdown_prevented: bool,
    /// pointerId of the last touch pointer (compatibility clicks carry it).
    pub(crate) last_pointer_id: i32,
}

impl TouchState {
    /// Is `id` the pointerId of a touch pointer that can still be captured?
    pub(crate) fn pointer_active(&self, id: i32) -> bool {
        self.finger(id).is_some_and(|s| !s.pointer_cancelled)
    }

    /// Is no finger down?
    pub(crate) fn is_idle(&self) -> bool {
        self.fingers.is_empty()
    }

    pub(crate) fn pointer_active_any(&self) -> bool {
        self.fingers.iter().any(|s| !s.pointer_cancelled)
    }

    fn finger(&self, pointer_id: i32) -> Option<&TouchSeq> {
        self.fingers.iter().find(|s| s.pointer_id == pointer_id)
    }

    fn finger_mut(&mut self, pointer_id: i32) -> Option<&mut TouchSeq> {
        self.fingers.iter_mut().find(|s| s.pointer_id == pointer_id)
    }

    /// The finger with this pointerId when its capture is stored with it,
    /// not in the page.
    pub(crate) fn parked(&mut self, pointer_id: i32) -> Option<&mut TouchSeq> {
        let resident = self.resident;
        self.finger_mut(pointer_id).filter(|s| resident != Some(s.id))
    }
}

/// Put finger `id`'s capture in the page, storing the previous finger's.
fn reside(page: &mut Page, id: u32) {
    let resident = page.pointer.touch.resident;
    if resident == Some(id) {
        return;
    }
    let (capture, pending) = (page.pointer.capture, page.doc.pending_pointer_capture());
    let fingers = &mut page.pointer.touch.fingers;
    if let Some(old) = fingers.iter_mut().find(|s| resident == Some(s.id)) {
        old.capture = capture;
        old.pending = pending;
    }
    let Some((capture, pending)) = fingers.iter().find(|s| s.id == id).map(|s| (s.capture, s.pending)) else { return };
    page.pointer.touch.resident = Some(id);
    page.pointer.capture = capture;
    page.doc.set_pending_pointer_capture(pending);
}

/// Forget finger `id` and its capture.
fn lift(page: &mut Page, id: u32) {
    page.pointer.touch.fingers.retain(|s| s.id != id);
    if page.pointer.touch.resident == Some(id) {
        page.pointer.touch.resident = None;
        page.pointer.capture = None;
        page.doc.set_pending_pointer_capture(None);
    }
}

const CONTACT_SIZE: f32 = 1.0;

/// `touch-action` intersected over `node` and its flat-tree ancestors.
pub(crate) fn effective_touch_action(page: &Page, node: NodeId) -> TouchAction {
    let mut action = TouchAction::AUTO;
    let mut cur = Some(node);
    while let Some(n) = cur {
        if let Some(own) = own_touch_action(page, n) {
            action = action & own;
            if action == TouchAction::NONE {
                break;
            }
        }
        cur = page.doc.flat_parent(n);
    }
    action
}

impl Page {
    /// Does a finger on `target` drag something of the page's, and not the
    /// page: an element there can cancel its touch, hears it go down, or keeps
    /// the page from being moved up and down with it? One that is the whole
    /// page (where a framework listens for all) does not count, nor does a link
    /// or a button that shows it is pressed.
    fn dragged_by_page(&self, target: NodeId) -> bool {
        let Some(host) = self.script.host.as_ref() else { return false };
        let whole = |n: NodeId| self.layout_rect_of(n)
            .is_some_and(|r| r.w >= self.viewport.width * 0.8 && r.h >= self.content_height().max(self.viewport.height) * 0.8);
        let root = [Some(Document::ROOT), self.doc.html_element(), self.doc.body()];
        std::iter::successors(Some(target), |&n| self.doc.flat_parent(n)).take_while(|&n| !root.contains(&Some(n))).any(|n| {
            let editable = self.doc.attr(n, "contenteditable").is_some_and(|v| !v.eq_ignore_ascii_case("false"));
            let pressed = matches!(self.doc.tag(n), Some("a" | "button")) || matches!(self.doc.attr(n, "role"), Some("button" | "link"));
            own_touch_action(self, n).is_some_and(|a| !a.allows_pan(true)) || self.doc.tag(n) == Some("canvas") || self.doc.attr(n, "draggable") == Some("true") || editable
                || (host.cancels(n, "touchstart") || !pressed && ["pointerdown", "mousedown"].into_iter().any(|ty| host.listens(n, ty))) && !whole(n)
        })
    }
}

fn uses_touch_action_in(page: &Page) -> bool {
    let generation = page.incr.generation();
    let own = match page.pointer.touch_action_cache.get() {
        Some((g, v)) if g == generation => v,
        _ => {
            let v = page.styles.styles.iter().enumerate()
                .any(|(n, s)| s.as_ref().is_some_and(|s| rabbithole_style::props::keyword_props::declared(s, "touch-action").is_some()) || page.is_slider(n));
            page.pointer.touch_action_cache.set(Some((generation, v)));
            v
        }
    };
    own || page.frames.children.iter().filter_map(|c| c.page.as_deref()).any(uses_touch_action_in)
}

fn touch_listeners_in(page: &Page) -> (bool, bool) {
    let (mut blocking, mut any) = page.script.host.as_ref().map_or((false, false), |h| h.touch_listeners());
    for child in page.frames.children.iter().filter_map(|c| c.page.as_deref()) {
        let (b, a) = touch_listeners_in(child);
        blocking |= b;
        any |= a;
    }
    (blocking, any)
}

/// Does a listener of the page, or of a document in it, hear a finger go
/// down?
fn hears_start(page: &Page) -> bool {
    page.script.host.as_ref().is_some_and(|h| !h.touch_targets().2.is_empty())
        || page.frames.children.iter().filter_map(|c| c.page.as_deref()).any(hears_start)
}

/// Pointer event data of a touch pointer.
#[derive(Clone, Copy)]
struct Ptr {
    pointer_id: i32,
    primary: bool,
    x: f32,
    y: f32,
    m: Modifiers,
}

impl Ptr {
    fn init(self, ty: &str, down: bool) -> EventInit {
        let changes_button = !matches!(ty, "pointermove" | "gotpointercapture" | "lostpointercapture");
        let bubbles = !matches!(ty, "pointerenter" | "pointerleave");
        let cancelable = matches!(ty, "pointerdown" | "pointermove" | "pointerup" | "pointerover" | "pointerout");
        EventInit {
            bubbles,
            cancelable,
            detail: Some(EventDetail::Pointer(Box::new(PointerDetail {
                x: self.x,
                y: self.y,
                button: if changes_button { 0 } else { -1 },
                buttons: u16::from(down),
                ctrl: self.m.ctrl,
                shift: self.m.shift,
                alt: self.m.alt,
                meta: self.m.meta,
                pointer_id: self.pointer_id,
                pointer_type: "touch",
                primary: self.primary,
                pressure: if down { 0.5 } else { 0.0 },
                width: CONTACT_SIZE,
                height: CONTACT_SIZE,
                count: 0,
            }))),
        }
    }
}

impl Engine {
    /// One finger event at viewport CSS point `(x, y)`. `cancelable`:
    /// whether touchstart/touchmove may be cancelled (false once the
    /// browser took the gesture). Start returns the effective `touch-action`
    /// at its target; other phases return the one recorded at Start.
    /// `prevented`: a cancelable touch event of this step was cancelled.
    #[allow(clippy::too_many_arguments)]
    pub fn touch(&self, page: &mut Page, phase: TouchPhase, id: u32, x: f32, y: f32, m: Modifiers, cancelable: bool) -> TouchResult {
        self.touch_step(page, phase, id, x, y, m, cancelable, None)
    }

    /// The browser started panning: `pointercancel`, `pointerout`,
    /// `pointerleave` and `lostpointercapture` for finger `id`. Touch events
    /// continue (non-cancelable moves, then the end via [`Engine::touch`]).
    pub fn touch_pointer_cancel(&self, page: &mut Page, id: u32, m: Modifiers) -> ScriptOutcome {
        let Some(seq) = page.pointer.touch.fingers.iter_mut().find(|s| s.id == id && !s.pointer_cancelled) else {
            return ScriptOutcome::default();
        };
        if let Some(node) = seq.frame {
            seq.pointer_cancelled = true;
            let r = self.touch_in_frame(page, node, move |child| TouchResult { outcome: self.touch_pointer_cancel(child, id, m), ..TouchResult::default() });
            return r.map(|r| r.outcome).unwrap_or_default();
        }
        let pointer_id = seq.pointer_id;
        reside(page, id);
        let mut out = ScriptOutcome::default();
        self.cancel_touch_pointer(page, &mut out, pointer_id, m);
        out
    }

    /// `(blocking, any)`: non-passive touchstart/touchmove listeners exist /
    /// any touch or pointer listener exists, in the page or an in-process
    /// frame.
    pub fn touch_listeners(&self, page: &Page) -> (bool, bool) {
        touch_listeners_in(page)
    }

    /// Does any element (page or in-process frames) have a computed
    /// `touch-action` other than `auto`? Cached per style generation.
    pub fn uses_touch_action(&self, page: &Page) -> bool {
        uses_touch_action_in(page)
    }

    /// Where a finger on this page may need the page's answer before it can
    /// pan (see [`TouchAreas`]). Computed again only when styles, the layout
    /// or the listeners changed.
    pub fn touch_areas(&self, page: &Page) -> Arc<TouchAreas> {
        let host = page.script.host.as_ref();
        let children: Vec<ChildTouch> = page.frames.children.iter()
            .filter_map(|c| c.page.as_deref().map(|p| ChildTouch { owner: c.node, listener: touch_listeners_in(p).0, starts: hears_start(p), action: uses_touch_action_in(p) }))
            .filter(|c| c.listener || c.starts || c.action)
            .collect();
        let key = (page.incr.tree_generation(), host.map_or((0, 0), |h| h.listener_revision()), children);
        let kept = page.pointer.touch_areas_cache.borrow().as_ref().filter(|(k, _)| *k == key).map(|(_, a)| a.clone());
        kept.unwrap_or_else(|| {
            let (anywhere, nodes, starts) = host.map_or_else(Default::default, |h| h.touch_targets());
            let areas = Arc::new(areas_of(page, anywhere, nodes, starts, &key.2));
            *page.pointer.touch_areas_cache.borrow_mut() = Some((key, areas.clone()));
            areas
        })
    }

    /// Does a listener that may cancel hear the events of finger `id`, which is
    /// down? Asked after a step of its sequence, so that one the page added
    /// in that step counts.
    pub fn touch_listening(&self, page: &Page, id: u32) -> bool {
        let Some(seq) = page.pointer.touch.fingers.iter().find(|s| s.id == id) else { return false };
        if let Some(node) = seq.frame {
            let child = page.frames.get(node).and_then(|c| c.page.as_deref());
            return child.is_none_or(|child| self.touch_listening(child, id));
        }
        let Some(host) = page.script.host.as_ref() else { return false };
        if host.touch_owned() { return true; }
        let (anywhere, nodes, _) = host.touch_targets();
        if anywhere {
            return true;
        }
        // Every node the events can pass: through slots and shadow roots.
        let nodes: HashSet<NodeId> = nodes.into_iter().collect();
        let doc = &page.doc;
        let (mut seen, mut left) = (HashSet::new(), vec![seq.target, Document::ROOT]);
        while let Some(n) = left.pop() {
            if !seen.insert(n) {
                continue;
            }
            if nodes.contains(&n) {
                return true;
            }
            left.extend([doc.parent(n), doc.flat_parent(n), doc.shadow_host(n)].into_iter().flatten());
        }
        false
    }

    /// `parent`: set for the page of an in-process frame, to whether the
    /// finger is primary in the whole page.
    #[allow(clippy::too_many_arguments)]
    fn touch_step(&self, page: &mut Page, phase: TouchPhase, id: u32, x: f32, y: f32, m: Modifiers, cancelable: bool, parent: Option<bool>) -> TouchResult {
        let nested = parent.is_some();
        match phase {
            TouchPhase::Start => self.touch_start(page, id, x, y, m, cancelable, parent),
            _ => {
                let Some(seq) = page.pointer.touch.fingers.iter().find(|s| s.id == id).cloned() else {
                    return TouchResult::default();
                };
                if let Some(node) = seq.frame {
                    return self.touch_frame_step(page, phase, node, &seq, x, y, m, cancelable, nested);
                }
                reside(page, id);
                match phase {
                    TouchPhase::Move => self.touch_move(page, seq, x, y, m, cancelable),
                    TouchPhase::End => self.touch_end(page, seq, x, y, m, nested),
                    _ => self.touch_cancel(page, seq, x, y, m, nested),
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn touch_frame_step(&self, page: &mut Page, phase: TouchPhase, node: NodeId, seq: &TouchSeq, x: f32, y: f32, m: Modifiers, cancelable: bool, nested: bool) -> TouchResult {
        let id = seq.id;
        let primary = seq.primary;
        let (cx, cy) = page.frame_viewport_point(node, x, y).unwrap_or((x, y));
        if let Some(s) = page.pointer.touch.finger_mut(seq.pointer_id) {
            s.last = (x, y);
        }
        let r = self.touch_in_frame(page, node, move |child| self.touch_step(child, phase, id, cx, cy, m, cancelable, Some(primary)));
        let mut r = r.unwrap_or_default();
        r.target = Some(node);
        r.touch_action = seq.touch_action;
        if matches!(phase, TouchPhase::End | TouchPhase::Cancel) {
            if !nested && primary {
                page.pointer.touch.swallow = u8::from(phase == TouchPhase::End && !seq.pointer_cancelled && (seq.start_prevented || r.prevented));
            }
            lift(page, id);
        }
        r
    }

    /// Run `f` on the child page of the in-process frame owned by `node`,
    /// then apply the child's side effects to this page.
    fn touch_in_frame(&self, page: &mut Page, node: NodeId, f: impl FnOnce(&mut Page) -> TouchResult) -> Option<TouchResult> {
        let i = Self::child_index(page, node)?;
        let id = page.frames.children[i].id;
        let mut r = self.with_child(page, i, f)?;
        let mut o = std::mem::take(&mut r.outcome);
        let mut out = ScriptOutcome::default();
        if let Some(index) = page.frames.index_after_callback(i, id) {
            page.frames.children[index].dirty = true;
        } else {
            o.navigation = None;
        }
        self.frame_side_effects(page, node, o, &mut out);
        if self.paint_frames(page) {
            out.relayout = true;
        }
        r.outcome = out;
        Some(r)
    }

    #[allow(clippy::too_many_arguments)]
    fn touch_start(&self, page: &mut Page, id: u32, x: f32, y: f32, m: Modifiers, cancelable: bool, parent: Option<bool>) -> TouchResult {
        // A new sequence replaces a stale one of the same finger (a lost
        // end/cancel), and fingers of a document that is gone.
        lift(page, id);
        let doc = &page.doc;
        page.pointer.touch.fingers.retain(|s| s.document.is_for(doc));
        let primary = parent.unwrap_or(page.pointer.touch.fingers.is_empty());
        if primary {
            page.pointer.scroll_from = None;
            // A frame's page may still hold a finger whose end was lost.
            while let Some(old) = page.pointer.touch.fingers.first().map(|s| s.id) {
                lift(page, old);
            }
            if parent.is_none() {
                page.pointer.touch.swallow = 0;
                page.pointer.touch.pointerdown_prevented = false;
            }
            page.pointer.touch.last_pointer_id = 2 + id as i32;
        }
        if let Some((node, cx, cy)) = page.frame_at_viewport(x, y) {
            let framed = self.touch_in_frame(page, node, move |child| self.touch_step(child, TouchPhase::Start, id, cx, cy, m, cancelable, Some(primary)));
            if let Some(mut r) = framed {
                let action = r.touch_action & effective_touch_action(page, node);
                page.pointer.touch.fingers.push(TouchSeq {
                    id,
                    pointer_id: 2 + id as i32,
                    primary,
                    capture: None,
                    pending: None,
                    target: node,
                    last: (x, y),
                    touch_action: action,
                    frame: Some(node),
                    pointer_cancelled: false,
                    released: false,
                    start_prevented: r.prevented,
                    slide: None,
                    hover: None,
                    document: page.doc.weak_identity(),
                });
                r.target = Some(node);
                r.touch_action = action;
                return r;
            }
        }
        let Some(target) = pointer_target(page, x, y).or_else(|| page.doc.html_element()) else {
            return TouchResult::default();
        };
        let document = page.doc.weak_identity();
        let touch_action = effective_touch_action(page, target);
        // (The first finger says whose touch it is.)
        if page.overlays_freed() && page.pointer.touch.fingers.is_empty() {
            let owned = page.dragged_by_page(target);
            if let Some(host) = page.script.host.as_ref() { host.set_touch_owned(owned); }
        }
        let seq = TouchSeq {
            id,
            pointer_id: 2 + id as i32,
            primary,
            capture: None,
            pending: None,
            target,
            last: (x, y),
            touch_action,
            frame: None,
            pointer_cancelled: false,
            released: false,
            start_prevented: false,
            slide: None,
            hover: None,
            document: document.clone(),
        };
        page.pointer.touch.fingers.push(seq);
        reside(page, id);
        let mut out = ScriptOutcome::default();
        let ptr = Ptr { pointer_id: 2 + id as i32, primary, x, y, m };
        self.touch_hover(page, &mut out, Some(target), ptr);
        if !document.is_for(&page.doc) {
            return TouchResult { target: Some(target), touch_action, outcome: out, ..TouchResult::default() };
        }
        // Implicit capture to the pointerdown target: requested now (so
        // `hasPointerCapture` is true in the handlers), `gotpointercapture`
        // fires before the next pointer event.
        page.doc.set_pending_pointer_capture(Some(target));
        if page.doc.is_connected(target) {
            let cancelled = self.dispatch_into(page, &mut out, target, "pointerdown", ptr.init("pointerdown", true));
            if primary {
                page.pointer.touch.pointerdown_prevented = cancelled;
            }
        }
        if !document.is_for(&page.doc) {
            return TouchResult { target: Some(target), touch_action, outcome: out, ..TouchResult::default() };
        }
        let prevented = self.dispatch_touch(page, &mut out, target, "touchstart", cancelable, &seq_point(id, target, x, y, true), m);
        let slide = Some(target).filter(|_| !prevented && document.is_for(&page.doc)).and_then(|node| Slide::begin(page, node, (x, y)));
        if let Some(seq) = page.pointer.touch.finger_mut(ptr.pointer_id) {
            seq.start_prevented = prevented;
            seq.slide = slide;
        }
        TouchResult { target: Some(target), prevented, touch_action, outcome: out }
    }

    fn touch_move(&self, page: &mut Page, mut seq: TouchSeq, x: f32, y: f32, m: Modifiers, cancelable: bool) -> TouchResult {
        let mut out = ScriptOutcome::default();
        seq.last = (x, y);
        if let Some(s) = page.pointer.touch.finger_mut(seq.pointer_id) {
            s.last = (x, y);
        }
        let document = seq.document.clone();
        let ptr = Ptr { pointer_id: seq.pointer_id, primary: seq.primary, x, y, m };
        if !seq.pointer_cancelled {
            self.touch_update_capture(page, &mut out, ptr);
            if !document.is_for(&page.doc) {
                return TouchResult { target: Some(seq.target), touch_action: seq.touch_action, outcome: out, ..TouchResult::default() };
            }
            let target = page.pointer.capture.filter(|&t| page.doc.is_connected(t)).or_else(|| pointer_target(page, x, y));
            self.touch_hover(page, &mut out, target, ptr);
            let hover = page.pointer.touch.finger(seq.pointer_id).and_then(|s| s.hover);
            if let Some(t) = hover.filter(|_| document.is_for(&page.doc)) {
                self.dispatch_into(page, &mut out, t, "pointermove", ptr.init("pointermove", true));
            }
            if !document.is_for(&page.doc) {
                return TouchResult { target: Some(seq.target), touch_action: seq.touch_action, outcome: out, ..TouchResult::default() };
            }
        }
        let prevented = self.dispatch_touch(page, &mut out, seq.target, "touchmove", cancelable && !seq.pointer_cancelled, &seq_point(seq.id, seq.target, x, y, true), m);
        if let Some(slide) = seq.slide.filter(|_| !prevented && !seq.pointer_cancelled && document.is_for(&page.doc)) {
            let left = self.slide(page, &mut out, slide, x, y);
            if left.is_none() {
                if let Some(s) = page.pointer.touch.finger_mut(seq.pointer_id) { s.slide = None; }
            }
        }
        TouchResult { target: Some(seq.target), prevented, touch_action: seq.touch_action, outcome: out }
    }

    fn touch_end(&self, page: &mut Page, seq: TouchSeq, x: f32, y: f32, m: Modifiers, nested: bool) -> TouchResult {
        let mut out = ScriptOutcome::default();
        let document = seq.document.clone();
        let ptr = Ptr { pointer_id: seq.pointer_id, primary: seq.primary, x, y, m };
        if !seq.pointer_cancelled {
            self.touch_update_capture(page, &mut out, ptr);
            if document.is_for(&page.doc) {
                let target = page.pointer.capture.filter(|&t| page.doc.is_connected(t)).or_else(|| pointer_target(page, x, y));
                if page.pointer.capture.is_none() {
                    self.touch_hover(page, &mut out, target, ptr);
                }
                let up = page.pointer.touch.finger(seq.pointer_id).and_then(|s| s.hover).or(target);
                let up = page.pointer.capture.filter(|&t| page.doc.is_connected(t)).or(up);
                if let Some(t) = up.filter(|&t| page.doc.is_connected(t)) {
                    self.dispatch_into(page, &mut out, t, "pointerup", ptr.init("pointerup", false));
                }
                if let Some(s) = page.pointer.touch.finger_mut(seq.pointer_id) {
                    s.released = true;
                }
            }
            if document.is_for(&page.doc) {
                self.release_touch_capture(page, &mut out, ptr);
                self.touch_hover(page, &mut out, None, ptr);
            }
        }
        if !document.is_for(&page.doc) {
            page.pointer.touch.fingers.retain(|s| s.id != seq.id);
            return TouchResult { target: Some(seq.target), touch_action: seq.touch_action, outcome: out, ..TouchResult::default() };
        }
        let cancelable = !seq.pointer_cancelled;
        let prevented = self.dispatch_touch(page, &mut out, seq.target, "touchend", cancelable, &seq_point(seq.id, seq.target, x, y, false), m);
        let prevented = prevented && cancelable;
        self.end_slide(page, &mut out, seq.pointer_id);
        if !nested && seq.primary {
            page.pointer.touch.swallow = u8::from(!seq.pointer_cancelled && (seq.start_prevented || prevented));
        }
        lift(page, seq.id);
        TouchResult { target: Some(seq.target), prevented, touch_action: seq.touch_action, outcome: out }
    }

    fn touch_cancel(&self, page: &mut Page, seq: TouchSeq, x: f32, y: f32, m: Modifiers, nested: bool) -> TouchResult {
        let mut out = ScriptOutcome::default();
        if !seq.pointer_cancelled {
            self.cancel_touch_pointer(page, &mut out, seq.pointer_id, m);
        }
        if seq.document.is_for(&page.doc) {
            self.end_slide(page, &mut out, seq.pointer_id);
            self.dispatch_touch(page, &mut out, seq.target, "touchcancel", false, &seq_point(seq.id, seq.target, x, y, false), m);
        }
        if !nested && seq.primary {
            page.pointer.touch.swallow = 0;
        }
        lift(page, seq.id);
        TouchResult { target: Some(seq.target), touch_action: seq.touch_action, outcome: out, ..TouchResult::default() }
    }

    /// The finger no longer holds the slider it moved, if any (`change`).
    fn end_slide(&self, page: &mut Page, out: &mut ScriptOutcome, pointer_id: i32) {
        let slid = page.pointer.touch.finger_mut(pointer_id).and_then(|s| s.slide.take());
        if slid.is_some_and(|s| s.holds(page)) {
            self.slider_end(page, out);
        }
    }

    /// `pointercancel`, `pointerout`, `pointerleave`, `lostpointercapture`.
    fn cancel_touch_pointer(&self, page: &mut Page, out: &mut ScriptOutcome, pointer_id: i32, m: Modifiers) {
        let Some(seq) = page.pointer.touch.finger(pointer_id).cloned() else { return };
        let document = seq.document.clone();
        let ptr = Ptr { pointer_id, primary: seq.primary, x: seq.last.0, y: seq.last.1, m };
        self.touch_update_capture(page, out, ptr);
        if !document.is_for(&page.doc) {
            return;
        }
        let at = page.pointer.capture.filter(|&t| page.doc.is_connected(t))
            .or_else(|| page.pointer.touch.finger(pointer_id).and_then(|s| s.hover).filter(|&t| page.doc.is_connected(t)))
            .or(Some(seq.target).filter(|&t| page.doc.is_connected(t)));
        if let Some(t) = at {
            self.dispatch_into(page, out, t, "pointercancel", ptr.init("pointercancel", false));
        }
        if !document.is_for(&page.doc) {
            return;
        }
        if let Some(s) = page.pointer.touch.finger_mut(pointer_id) {
            s.pointer_cancelled = true;
        }
        self.end_slide(page, out, pointer_id);
        if !document.is_for(&page.doc) {
            return;
        }
        self.touch_hover(page, out, None, ptr);
        if document.is_for(&page.doc) {
            self.release_touch_capture(page, out, ptr);
        }
    }

    fn release_touch_capture(&self, page: &mut Page, out: &mut ScriptOutcome, ptr: Ptr) {
        page.doc.set_pending_pointer_capture(None);
        self.touch_update_capture(page, out, ptr);
    }

    /// Apply a capture change before the next pointer event of the finger
    /// (`lostpointercapture` for the old target, `gotpointercapture` for
    /// the requested one).
    fn touch_update_capture(&self, page: &mut Page, out: &mut ScriptOutcome, ptr: Ptr) {
        let previous = page.pointer.capture;
        let pending = page.doc.pending_pointer_capture();
        if previous == pending {
            return;
        }
        let document = page.doc.weak_identity();
        let down = page.pointer.touch.finger(ptr.pointer_id).is_some_and(|s| !s.pointer_cancelled && !s.released);
        if let Some(target) = previous {
            let target = if page.doc.is_connected(target) { target } else { Document::ROOT };
            self.dispatch_into(page, out, target, "lostpointercapture", ptr.init("lostpointercapture", down));
            if !document.is_for(&page.doc) {
                return;
            }
        }
        let pending = page.doc.pending_pointer_capture();
        page.pointer.capture = pending;
        if let Some(target) = pending {
            self.touch_hover(page, out, Some(target), ptr);
            if !document.is_for(&page.doc) {
                return;
            }
            if !page.doc.is_connected(target) {
                page.pointer.capture = None;
                return;
            }
            self.dispatch_into(page, out, target, "gotpointercapture", ptr.init("gotpointercapture", down));
            if document.is_for(&page.doc) && !page.doc.is_connected(target) {
                page.pointer.capture = None;
                self.dispatch_into(page, out, Document::ROOT, "lostpointercapture", ptr.init("lostpointercapture", down));
            }
        }
    }

    /// Boundary events of the touch pointer moving to `target`.
    fn touch_hover(&self, page: &mut Page, out: &mut ScriptOutcome, target: Option<NodeId>, ptr: Ptr) {
        let down = page.pointer.touch.finger(ptr.pointer_id).is_some_and(|s| !s.pointer_cancelled && !s.released);
        let old = page.pointer.touch.finger(ptr.pointer_id).and_then(|s| s.hover).filter(|&o| page.doc.is_connected(o));
        if old == target {
            return;
        }
        let old_chain = old.map(|o| chain(&page.doc, o)).unwrap_or_default();
        let new_chain = target.map(|t| chain(&page.doc, t)).unwrap_or_default();
        if let Some(o) = old {
            self.dispatch_into(page, out, o, "pointerout", ptr.init("pointerout", down));
            for &n in old_chain.iter().filter(|n| !new_chain.contains(n)) {
                self.dispatch_into(page, out, n, "pointerleave", ptr.init("pointerleave", down));
            }
        }
        if let Some(s) = page.pointer.touch.finger_mut(ptr.pointer_id) {
            s.hover = target;
        }
        if let Some(t) = target {
            self.dispatch_into(page, out, t, "pointerover", ptr.init("pointerover", down));
            for &n in new_chain.iter().rev().filter(|n| !old_chain.contains(n)) {
                self.dispatch_into(page, out, n, "pointerenter", ptr.init("pointerenter", down));
            }
        }
    }

    /// Dispatch a `TouchEvent` to the touchstart target (even when it has
    /// left the document). Returns whether a cancelable event was cancelled.
    #[allow(clippy::too_many_arguments)]
    fn dispatch_touch(&self, page: &mut Page, out: &mut ScriptOutcome, target: NodeId, ty: &str, cancelable: bool, point: &TouchPoint, m: Modifiers) -> bool {
        let lifted = matches!(ty, "touchend" | "touchcancel");
        // The fingers down in this document, in the order they went down;
        // those of its frames belong to the frames' documents.
        let touches: Vec<TouchPoint> = page.pointer.touch.fingers.iter()
            .filter(|f| f.frame.is_none() && f.document.is_for(&page.doc) && !(lifted && f.id == point.id))
            .map(|f| if f.id == point.id { point.clone() } else { seq_point(f.id, f.target, f.last.0, f.last.1, true) })
            .collect();
        let detail = TouchDetail {
            target_touches: touches.iter().filter(|t| t.target == target).cloned().collect(),
            touches,
            changed_touches: vec![point.clone()],
            ctrl: m.ctrl,
            shift: m.shift,
            alt: m.alt,
            meta: m.meta,
        };
        let init = EventInit { bubbles: true, cancelable, detail: Some(EventDetail::Touch(Box::new(detail))) };
        let o = self.dispatch_event(page, target, ty, init);
        let prevented = o.default_prevented && cancelable;
        out.merge(o);
        prevented
    }
}

fn seq_point(id: u32, target: NodeId, x: f32, y: f32, down: bool) -> TouchPoint {
    TouchPoint { id, target, x, y, radius_x: CONTACT_SIZE / 2.0, radius_y: CONTACT_SIZE / 2.0, force: if down { 0.5 } else { 0.0 } }
}

/// A compatibility `click`, `auxclick` or `contextmenu` after a tap is a
/// `PointerEvent` of the touch pointer.
pub(crate) fn touch_click_init(init: EventInit, pointer_id: i32) -> EventInit {
    let (x, y, button, mods, count) = match init.detail {
        Some(EventDetail::Mouse { x, y, button, ctrl, shift, alt, meta, .. }) => (x, y, button, (ctrl, shift, alt, meta), 1),
        Some(EventDetail::MouseClick { x, y, button, ctrl, shift, alt, meta, count, .. }) => (x, y, button, (ctrl, shift, alt, meta), count),
        _ => return init,
    };
    EventInit {
        detail: Some(EventDetail::Pointer(Box::new(PointerDetail {
            x, y, button: button as i8, buttons: 0, ctrl: mods.0, shift: mods.1, alt: mods.2, meta: mods.3,
            pointer_id, pointer_type: "touch", primary: true, pressure: 0.0, width: CONTACT_SIZE, height: CONTACT_SIZE, count,
        }))),
        ..init
    }
}
