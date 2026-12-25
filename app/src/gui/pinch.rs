//! Two fingers on the page: when they zoom it, and by how much each move
//! does. No I/O (`android.rs` feeds it and asks the page), so it is tested on
//! the desktop.

type Point = (f32, f32);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Two fingers down; they have not moved apart or along enough, or the
    /// page has not answered yet.
    Waiting,
    /// They zoom and move the page.
    Active,
    /// They do not: each finger is on its own.
    Off,
}

/// One step of a pinch: zoom by `ratio` about the point between the fingers,
/// which went from `from` to `to` (window px).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Step {
    pub ratio: f32,
    pub from: Point,
    pub to: Point,
}

#[derive(Debug, Clone, Copy)]
pub struct Pinch {
    state: State,
    /// Where the fingers are.
    at: [Point; 2],
    /// Distance and middle when both were down, then as of the last step.
    span: f32,
    middle: Point,
    /// The distance has changed by more than a hand's trembling: before that
    /// two fingers only move the page.
    scaling: bool,
    slop: f32,
}

/// The distance between the fingers has to change by this many slops, as in
/// Chrome.
const SPAN_SLOPS: f32 = 2.0;

fn distance(a: Point, b: Point) -> f32 {
    (a.0 - b.0).hypot(a.1 - b.1)
}

impl Pinch {
    /// Two fingers at `at`; `slop`: the distance (px) that makes a movement.
    pub fn new(at: [Point; 2], slop: f32) -> Pinch {
        let mut p = Pinch { state: State::Waiting, at, span: 0.0, middle: (0.0, 0.0), scaling: false, slop };
        p.span = p.span_now();
        p.middle = p.middle_now();
        p
    }

    /// Fingers almost on top of each other give no usable ratio.
    fn span_now(&self) -> f32 {
        distance(self.at[0], self.at[1]).max(2.0 * SPAN_SLOPS * self.slop)
    }

    fn middle_now(&self) -> Point {
        let [a, b] = self.at;
        ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0)
    }

    /// Finger `i` (0 or 1) is at `at` now.
    pub fn moved(&mut self, i: usize, at: Point) {
        self.at[i] = at;
    }

    pub fn active(&self) -> bool {
        self.state == State::Active
    }

    /// Still to be decided?
    pub fn waiting(&self) -> bool {
        self.state == State::Waiting
    }

    /// The fingers moved enough to ask who owns the gesture.
    pub fn crossed(&self) -> bool {
        self.waiting() && ((self.span_now() - self.span).abs() > SPAN_SLOPS * self.slop || distance(self.middle_now(), self.middle) > self.slop)
    }

    /// The gesture is the browser's. What the fingers did so far does not
    /// count: the page starts to move from where it is, without a jump.
    pub fn start(&mut self) {
        self.scaling = (self.span_now() - self.span).abs() > SPAN_SLOPS * self.slop;
        self.state = State::Active;
        self.span = self.span_now();
        self.middle = self.middle_now();
    }

    /// No pinch until both fingers lift.
    pub fn refuse(&mut self) {
        self.state = State::Off;
    }

    /// What the page has to do for the movement since the last step.
    pub fn step(&mut self) -> Option<Step> {
        if !self.active() {
            return None;
        }
        let (span, to) = (self.span_now(), self.middle_now());
        let mut ratio = 1.0;
        if self.scaling {
            ratio = span / self.span;
            self.span = span;
        } else if (span - self.span).abs() > SPAN_SLOPS * self.slop {
            self.scaling = true;
            self.span = span;
        }
        let from = std::mem::replace(&mut self.middle, to);
        (ratio != 1.0 || from != to).then_some(Step { ratio, from, to })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn two(a: Point, b: Point) -> Pinch {
        Pinch::new([a, b], 8.0)
    }

    #[test]
    fn a_pinch_starts_past_the_slop_without_a_jump() {
        let mut p = two((100.0, 100.0), (300.0, 100.0));
        p.moved(1, (310.0, 100.0));
        assert!(!p.crossed());
        p.moved(1, (320.0, 100.0));
        assert!(p.crossed() && p.step().is_none());
        p.start();
        assert_eq!(p.step(), None, "nothing since the start");
        p.moved(1, (540.0, 100.0));
        let s = p.step().unwrap();
        assert_eq!((s.ratio, s.from, s.to), (2.0, (210.0, 100.0), (320.0, 100.0)));
        assert_eq!(p.step(), None);
    }

    #[test]
    fn two_fingers_side_by_side_only_move_the_page() {
        let mut p = two((100.0, 100.0), (300.0, 100.0));
        for i in 0..2 {
            p.moved(i, (100.0 + 200.0 * i as f32, 130.0));
        }
        assert!(p.crossed());
        p.start();
        for y in [150.0, 190.0] {
            p.moved(0, (100.0, y));
            p.moved(1, (305.0, y));
            let s = p.step().unwrap();
            assert_eq!((s.ratio, s.to), (1.0, (202.5, y)));
        }
        // Then they do spread.
        p.moved(1, (330.0, 190.0));
        assert_eq!(p.step().unwrap().ratio, 1.0, "the slop is not zoom");
        p.moved(1, (560.0, 190.0));
        assert_eq!(p.step().unwrap().ratio, 2.0);
    }

    #[test]
    fn fingers_that_meet_give_a_finite_zoom_and_a_refused_pinch_stays_so() {
        let mut p = two((100.0, 100.0), (300.0, 100.0));
        p.moved(1, (100.0, 100.0));
        p.start();
        p.moved(1, (100.5, 100.0));
        assert!(p.step().unwrap().ratio == 1.0);
        let mut p = two((100.0, 100.0), (300.0, 100.0));
        p.refuse();
        p.moved(1, (900.0, 100.0));
        assert!(!p.crossed() && !p.waiting() && p.step().is_none());
    }
}
