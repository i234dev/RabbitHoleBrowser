//! Ownership and completion of an experimental inner touch scroll.

use std::time::Instant;

use super::TouchRoute;

/// Only a vertical drag already routed to an inner scroller uses the protocol.
pub(crate) fn experimental_route(enabled: bool, route: TouchRoute, on_page: bool, vertical: bool) -> bool {
    enabled && route == TouchRoute::Content && on_page && vertical
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct GestureOwner {
    pub tab: u64,
    pub epoch: u64,
}

#[derive(Debug, Clone, Copy)]
struct Gesture {
    id: u64,
    owner: GestureOwner,
    closing: bool,
}

#[derive(Debug, Default)]
pub(crate) struct ScrollGestures {
    next_id: u64,
    pending: Option<Gesture>,
}

impl ScrollGestures {
    pub fn begin(&mut self, owner: GestureOwner) -> u64 {
        debug_assert!(self.pending.is_none());
        self.next_id = self.next_id.checked_add(1).expect("scroll gesture ID");
        self.pending = Some(Gesture { id: self.next_id, owner, closing: false });
        self.next_id
    }

    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub fn delta_id(&self, active: Option<GestureOwner>) -> Option<u64> {
        self.pending.filter(|gesture| Some(gesture.owner) == active && !gesture.closing).map(|gesture| gesture.id)
    }

    /// Keep ownership after End until the worker has sent its last remainder.
    pub fn end_if_stopped(&mut self, flinging: bool) -> Option<(GestureOwner, u64)> {
        let gesture = self.pending.as_mut().filter(|gesture| !gesture.closing && !flinging)?;
        gesture.closing = true;
        Some((gesture.owner, gesture.id))
    }

    /// Immediately invalidate replies. Only an open gesture needs a terminal.
    pub fn cancel(&mut self) -> Option<(GestureOwner, u64)> {
        self.pending.take().filter(|gesture| !gesture.closing).map(|gesture| (gesture.owner, gesture.id))
    }

    pub fn accepts_remainder(&self, active: Option<GestureOwner>, owner: GestureOwner, id: u64) -> bool {
        Some(owner) == active && self.pending.is_some_and(|gesture| gesture.owner == owner && gesture.id == id)
    }

    /// The worker can also close an open gesture when its document changes.
    pub fn closed(&mut self, active: Option<GestureOwner>, owner: GestureOwner, id: u64) -> bool {
        if !self.accepts_remainder(active, owner, id) {
            return false;
        }
        self.pending = None;
        true
    }
}

/// Apply a returned step to the viewport in CSS pixels.
pub(crate) fn viewport_step(
    (x, y): (f32, f32),
    (dx, dy): (f32, f32),
    (max_x, max_y): (f32, f32),
    (lock_x, lock_y): (bool, bool),
) -> (f32, f32) {
    (
        if lock_x { x } else { (x + dx).clamp(0.0, max_x.max(0.0)) },
        if lock_y { y } else { (y + dy).clamp(0.0, max_y.max(0.0)) },
    )
}

/// A fling's velocity in physical pixels per second and its last UI tick.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Fling {
    velocity: (f32, f32),
    last: Instant,
}

impl Fling {
    const MIN_SPEED: f32 = 40.0;
    const DECAY_TIME: f32 = 0.33;

    pub fn start(velocity: (f32, f32), now: Instant) -> Option<Self> {
        (velocity.0.hypot(velocity.1) > Self::MIN_SPEED * 4.0).then_some(Self { velocity, last: now })
    }

    pub fn step(self, now: Instant) -> Option<((f32, f32), Option<Self>)> {
        let dt = now.duration_since(self.last).as_secs_f32().min(0.05);
        if dt == 0.0 {
            return None;
        }
        let (vx, vy) = self.velocity;
        let decay = (-dt / Self::DECAY_TIME).exp();
        let velocity = (vx * decay, vy * decay);
        let next = (velocity.0.hypot(velocity.1) >= Self::MIN_SPEED).then_some(Self { velocity, last: now });
        Some(((vx * dt, vy * dt), next))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const OWNER: GestureOwner = GestureOwner { tab: 1, epoch: 2 };

    #[test]
    fn only_enabled_vertical_content_drags_use_the_gesture_protocol() {
        assert!(experimental_route(true, TouchRoute::Content, true, true));
        assert!(!experimental_route(false, TouchRoute::Content, true, true));
        assert!(!experimental_route(true, TouchRoute::Content, true, false));
        assert!(!experimental_route(true, TouchRoute::Content, false, true));
        assert!(!experimental_route(true, TouchRoute::Page, true, true));
        assert!(!experimental_route(true, TouchRoute::Popup, true, true));
    }

    #[test]
    fn worker_can_close_a_gesture_before_the_finger_lifts() {
        let mut gestures = ScrollGestures::default();
        let id = gestures.begin(OWNER);
        assert!(gestures.closed(Some(OWNER), OWNER, id));
        assert_eq!(gestures.delta_id(Some(OWNER)), None);
        assert_eq!(gestures.end_if_stopped(false), None);
        assert!(!gestures.accepts_remainder(Some(OWNER), OWNER, id));
        let next = gestures.begin(OWNER);
        assert!(!gestures.closed(Some(OWNER), OWNER, id));
        assert_eq!(gestures.delta_id(Some(OWNER)), Some(next));
    }

    #[test]
    fn closing_accepts_only_its_remainders_until_closed() {
        let mut gestures = ScrollGestures::default();
        let id = gestures.begin(OWNER);
        let other_tab = GestureOwner { tab: 2, ..OWNER };
        let other_epoch = GestureOwner { epoch: 3, ..OWNER };
        assert_eq!(gestures.delta_id(Some(OWNER)), Some(id));
        assert_eq!(gestures.delta_id(Some(other_epoch)), None);
        assert_eq!(gestures.end_if_stopped(false), Some((OWNER, id)));
        assert_eq!(gestures.end_if_stopped(false), None);
        assert_eq!(gestures.delta_id(Some(OWNER)), None);
        assert!(gestures.accepts_remainder(Some(OWNER), OWNER, id));
        assert!(!gestures.accepts_remainder(Some(other_tab), OWNER, id));
        assert!(!gestures.accepts_remainder(Some(OWNER), other_epoch, id));
        assert!(!gestures.accepts_remainder(Some(OWNER), OWNER, id + 1));
        gestures.closed(Some(OWNER), OWNER, id + 1);
        assert!(gestures.accepts_remainder(Some(OWNER), OWNER, id));
        gestures.closed(Some(OWNER), OWNER, id);
        assert!(!gestures.is_pending());
        assert!(!gestures.accepts_remainder(Some(OWNER), OWNER, id));
    }

    #[test]
    fn fling_delivers_its_last_delta_before_the_terminal() {
        let mut gestures = ScrollGestures::default();
        let id = gestures.begin(OWNER);
        let now = Instant::now();
        assert!(Fling::start((0.0, 100.0), now).is_none());
        let mut fling = Fling::start((0.0, 200.0), now);
        assert_eq!(gestures.end_if_stopped(fling.is_some()), None);
        assert!(fling.unwrap().step(now).is_none());
        // A delayed UI tick advances a bounded step, not the whole pause.
        let resumed = now + Duration::from_secs(5);
        let (delta, next) = fling.unwrap().step(resumed).unwrap();
        assert_eq!(delta, (0.0, 10.0));
        fling = next;
        assert!(fling.is_some());
        assert_eq!(gestures.end_if_stopped(fling.is_some()), None);
        for tick in 1..=12 {
            let at = resumed + Duration::from_millis(50 * tick);
            let (delta, next) = fling.unwrap().step(at).unwrap();
            assert!(delta.1 > 0.0);
            assert_eq!(gestures.delta_id(Some(OWNER)), Some(id));
            fling = next;
            let terminal = gestures.end_if_stopped(fling.is_some());
            if fling.is_none() {
                assert_eq!(terminal, Some((OWNER, id)));
                return;
            }
            assert_eq!(terminal, None);
        }
        panic!("fling did not stop");
    }

    #[test]
    fn returned_steps_apply_in_order_at_the_viewport_edge() {
        let mut gestures = ScrollGestures::default();
        let id = gestures.begin(OWNER);
        let mut position = (10.0, 80.0);
        let maximum = (100.0, 100.0);
        let locked = (true, false);
        assert!(gestures.accepts_remainder(Some(OWNER), OWNER, id));
        position = viewport_step(position, (10.0, 40.0), maximum, locked);
        assert_eq!(position, (10.0, 100.0));
        assert_eq!(gestures.delta_id(Some(OWNER)), Some(id));
        assert_eq!(gestures.end_if_stopped(false), Some((OWNER, id)));
        // A pending reversal can arrive after End and before Closed.
        assert!(gestures.accepts_remainder(Some(OWNER), OWNER, id));
        position = viewport_step(position, (10.0, -25.0), maximum, locked);
        assert_eq!(position, (10.0, 75.0));
        gestures.closed(Some(OWNER), OWNER, id);
        assert!(!gestures.accepts_remainder(Some(OWNER), OWNER, id));
    }

    #[test]
    fn cancelled_fling_and_replaced_closing_gesture_discard_late_messages() {
        let mut gestures = ScrollGestures::default();
        let interrupted = gestures.begin(OWNER);
        assert_eq!(gestures.end_if_stopped(true), None);
        assert_eq!(gestures.cancel(), Some((OWNER, interrupted)));
        assert_eq!(gestures.cancel(), None);
        let closing = gestures.begin(OWNER);
        assert!(closing > interrupted);
        assert_eq!(gestures.end_if_stopped(false), Some((OWNER, closing)));
        assert_eq!(gestures.cancel(), None); // End was already sent.
        let current = gestures.begin(OWNER);
        assert!(current > closing);
        gestures.closed(Some(OWNER), OWNER, closing);
        assert!(!gestures.accepts_remainder(Some(OWNER), OWNER, closing));
        assert!(!gestures.accepts_remainder(Some(OWNER), OWNER, interrupted));
        assert_eq!(gestures.delta_id(Some(OWNER)), Some(current));
    }
}
