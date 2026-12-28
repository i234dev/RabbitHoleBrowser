//! Where a touch drag scrolls (platform-independent so it is unit-tested
//! on the desktop; the gesture handling itself is in `android.rs`).
//!
//! Touch scrolling never dispatches `wheel` events, as in other mobile
//! browsers: scripts that cancel `wheel` (sliders, scroll locks) must not
//! stop a finger from scrolling, and a busy content thread must not delay
//! every finger move.

/// The size a native window answered with. One that has gone answers with an
/// error, a negative number that arrives here as a huge one: there is no
/// window then, and its size is zero.
pub(super) fn native_size((width, height): (u32, u32)) -> (u32, u32) {
    let real = |n: u32| n != 0 && i32::try_from(n).is_ok();
    if real(width) && real(height) { (width, height) } else { (0, 0) }
}

/// Clip the Android content rectangle to the current native surface.
/// Insets can be empty or stale during a keyboard or orientation change.
#[cfg(any(test, target_os = "android"))]
pub(super) fn window_rect(width: u32, height: u32, bounds: Option<(i32, i32, i32, i32)>) -> (i32, i32, i32, i32) {
    let full = (0, 0, width as i32, height as i32);
    let Some((l, t, r, b)) = bounds else { return full };
    let rect = (l.max(0), t.max(0), r.min(full.2), b.min(full.3));
    if rect.2.saturating_sub(rect.0) < 64 || rect.3.saturating_sub(rect.1) < 64 { full } else { rect }
}

/// The path a touch drag or fling takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TouchRoute {
    /// The viewport scrolls on the UI side.
    #[default]
    Page,
    /// An inner scroll container scrolls on the content thread
    /// (`ToContent::TouchScroll`), chaining to the page at its end.
    Content,
    /// A popup owns this gesture. Its rows follow physical finger motion.
    Popup,
}

impl TouchRoute {
    pub fn name(self) -> &'static str {
        match self {
            TouchRoute::Page => "page",
            TouchRoute::Content => "content",
            TouchRoute::Popup => "popup",
        }
    }
}

/// Route of a drag that starts over the page. `over_container`: a scroll
/// container under the finger can scroll along the drag's dominant axis
/// (one that only overflows the other way does not count). A page-wide
/// `wheel` listener plays no part in it.
pub fn touch_route(over_popup: bool, over_container: bool) -> TouchRoute {
    if over_popup {
        TouchRoute::Popup
    } else if over_container {
        TouchRoute::Content
    } else {
        TouchRoute::Page
    }
}

/// `touch-action` as it travels in `FromContent::TouchAck`: the pans the
/// page allows at the touch point, and zooming.
pub const TOUCH_ACTION_PAN_X: u8 = 1;
pub const TOUCH_ACTION_PAN_Y: u8 = 2;
/// Two fingers may zoom.
pub const TOUCH_ACTION_PINCH: u8 = 4;
/// A double tap may zoom.
pub const TOUCH_ACTION_DOUBLE_TAP: u8 = 8;
/// `touch-action: auto`: any pan, and zoom.
pub const TOUCH_ACTION_AUTO: u8 = TOUCH_ACTION_PAN_X | TOUCH_ACTION_PAN_Y | TOUCH_ACTION_PINCH | TOUCH_ACTION_DOUBLE_TAP;

/// Not a `touch-action`: the answer to `Start` also says that a pull down
/// from there moves the page itself (`Engine::pull_reaches_page`).
pub const TOUCH_PULLS_PAGE: u8 = 16;

/// The wire bits of an engine `touch-action`.
pub fn action_bits(action: rabbithole_engine::TouchAction) -> u8 {
    (if action.allows_pan(false) { TOUCH_ACTION_PAN_X } else { 0 }) | (if action.allows_pan(true) { TOUCH_ACTION_PAN_Y } else { 0 }) | (if action.contains(rabbithole_engine::TouchAction::PINCH) { TOUCH_ACTION_PINCH } else { 0 })
        | (if action.contains(rabbithole_engine::TouchAction::DOUBLE_TAP) { TOUCH_ACTION_DOUBLE_TAP } else { 0 })
}

/// Does `touch-action` (wire bits) allow a pan along the vertical or
/// horizontal axis?
#[cfg(any(test, target_os = "android"))]
pub fn allows_pan(bits: u8, vertical: bool) -> bool {
    bits & if vertical { TOUCH_ACTION_PAN_Y } else { TOUCH_ACTION_PAN_X } != 0
}

/// How long the UI waits for the page to answer a cancelable touch event
/// before it treats the gesture as the browser's (a page that is busy must
/// not freeze scrolling).
#[cfg(any(test, target_os = "android"))]
pub const TOUCH_ACK_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(200);

/// The same where the answer is not likely to matter or to come: only a
/// listener the page may add as the finger goes down is waited for, or the
/// page is already known to be stuck (`TOUCH_BUSY`) and the frame could not
/// say all of `touch-action`.
#[cfg(any(test, target_os = "android"))]
pub const TOUCH_ACK_SHORT: std::time::Duration = std::time::Duration::from_millis(50);

/// A page that has been busy with one task, or has left a cancelable touch
/// message unanswered, for longer than this as the finger leaves the tap slop
/// is not going to answer in time: the browser pans at once.
#[cfg(any(test, target_os = "android"))]
pub const TOUCH_BUSY: std::time::Duration = std::time::Duration::from_millis(100);

/// Whether a finger that never left the tap slop while it was down lifted
/// outside it. On a fast swipe the system may deliver no move between the
/// press and the release, or only moves at the press position: the release
/// is then the only sign of the drag, and it must not click.
#[cfg(any(test, target_os = "android"))]
pub fn lifted_outside_slop(start: (f64, f64), end: (f64, f64), slop: f64) -> bool {
    (end.0 - start.0).hypot(end.1 - start.1) > slop
}

/// What the frame on screen says of the point where a finger went down.
#[cfg(any(test, target_os = "android"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TouchPoint {
    /// A listener or a `touch-action` there may keep the page's answer from
    /// being "pan".
    pub asks: bool,
    /// The pans its `touch-action` allows, as far as the frame could say.
    pub action: u8,
    /// The frame could not say all of it.
    pub unknown: bool,
    /// A listener there hears the finger go down and may add one that
    /// cancels.
    pub adds: bool,
}

/// Without a frame: ask.
#[cfg(any(test, target_os = "android"))]
impl Default for TouchPoint {
    fn default() -> TouchPoint {
        TouchPoint { asks: true, action: TOUCH_ACTION_AUTO, unknown: true, adds: true }
    }
}

/// Whether a tap may bring the keyboard up, looked at once it has acted: one
/// in the page or into a field of the browser's own (`ui_field`). A field of the
/// page keeps its focus while the browser's buttons are used, and the keyboard
/// would shrink the window under the list or menu they open.
#[cfg(any(test, target_os = "android"))]
pub fn tap_raises_keyboard(on_page: bool, ui_field: bool, popup_open: bool) -> bool {
    (on_page || ui_field) && !popup_open
}

/// Who a finger's gesture belongs to once it left the tap slop.
#[cfg(any(test, target_os = "android"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Owner {
    #[default]
    Undecided,
    /// The browser pans (scrolls, flings); the page only watches.
    Browser,
    /// The page keeps the gesture: no scrolling, flings or long press.
    Page,
}

/// The answer of `Gesture::verdict`.
#[cfg(any(test, target_os = "android"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Not yet: the page's answers are awaited until this instant at most.
    Wait(std::time::Instant),
    Decided(Owner),
}

/// What one finger's document says to a pinch.
#[cfg(any(test, target_os = "android"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinchAnswer {
    /// Its answers are awaited.
    Wait,
    /// The browser may zoom.
    Allowed,
    /// `touch-action` forbids it (the finger may still pan).
    Forbidden,
    /// A listener cancelled its events: the page keeps the finger.
    Prevented,
}

/// The touch events of one finger: which cancelable messages the page
/// answered, and who owns the gesture. No I/O: `android.rs` sends the
/// messages and feeds back the acks.
///
/// Before the owner is known every move is sent as cancelable and has to
/// be answered (when the page has blocking listeners or a `touch-action`).
/// At the moment the finger leaves the slop the answers of everything sent
/// so far decide (see `verdict`); later moves do not extend the wait, and a
/// page that cannot answer then (`TOUCH_BUSY`) is not waited for. That only
/// drops the wait for a `preventDefault`: `touch-action` also holds from the
/// frame on screen (`declare`). The
/// page owns the gesture when a listener cancelled `touchstart` or a
/// `touchmove`, or `touch-action` forbids the dominant axis.
#[cfg(any(test, target_os = "android"))]
#[derive(Debug, Clone, Default)]
pub struct Gesture {
    owner: Owner,
    next_seq: u32,
    /// Cancelable messages sent before the decision and not answered yet,
    /// with the time they were sent.
    unacked: Vec<(u32, std::time::Instant)>,
    /// When the decision started to wait, and for which messages.
    waiting: Option<(std::time::Instant, Vec<u32>)>,
    start_seq: Option<u32>,
    start_prevented: bool,
    prevented: bool,
    /// `touch-action` bits from the answer to `touchstart`.
    action: Option<u8>,
    pointer_cancelled: bool,
    /// Where the finger went down (CSS px).
    down: Option<(f32, f32)>,
    /// What is forbidden by what the frame on screen said at finger down
    /// (`declare`), as the allowed bits missing from `TOUCH_ACTION_AUTO`.
    forbidden: u8,
    /// The frame did not know all of `touch-action`: the page is waited for
    /// (`TOUCH_ACK_SHORT`) even when it is stuck.
    patient: bool,
    /// The page was stuck when the wait began.
    stuck: bool,
    /// Until when the last verdict waits.
    until: Option<std::time::Instant>,
    /// An answer said a listener hears this finger.
    listening: bool,
    /// The answer to `touchstart` on [`TOUCH_PULLS_PAGE`], also when it came
    /// after the decision.
    pulls_page: Option<bool>,
}

#[cfg(any(test, target_os = "android"))]
impl Gesture {
    /// A gesture whose first message is numbered `seq`.
    pub fn starting_at(seq: u32) -> Self {
        Gesture { next_seq: seq, ..Default::default() }
    }

    /// Two fingers take their numbers from one row.
    pub fn continue_at(&mut self, seq: u32) {
        self.next_seq = seq;
    }

    /// Is message `seq` one of this finger's that waits for an answer?
    pub fn awaits(&self, seq: u32) -> bool {
        self.unacked.iter().any(|&(s, _)| s == seq)
    }

    /// May two fingers, one of them this one, zoom? Asked once they moved
    /// enough, with what [`Gesture::verdict`] takes and as patient; it
    /// decides nothing.
    pub fn pinch_answer(&mut self, now: std::time::Instant, flags: (bool, bool), force: bool, busy: Option<std::time::Duration>) -> PinchAnswer {
        if self.owner == Owner::Page || (self.owner == Owner::Undecided && self.prevented) {
            return PinchAnswer::Prevented;
        }
        if self.action.is_some_and(|a| a & TOUCH_ACTION_PINCH == 0) {
            return PinchAnswer::Forbidden;
        }
        if self.owner == Owner::Undecided && self.wait(now, flags, force, busy).is_some() {
            return PinchAnswer::Wait;
        }
        if self.action.is_none() && self.forbidden & TOUCH_ACTION_PINCH != 0 {
            return PinchAnswer::Forbidden;
        }
        PinchAnswer::Allowed
    }

    /// May a double tap with this finger zoom, as far as the page has said?
    pub fn double_taps(&self) -> bool {
        !self.prevented && self.action.is_none_or(|a| a & TOUCH_ACTION_DOUBLE_TAP != 0)
    }

    /// Whether a pull down with this finger moves the page itself; `None`:
    /// the page has not said.
    pub fn pulls_page(&self) -> Option<bool> {
        self.pulls_page
    }

    /// Decided together with another finger.
    pub fn give_to(&mut self, owner: Owner) {
        self.owner = owner;
    }

    /// What the frame on screen says of `touch-action` where the finger
    /// went down (`down`, CSS px). It decides when the page's own answer
    /// is not in.
    pub fn declare(&mut self, down: (f32, f32), point: TouchPoint) {
        self.down = Some(down);
        self.forbidden = TOUCH_ACTION_AUTO & !point.action;
        self.patient = point.unknown;
    }

    /// Where the finger went down (CSS px).
    pub fn down(&self) -> Option<(f32, f32)> {
        self.down
    }

    /// The number the next message would get.
    pub fn next_seq(&self) -> u32 {
        self.next_seq
    }

    pub fn owner(&self) -> Owner {
        self.owner
    }

    /// A listener cancelled `touchstart` (the long press must not fire).
    pub fn start_prevented(&self) -> bool {
        self.start_prevented
    }

    fn take_seq(&mut self) -> u32 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        seq
    }

    /// The sequence number of the `Touch Start` (always cancelable).
    pub fn start(&mut self, now: std::time::Instant) -> u32 {
        let seq = self.take_seq();
        self.start_seq = Some(seq);
        self.unacked.push((seq, now));
        seq
    }

    /// Whether a move is sent and, if so, its sequence number and whether it
    /// is cancelable. `blocking` / `listeners`: the page's touch state.
    pub fn moved(&mut self, now: std::time::Instant, blocking: bool, listeners: bool) -> Option<(u32, bool)> {
        match self.owner {
            Owner::Undecided if blocking || listeners => {
                let seq = self.take_seq();
                self.unacked.push((seq, now));
                Some((seq, true))
            }
            Owner::Undecided => None,
            // Every move; the UI never waits for these answers.
            Owner::Page => Some((self.take_seq(), true)),
            Owner::Browser => listeners.then(|| (self.take_seq(), false)),
        }
    }

    /// The sequence number of a message without an answer (`End`, `Cancel`).
    pub fn plain(&mut self) -> u32 {
        self.take_seq()
    }

    /// A message that reached nobody (blocked target): nothing to wait for.
    pub fn dropped(&mut self, seq: u32) {
        self.unacked.retain(|&(s, _)| s != seq);
        if let Some((_, required)) = self.waiting.as_mut() {
            required.retain(|&s| s != seq);
        }
    }

    /// The page answered message `seq`. Answers after the decision change
    /// nothing but whether the long press is still wanted.
    pub fn ack(&mut self, seq: u32, prevented: bool, action: u8, listening: bool) {
        self.dropped(seq);
        self.listening |= listening;
        if self.start_seq == Some(seq) {
            self.start_prevented = prevented;
            self.pulls_page = Some(action & TOUCH_PULLS_PAGE != 0);
            if self.owner == Owner::Undecided {
                self.action = Some(action);
            }
        }
        if self.owner == Owner::Undecided {
            self.prevented |= prevented;
        }
    }

    /// Whether the gesture is decided, or until when it waits. Call it when
    /// the finger crosses the slop (`vertical`: the dominant axis of the
    /// movement so far), when an answer arrives and when the deadline
    /// passes. `blocking`: a listener or `touch-action` of the page covers
    /// the finger, by what is known now. `may_add`: listeners where the
    /// finger is may add a blocking one as they hear it go down. `force`:
    /// decide with what there is (the finger lifted). `busy`: how long the thread of the page that got the finger
    /// has been in its current task, if it is known to be in one.
    pub fn verdict(&mut self, now: std::time::Instant, (blocking, may_add): (bool, bool), vertical: bool, force: bool, busy: Option<std::time::Duration>) -> Verdict {
        if self.owner != Owner::Undecided {
            return Verdict::Decided(self.owner);
        }
        let denied = self.action.is_some_and(|a| !allows_pan(a, vertical));
        if self.prevented || denied {
            // Nothing a later answer says can give the pan back.
            self.owner = Owner::Page;
            return Verdict::Decided(Owner::Page);
        }
        match self.wait(now, (blocking, may_add), force, busy) {
            Some(until) => Verdict::Wait(until),
            None => self.pan(vertical),
        }
    }

    /// Until when the page's answers are waited for; `None`: no (longer).
    /// (Arguments: see `verdict`.)
    fn wait(&mut self, now: std::time::Instant, (blocking, may_add): (bool, bool), force: bool, busy: Option<std::time::Duration>) -> Option<std::time::Instant> {
        let since = match &self.waiting {
            Some((since, _)) => *since,
            None => {
                // The finger leaves the slop: is an answer to be expected?
                let stuck = busy.is_some_and(|b| b > TOUCH_BUSY)
                    || self.unacked.iter().any(|&(_, sent)| now.saturating_duration_since(sent) > TOUCH_BUSY);
                if stuck && !self.patient {
                    return None;
                }
                self.stuck = stuck;
                self.waiting = Some((now, self.unacked.iter().map(|&(s, _)| s).collect()));
                now
            }
        };
        let answered = self.waiting.as_ref().is_none_or(|(_, required)| {
            if blocking || self.listening {
                required.is_empty()
            } else {
                // Only what the page does when the finger goes down can
                // still matter.
                !may_add || self.start_seq.is_none_or(|s| !required.contains(&s))
            }
        });
        let limit = if self.stuck || !(blocking || self.listening) { TOUCH_ACK_SHORT } else { TOUCH_ACK_TIMEOUT };
        if answered || force || now.saturating_duration_since(since) >= limit {
            return None;
        }
        self.until = Some(since + limit);
        Some(since + limit)
    }

    /// The page is not waited for any longer: the browser pans, unless the
    /// frame on screen forbids it and the page has not said otherwise.
    fn pan(&mut self, vertical: bool) -> Verdict {
        let denied = self.action.is_none() && !allows_pan(TOUCH_ACTION_AUTO & !self.forbidden, vertical);
        self.owner = if denied { Owner::Page } else { Owner::Browser };
        Verdict::Decided(self.owner)
    }

    /// When the loop must wake up to apply the timeout.
    pub fn deadline(&self) -> Option<std::time::Instant> {
        if self.owner != Owner::Undecided {
            return None;
        }
        self.until
    }

    /// Browser took the gesture and the page has not been told yet.
    pub fn pointer_cancel_due(&mut self) -> bool {
        let due = self.owner == Owner::Browser && !self.pointer_cancelled;
        if due {
            self.pointer_cancelled = true;
        }
        due
    }
}

/// Fling velocity decay time constant (seconds). The glide distance after
/// the finger lifts is about `velocity * FLING_TAU`; this is the one knob
/// for how far a flick coasts.
#[cfg(any(test, target_os = "android"))]
pub(crate) const FLING_TAU: f32 = 0.58;
/// Flings slower than this (physical px/s) stop, so the tail never creeps.
#[cfg(any(test, target_os = "android"))]
pub(crate) const FLING_MIN: f32 = 40.0;
/// A release must be at least this fast (physical px/s) to start a fling.
#[cfg(any(test, target_os = "android"))]
pub(crate) const FLING_START: f32 = FLING_MIN * 4.0;
/// Velocity cap (physical px/s): a glitchy sample burst never launches the
/// page across the whole document.
#[cfg(any(test, target_os = "android"))]
pub(crate) const FLING_MAX: f32 = 8000.0;
/// Samples older than this before the release do not count (seconds).
#[cfg(any(test, target_os = "android"))]
pub(crate) const FLING_WINDOW: f32 = 0.1;
/// A finger that rested this long before lifting does not fling (seconds).
#[cfg(any(test, target_os = "android"))]
pub(crate) const FLING_REST: f32 = 0.05;

/// Release velocity (physical px/s) from drag samples `(age, dx, dy)`: `age`
/// is the time in seconds before the release, `dx`/`dy` the step the finger
/// made at that moment, oldest first. A least-squares slope over the last
/// `FLING_WINDOW` seconds, so one noisy pair does not decide it; none when
/// the finger rested before lifting or there is too little to go on.
#[cfg(any(test, target_os = "android"))]
pub(crate) fn fling_velocity(samples: &[(f32, f32, f32)]) -> Option<(f32, f32)> {
    let recent: Vec<_> = samples.iter().filter(|s| s.0 <= FLING_WINDOW).copied().collect();
    if recent.len() < 2 || recent.last().is_none_or(|s| s.0 > FLING_REST) {
        return None;
    }
    // Cumulative finger position at each sample time (t = -age).
    let (mut px, mut py) = (0.0f32, 0.0f32);
    let pts: Vec<(f32, f32, f32)> = recent.iter().map(|s| { px += s.1; py += s.2; (-s.0, px, py) }).collect();
    let n = pts.len() as f32;
    let mt = pts.iter().map(|p| p.0).sum::<f32>() / n;
    let var: f32 = pts.iter().map(|p| (p.0 - mt) * (p.0 - mt)).sum();
    if var < 1e-6 {
        return None;
    }
    let mx = pts.iter().map(|p| p.1).sum::<f32>() / n;
    let my = pts.iter().map(|p| p.2).sum::<f32>() / n;
    let vx = pts.iter().map(|p| (p.0 - mt) * (p.1 - mx)).sum::<f32>() / var;
    let vy = pts.iter().map(|p| (p.0 - mt) * (p.2 - my)).sum::<f32>() / var;
    let speed = vx.hypot(vy);
    if !speed.is_finite() || speed < FLING_START {
        return None;
    }
    let k = (FLING_MAX / speed).min(1.0);
    Some((vx * k, vy * k))
}

/// One fling tick of `dt` seconds: the distance to move this tick and the
/// velocity afterwards, or none once it has slowed below `FLING_MIN`.
#[cfg(any(test, target_os = "android"))]
pub(crate) fn fling_step(v: (f32, f32), dt: f32) -> ((f32, f32), Option<(f32, f32)>) {
    let decay = (-dt / FLING_TAU).exp();
    let next = (v.0 * decay, v.1 * decay);
    ((v.0 * dt, v.1 * dt), (next.0.hypot(next.1) >= FLING_MIN).then_some(next))
}

/// Latch the dominant axis for an embedded scroll. A small off-axis
/// remainder must not move the enclosing page during a vertical gesture.
#[cfg(any(test, target_os = "android"))]
pub(crate) fn frame_step(vertical: bool, dx: f32, dy: f32) -> (f32, f32) {
    if vertical { (0.0, dy) } else { (dx, 0.0) }
}

/// Does a step handed back by the content thread latch the rest of the
/// gesture to the page? Only while a drag or fling runs (on the page
/// route a step can only be one still in flight after the latch); a popup
/// never hands motion to the underlying page.
pub fn chains_to_page(route: TouchRoute, gesture_active: bool) -> bool {
    route != TouchRoute::Popup && gesture_active
}

/// A flattened Android frame stays at the position it was painted for.
/// When the two scroll offsets differ by a device pixel a page action
/// could land on a different link from the one visible on screen.
pub fn stale_scroll(held: bool, painted: (f32, f32), current: (f32, f32), scale: f32) -> bool {
    held && (((painted.0 - current.0) * scale).round() != 0.0 || ((painted.1 - current.1) * scale).round() != 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_bounds_follow_the_keyboard_and_clip_after_rotation() {
        let above_keyboard = (0, 72, 1080, 1220);
        assert_eq!(window_rect(1080, 2340, Some(above_keyboard)), above_keyboard);
        assert_eq!(window_rect(2340, 1080, Some((60, -8, 2260, 2300))), (60, 0, 2260, 1080));
        assert_eq!(window_rect(2340, 1080, Some((0, 1100, 1080, 1220))), (0, 0, 2340, 1080));
        assert_eq!(window_rect(1080, 2340, None), (0, 0, 1080, 2340));
        assert_eq!(window_rect(0, 0, Some(above_keyboard)), (0, 0, 0, 0));
    }

    #[test]
    fn embedded_drag_does_not_chain_due_to_finger_drift() {
        assert_eq!(frame_step(true, 3.0, -228.0), (0.0, -228.0));
        assert_eq!(frame_step(false, -80.0, 0.3), (-80.0, 0.0));
    }

    #[test]
    fn a_window_that_has_gone_has_no_size() {
        assert_eq!(native_size((1080, 2220)), (1080, 2220));
        // ENODEV and EINVAL, as ANativeWindow_getWidth and getHeight give them.
        for gone in [-19i32 as u32, -22i32 as u32, i32::MIN as u32, 0] {
            for size in [(gone, gone), (1080, gone), (gone, 2220)] {
                let (w, h) = native_size(size);
                assert_eq!(window_rect(w, h, Some((0, 72, 1080, 2076))), (0, 0, 0, 0), "{size:?}");
            }
        }
    }

    #[test]
    fn only_a_visibly_stale_flattened_frame_blocks_page_input() {
        let at = (1.0, 250.0);
        assert!(!stale_scroll(false, at, (1.0, 320.0), 2.0));
        assert!(!stale_scroll(true, at, at, 2.0));
        assert!(!stale_scroll(true, at, (1.1, 250.1), 2.0));
        assert!(stale_scroll(true, at, (1.0, 249.5), 2.0));
        assert!(stale_scroll(true, at, (1.5, 250.0), 2.0));
    }

    #[test]
    fn chaining_latches_active_gestures() {
        assert!(chains_to_page(TouchRoute::Content, true));
        assert!(!chains_to_page(TouchRoute::Content, false));
        assert!(chains_to_page(TouchRoute::Page, true));
        assert!(!chains_to_page(TouchRoute::Page, false));
        assert!(!chains_to_page(TouchRoute::Popup, true));
    }

    #[test]
    fn routes() {
        assert_eq!(touch_route(false, false), TouchRoute::Page);
        assert_eq!(touch_route(false, true), TouchRoute::Content);
        assert_eq!(touch_route(true, false), TouchRoute::Popup);
        assert_eq!(touch_route(true, true), TouchRoute::Popup);
        assert_eq!(TouchRoute::Content.name(), "content");
    }

    use std::time::{Duration, Instant};

    const AUTO: u8 = TOUCH_ACTION_AUTO;

    fn ms(t: Instant, n: u64) -> Instant {
        t + Duration::from_millis(n)
    }

    #[test]
    fn a_swipe_seen_only_at_its_release_is_not_a_tap() {
        // Taken from a phone: press, one move at the same place, release.
        assert!(lifted_outside_slop((540.0, 555.0), (540.0, 1887.0), 24.0));
        assert!(lifted_outside_slop((900.0, 555.0), (100.0, 555.0), 24.0));
        // A finger that rests or trembles still taps.
        assert!(!lifted_outside_slop((540.0, 555.0), (540.0, 555.0), 24.0));
        assert!(!lifted_outside_slop((540.0, 555.0), (550.0, 570.0), 24.0));
    }

    #[test]
    fn a_page_without_blocking_listeners_never_holds_the_scroll() {
        let t = Instant::now();
        let mut g = Gesture::default();
        g.start(t);
        assert_eq!(g.moved(t, false, false), None);
        assert_eq!(g.verdict(t, (false, false), true, false, None), Verdict::Decided(Owner::Browser));
        assert!(g.pointer_cancel_due());
        assert!(!g.pointer_cancel_due());
    }

    #[test]
    fn blocking_listeners_make_the_slop_crossing_wait_for_every_answer() {
        let t = Instant::now();
        let mut g = Gesture::default();
        let start = g.start(t);
        let (m1, c1) = g.moved(t, true, true).unwrap();
        assert!(c1);
        assert_eq!(g.verdict(t, (true, true), true, false, None), Verdict::Wait(ms(t, 200)));
        g.ack(start, false, AUTO, false);
        assert_eq!(g.verdict(ms(t, 10), (true, true), true, false, None), Verdict::Wait(ms(t, 200)));
        g.ack(m1, false, AUTO, false);
        assert_eq!(g.verdict(ms(t, 20), (true, true), true, false, None), Verdict::Decided(Owner::Browser));
    }

    #[test]
    fn moves_sent_while_holding_do_not_extend_the_wait() {
        let t = Instant::now();
        let mut g = Gesture::default();
        let start = g.start(t);
        assert_eq!(g.verdict(t, (true, true), true, false, None), Verdict::Wait(ms(t, 200)));
        let (late, _) = g.moved(t, true, true).unwrap();
        g.ack(start, false, AUTO, false);
        assert_eq!(g.verdict(ms(t, 5), (true, true), true, false, None), Verdict::Decided(Owner::Browser));
        g.ack(late, true, AUTO, false);
        assert_eq!(g.owner(), Owner::Browser, "a late answer cannot take the gesture back");
    }

    #[test]
    fn silence_for_the_timeout_hands_the_gesture_to_the_browser() {
        let t = Instant::now();
        let mut g = Gesture::default();
        g.start(t);
        assert_eq!(g.verdict(t, (true, true), false, false, None), Verdict::Wait(ms(t, 200)));
        assert_eq!(g.deadline(), Some(ms(t, 200)));
        assert_eq!(g.verdict(ms(t, 199), (true, true), false, false, None), Verdict::Wait(ms(t, 200)));
        assert_eq!(g.verdict(ms(t, 200), (true, true), false, false, None), Verdict::Decided(Owner::Browser));
        assert_eq!(g.deadline(), None);
    }

    #[test]
    fn the_word_on_a_pull_counts_also_after_the_decision_and_forbids_no_pan() {
        let t = Instant::now();
        let mut g = Gesture::default();
        let start = g.start(t);
        assert_eq!(g.pulls_page(), None);
        assert_eq!(g.verdict(t, (false, false), true, false, None), Verdict::Decided(Owner::Browser));
        g.ack(start, false, AUTO | TOUCH_PULLS_PAGE, false);
        assert_eq!(g.pulls_page(), Some(true));
        let mut g = Gesture::default();
        let start = g.start(t);
        g.ack(start, false, AUTO, false);
        assert_eq!(g.pulls_page(), Some(false));
        assert_eq!(g.verdict(t, (true, true), true, false, None), Verdict::Decided(Owner::Browser));
    }

    #[test]
    fn a_dropped_message_is_not_waited_for() {
        let t = Instant::now();
        let mut g = Gesture::default();
        let start = g.start(t);
        g.dropped(start);
        assert_eq!(g.verdict(t, (true, true), true, false, None), Verdict::Decided(Owner::Browser));
    }

    #[test]
    fn a_page_busy_for_long_is_not_waited_for() {
        let t = Instant::now();
        let decide = |busy: Option<u64>| {
            let mut g = Gesture::default();
            g.start(t);
            g.verdict(t, (true, true), true, false, busy.map(Duration::from_millis))
        };
        assert_eq!(decide(None), Verdict::Wait(ms(t, 200)));
        assert_eq!(decide(Some(100)), Verdict::Wait(ms(t, 200)), "not longer than the limit");
        assert_eq!(decide(Some(101)), Verdict::Decided(Owner::Browser));
    }

    #[test]
    fn a_message_left_unanswered_before_the_slop_is_not_waited_for() {
        let t = Instant::now();
        let mut g = Gesture::default();
        g.start(t);
        let _ = g.moved(ms(t, 120), true, true);
        assert_eq!(g.verdict(ms(t, 120), (true, true), true, false, None), Verdict::Decided(Owner::Browser));
        assert!(g.pointer_cancel_due());
        // Only a message that old counts.
        let mut g = Gesture::default();
        g.start(t);
        assert_eq!(g.verdict(ms(t, 100), (true, true), true, false, None), Verdict::Wait(ms(t, 300)));
        // An answered one does not, however long ago it was sent.
        let mut g = Gesture::default();
        let start = g.start(t);
        g.ack(start, false, AUTO, false);
        let _ = g.moved(ms(t, 500), true, true);
        assert_eq!(g.verdict(ms(t, 500), (true, true), true, false, None), Verdict::Wait(ms(t, 700)));
    }

    #[test]
    fn a_wait_that_has_begun_keeps_its_length() {
        let t = Instant::now();
        let mut g = Gesture::default();
        g.start(t);
        assert_eq!(g.verdict(t, (true, true), true, false, None), Verdict::Wait(ms(t, 200)));
        let busy = Some(Duration::from_millis(150));
        assert_eq!(g.verdict(ms(t, 150), (true, true), true, false, busy), Verdict::Wait(ms(t, 200)));
    }

    #[test]
    fn answers_that_arrived_count_even_on_a_busy_page() {
        let t = Instant::now();
        let busy = Some(Duration::from_secs(3));
        let mut g = Gesture::default();
        let start = g.start(t);
        g.ack(start, true, AUTO, false);
        assert_eq!(g.verdict(t, (true, true), true, false, busy), Verdict::Decided(Owner::Page));
        let mut g = Gesture::default();
        let start = g.start(t);
        g.ack(start, false, TOUCH_ACTION_PAN_Y, false);
        assert_eq!(g.verdict(t, (true, true), false, false, busy), Verdict::Decided(Owner::Page));
    }

    /// A point where the frame on screen allows `action`.
    fn point(action: u8, unknown: bool) -> TouchPoint {
        TouchPoint { asks: true, action, unknown, adds: false }
    }

    #[test]
    fn a_listener_added_as_the_finger_went_down_is_waited_for() {
        let t = Instant::now();
        // No blocking listener is known, but the page hears the finger.
        let mut g = Gesture::default();
        let start = g.start(t);
        let (m, _) = g.moved(t, false, true).unwrap();
        assert_eq!(g.verdict(t, (false, true), true, false, None), Verdict::Wait(ms(t, 50)));
        // The answer says it added one: its moves are awaited too, and for
        // as long as those of any listener.
        g.ack(start, false, AUTO, true);
        assert_eq!(g.verdict(ms(t, 2), (false, true), true, false, None), Verdict::Wait(ms(t, 200)));
        assert_eq!(g.deadline(), Some(ms(t, 200)));
        g.ack(m, true, AUTO, true);
        assert_eq!(g.verdict(ms(t, 4), (false, true), true, false, None), Verdict::Decided(Owner::Page));
    }

    #[test]
    fn a_listener_that_may_only_be_added_is_waited_for_shortly() {
        let t = Instant::now();
        let mut g = Gesture::default();
        g.start(t);
        assert!(matches!(g.verdict(t, (false, true), true, false, None), Verdict::Wait(_)));
        assert_eq!(g.deadline(), Some(ms(t, 50)));
        assert_eq!(g.verdict(ms(t, 50), (false, true), true, false, None), Verdict::Decided(Owner::Browser));
    }

    #[test]
    fn where_nothing_listens_only_the_start_is_waited_for() {
        let t = Instant::now();
        let mut g = Gesture::default();
        let start = g.start(t);
        assert!(g.moved(t, false, true).is_some());
        assert!(matches!(g.verdict(t, (false, true), true, false, None), Verdict::Wait(_)));
        g.ack(start, false, AUTO, false);
        assert_eq!(g.verdict(ms(t, 2), (false, true), true, false, None), Verdict::Decided(Owner::Browser));
        assert!(g.pointer_cancel_due());
    }

    #[test]
    fn a_finger_outside_every_area_waits_for_nothing_busy_or_not() {
        let t = Instant::now();
        for busy in [None, Some(Duration::from_millis(50)), Some(Duration::from_secs(3))] {
            // The page has listeners (a passive one on the document, others
            // that block elsewhere) and has not answered yet.
            let mut g = Gesture::default();
            g.start(t);
            assert!(g.moved(t, false, true).is_some());
            assert_eq!(g.verdict(t, (false, false), true, false, busy), Verdict::Decided(Owner::Browser));
        }
    }

    #[test]
    fn a_listener_the_page_shows_later_is_waited_for() {
        let t = Instant::now();
        let mut g = Gesture::default();
        let start = g.start(t);
        g.ack(start, false, AUTO, false);
        let _ = g.moved(t, false, true);
        // The finger was outside every area when it went down; a new frame
        // covers it before it leaves the slop.
        assert_eq!(g.verdict(t, (true, true), true, false, None), Verdict::Wait(ms(t, 200)));
    }

    #[test]
    fn touch_action_holds_while_the_page_is_busy() {
        let t = Instant::now();
        let busy = Some(Duration::from_secs(3));
        let decide = |action: u8, vertical: bool| {
            let mut g = Gesture::default();
            g.start(t);
            g.declare((0.0, 0.0), point(action, false));
            g.verdict(t, (true, true), vertical, false, busy)
        };
        assert_eq!(decide(0, true), Verdict::Decided(Owner::Page));
        assert_eq!(decide(TOUCH_ACTION_PAN_X, true), Verdict::Decided(Owner::Page));
        assert_eq!(decide(TOUCH_ACTION_PAN_X, false), Verdict::Decided(Owner::Browser));
        assert_eq!(decide(TOUCH_ACTION_PAN_Y, true), Verdict::Decided(Owner::Browser));
        // Nor does the timeout or a lifted finger drop it.
        let mut g = Gesture::default();
        g.start(t);
        g.declare((0.0, 0.0), point(0, false));
        assert!(matches!(g.verdict(t, (true, true), true, false, None), Verdict::Wait(_)));
        assert_eq!(g.verdict(ms(t, 200), (true, true), true, false, None), Verdict::Decided(Owner::Page));
        // The page's own answer is the exact one.
        let mut g = Gesture::default();
        let start = g.start(t);
        g.declare((0.0, 0.0), point(0, false));
        g.ack(start, false, AUTO, false);
        assert_eq!(g.verdict(t, (true, true), true, false, busy), Verdict::Decided(Owner::Browser));
    }

    #[test]
    fn a_stuck_page_is_waited_for_shortly_for_a_touch_action_the_frame_cannot_say() {
        let t = Instant::now();
        let mut g = Gesture::default();
        g.start(t);
        g.declare((0.0, 0.0), point(AUTO, true));
        assert_eq!(g.verdict(t, (true, true), true, false, Some(Duration::from_secs(3))), Verdict::Wait(ms(t, 50)));
        assert_eq!(g.verdict(ms(t, 50), (true, true), true, false, None), Verdict::Decided(Owner::Browser));
        // One that is not stuck has the whole time.
        let mut g = Gesture::default();
        g.start(t);
        g.declare((0.0, 0.0), point(AUTO, true));
        assert_eq!(g.verdict(t, (true, true), true, false, None), Verdict::Wait(ms(t, 200)));
    }

    #[test]
    fn two_fingers_wait_no_longer_than_one() {
        let t = Instant::now();
        let ask = |action: u8, unknown: bool, flags, busy| {
            let mut g = Gesture::default();
            g.start(t);
            g.declare((0.0, 0.0), point(action, unknown));
            g.pinch_answer(t, flags, false, busy)
        };
        let busy = Some(Duration::from_secs(3));
        // Nothing listens, or the page cannot answer: they zoom at once.
        assert_eq!(ask(AUTO, false, (false, false), None), PinchAnswer::Allowed);
        assert_eq!(ask(AUTO, false, (true, true), busy), PinchAnswer::Allowed);
        assert_eq!(ask(AUTO, false, (true, true), None), PinchAnswer::Wait);
        // What the frame says of `touch-action` holds without the page, unless it cannot say it all.
        assert_eq!(ask(TOUCH_ACTION_PAN_X | TOUCH_ACTION_PAN_Y, false, (false, false), None), PinchAnswer::Forbidden);
        assert_eq!(ask(0, false, (true, true), busy), PinchAnswer::Forbidden);
        assert_eq!(ask(TOUCH_ACTION_PINCH, false, (true, true), busy), PinchAnswer::Allowed);
        assert_eq!(ask(AUTO, true, (true, true), busy), PinchAnswer::Wait);
        // The page's own answers are the exact ones.
        let mut g = Gesture::default();
        let start = g.start(t);
        g.declare((0.0, 0.0), point(0, false));
        g.ack(start, false, AUTO, false);
        assert_eq!(g.pinch_answer(t, (true, true), false, None), PinchAnswer::Allowed);
        let (m, _) = g.moved(t, true, true).unwrap();
        assert!(g.awaits(m));
        g.ack(m, true, AUTO, false);
        assert_eq!(g.pinch_answer(t, (true, true), false, busy), PinchAnswer::Prevented);
        // A listener the page added when the finger went down counts too.
        let mut g = Gesture::default();
        let start = g.start(t);
        g.ack(start, false, AUTO, true);
        let _ = g.moved(t, false, true);
        assert_eq!(g.pinch_answer(t, (false, true), false, None), PinchAnswer::Wait);
        assert_eq!(g.pinch_answer(ms(t, 200), (false, true), false, None), PinchAnswer::Allowed);
    }

    #[test]
    fn a_cancelled_touchstart_gives_the_page_the_gesture_at_once() {
        let t = Instant::now();
        let mut g = Gesture::default();
        let start = g.start(t);
        let (m, _) = g.moved(t, true, true).unwrap();
        g.ack(start, true, AUTO, false);
        assert!(g.start_prevented());
        // The move is still unanswered: nothing it says matters.
        assert_eq!(g.verdict(t, (true, true), true, false, None), Verdict::Decided(Owner::Page));
        g.ack(m, false, AUTO, false);
        assert_eq!(g.owner(), Owner::Page);
        assert!(!g.pointer_cancel_due());
    }

    #[test]
    fn a_cancelled_touchmove_before_the_decision_gives_the_page_the_gesture() {
        let t = Instant::now();
        let mut g = Gesture::default();
        let start = g.start(t);
        let (m, _) = g.moved(t, true, true).unwrap();
        g.ack(start, false, AUTO, false);
        assert_eq!(g.verdict(t, (true, true), true, false, None), Verdict::Wait(ms(t, 200)));
        g.ack(m, true, AUTO, false);
        assert_eq!(g.verdict(ms(t, 3), (true, true), true, false, None), Verdict::Decided(Owner::Page));
        assert!(!g.start_prevented());
    }

    #[test]
    fn touch_action_decides_by_the_dominant_axis() {
        let t = Instant::now();
        let decide = |action: u8, vertical: bool| {
            let mut g = Gesture::default();
            let start = g.start(t);
            g.ack(start, false, action, false);
            match g.verdict(t, (true, true), vertical, false, None) {
                Verdict::Decided(o) => o,
                Verdict::Wait(_) => panic!("answered"),
            }
        };
        assert_eq!(decide(AUTO, true), Owner::Browser);
        assert_eq!(decide(AUTO, false), Owner::Browser);
        assert_eq!(decide(0, true), Owner::Page, "touch-action: none");
        assert_eq!(decide(0, false), Owner::Page);
        assert_eq!(decide(TOUCH_ACTION_PAN_Y, false), Owner::Page, "pan-y with a horizontal drag");
        assert_eq!(decide(TOUCH_ACTION_PAN_Y, true), Owner::Browser);
        assert_eq!(decide(TOUCH_ACTION_PAN_X, true), Owner::Page, "pan-x with a vertical drag");
        assert_eq!(decide(TOUCH_ACTION_PAN_X, false), Owner::Browser);
    }

    #[test]
    fn touch_action_without_an_answer_is_auto() {
        let t = Instant::now();
        let mut g = Gesture::default();
        g.start(t);
        assert_eq!(g.verdict(ms(t, 500), (true, true), true, true, None), Verdict::Decided(Owner::Browser));
    }

    #[test]
    fn a_lifted_finger_decides_with_what_there_is() {
        let t = Instant::now();
        let mut g = Gesture::default();
        g.start(t);
        assert!(matches!(g.verdict(t, (true, true), true, false, None), Verdict::Wait(_)));
        assert_eq!(g.verdict(ms(t, 1), (true, true), true, true, None), Verdict::Decided(Owner::Browser));
    }

    #[test]
    fn what_each_owner_sends_for_a_move() {
        let t = Instant::now();
        let mut g = Gesture::default();
        g.start(t);
        // Undecided: cancelable, tracked, only when the page can use it.
        assert_eq!(g.moved(t, false, false), None);
        let (a, ca) = g.moved(t, false, true).unwrap();
        let (b, cb) = g.moved(t, true, false).unwrap();
        assert!(ca && cb && a != b);
        let mut browser = Gesture::default();
        browser.start(Instant::now());
        let _ = browser.verdict(Instant::now(), (false, false), true, false, None);
        assert_eq!(browser.moved(t, true, false), None, "only listeners get a browser pan's moves");
        assert!(matches!(browser.moved(t, true, true), Some((_, false))));
        let mut page = Gesture::default();
        let s = page.start(Instant::now());
        page.ack(s, true, AUTO, false);
        let _ = page.verdict(Instant::now(), (true, true), true, false, None);
        assert!(matches!(page.moved(t, false, false), Some((_, true))), "the page gets every move, cancelable");
        assert!(page.unacked.is_empty(), "and the UI never waits for them");
    }

    #[test]
    fn sequence_numbers_are_unique_per_finger() {
        let t = Instant::now();
        let mut g = Gesture::default();
        let s = g.start(t);
        let m = g.moved(t, true, true).unwrap().0;
        let e = g.plain();
        assert!(s != m && m != e && s != e);
    }

    #[test]
    fn gestures_continue_the_numbering() {
        let t = Instant::now();
        let mut g = Gesture::starting_at(40);
        assert_eq!(g.start(t), 40);
        let next = g.next_seq();
        assert_eq!(Gesture::starting_at(next).start(t), 41);
    }

    #[test]
    fn the_wire_bits_of_touch_action() {
        assert!(allows_pan(AUTO, true) && allows_pan(AUTO, false));
        assert!(!allows_pan(0, true) && !allows_pan(0, false));
        assert!(allows_pan(TOUCH_ACTION_PAN_X, false) && !allows_pan(TOUCH_ACTION_PAN_X, true));
    }

    fn run_fling(mut v: (f32, f32), dt: f32) -> (f32, f32, f32) {
        let (mut dist, mut t) = (0.0, 0.0);
        loop {
            let (d, next) = fling_step(v, dt);
            dist += d.1;
            t += dt;
            match next {
                Some(n) if t < 30.0 => v = n,
                _ => return (dist, t, v.1),
            }
        }
    }

    #[test]
    fn fling_glides_about_velocity_times_tau_and_stops() {
        for v in [400.0f32, 1500.0, 4000.0] {
            let (dist, t, _) = run_fling((0.0, v), 0.008);
            let ideal = v * FLING_TAU;
            // Stopping at FLING_MIN drops only the tail: FLING_MIN * tau.
            assert!((dist - ideal).abs() <= FLING_MIN * FLING_TAU * 1.2 + ideal * 0.03, "v={v} dist={dist} ideal={ideal}");
            assert!(t < 6.0, "v={v} took {t}s");
        }
    }

    #[test]
    fn fling_distance_does_not_depend_on_the_frame_rate() {
        let a = run_fling((0.0, 2000.0), 0.008).0;
        let b = run_fling((0.0, 2000.0), 0.033).0;
        assert!((a - b).abs() < 2000.0 * FLING_TAU * 0.06, "{a} vs {b}");
    }

    #[test]
    fn fling_has_no_creeping_tail() {
        // The last tick before stopping moves under a pixel or so per frame.
        let (_, next) = fling_step((0.0, FLING_MIN * 1.01), 0.008);
        assert!(next.is_none() || next.unwrap().1 >= FLING_MIN);
        let (d, next) = fling_step((0.0, FLING_MIN * 0.99), 0.016);
        assert!(next.is_none() && d.1.abs() < 1.0);
        assert!(FLING_TAU >= 0.5);
    }

    /// Samples at a constant velocity `v` px/s every `every` ms for `span` ms.
    fn steady(v: f32, every: f32, span: f32, jitter: &[f32]) -> Vec<(f32, f32, f32)> {
        let n = (span / every) as usize;
        (0..=n).map(|i| (((n - i) as f32 * every) / 1000.0, 0.0, v * every / 1000.0 + jitter.get(i).copied().unwrap_or(0.0))).collect()
    }

    #[test]
    fn velocity_of_a_steady_swipe_is_recovered() {
        let (_, vy) = fling_velocity(&steady(-2000.0, 8.0, 90.0, &[])).unwrap();
        assert!((vy + 2000.0).abs() < 120.0, "{vy}");
    }

    #[test]
    fn velocity_survives_noisy_samples() {
        let jitter = [3.0, -4.0, 5.0, -3.0, 4.0, -5.0, 2.0, -2.0, 4.0, -4.0, 3.0, -1.0];
        let (_, vy) = fling_velocity(&steady(-2000.0, 8.0, 90.0, &jitter)).unwrap();
        assert!((vy + 2000.0).abs() < 400.0, "{vy}");
    }

    #[test]
    fn a_short_flick_still_flings() {
        // Three samples in 32 ms.
        let s = [(0.032, 0.0, -20.0), (0.016, 0.0, -24.0), (0.0, 0.0, -26.0)];
        let (_, vy) = fling_velocity(&s).unwrap();
        assert!(vy < -1000.0, "{vy}");
    }

    #[test]
    fn a_slow_drag_does_not_fling() {
        assert!(fling_velocity(&steady(80.0, 16.0, 100.0, &[])).is_none());
        assert!(fling_velocity(&[(0.0, 0.0, 1.0)]).is_none());
        assert!(fling_velocity(&[]).is_none());
    }

    #[test]
    fn a_finger_that_rested_before_lifting_does_not_fling() {
        let mut s = steady(-3000.0, 8.0, 40.0, &[]);
        for x in s.iter_mut() { x.0 += 0.07; }
        assert!(fling_velocity(&s).is_none());
    }

    #[test]
    fn absurd_velocities_are_capped() {
        let s = [(0.016, 0.0, -900.0), (0.0, 0.0, -900.0)];
        let (_, vy) = fling_velocity(&s).unwrap();
        assert!((vy.abs() - FLING_MAX).abs() < 1.0, "{vy}");
    }

    #[test]
    fn only_a_tap_in_the_page_or_a_field_brings_the_keyboard_up() {
        assert!(tap_raises_keyboard(true, false, false), "a field of the page");
        assert!(tap_raises_keyboard(false, true, false), "the address");
        assert!(!tap_raises_keyboard(false, false, false), "a button of the browser");
        assert!(!tap_raises_keyboard(false, false, true), "the button of the tab list");
        assert!(!tap_raises_keyboard(false, true, true), "the same while the address is edited");
    }
}
