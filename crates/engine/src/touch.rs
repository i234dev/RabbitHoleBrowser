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

use rabbithole_dom::{Document, DocumentWeak, NodeId};
use rabbithole_script::{EventDetail, EventInit, PointerDetail, TouchDetail, TouchPoint};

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
        if let Some(value) = page.styles.get(n).and_then(|s| rabbithole_style::props::keyword_props::declared(s, "touch-action")) {
            action = action & TouchAction::parse(value);
            if action == TouchAction::NONE {
                break;
            }
        }
        cur = page.doc.flat_parent(n);
    }
    action
}

fn uses_touch_action_in(page: &Page) -> bool {
    let generation = page.incr.generation();
    let own = match page.pointer.touch_action_cache.get() {
        Some((g, v)) if g == generation => v,
        _ => {
            let v = page.styles.styles.iter().flatten()
                .any(|s| rabbithole_style::props::keyword_props::declared(s, "touch-action").is_some());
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
        if let Some(seq) = page.pointer.touch.finger_mut(ptr.pointer_id) {
            seq.start_prevented = prevented;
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
            self.dispatch_touch(page, &mut out, seq.target, "touchcancel", false, &seq_point(seq.id, seq.target, x, y, false), m);
        }
        if !nested && seq.primary {
            page.pointer.touch.swallow = 0;
        }
        lift(page, seq.id);
        TouchResult { target: Some(seq.target), touch_action: seq.touch_action, outcome: out, ..TouchResult::default() }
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
