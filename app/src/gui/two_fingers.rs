//! The second finger on an Android screen: pinch zoom, and what becomes of
//! the first finger's gesture. The geometry of the pinch is in `pinch.rs`,
//! the zoom itself in `visual.rs`.
//!
//! Both fingers are told to the page (to the document the first one touched).
//! Once they moved enough, the page's answers decide as for one finger: a
//! listener that cancels keeps them, `touch-action` and the page's
//! `<meta name="viewport">` can rule zooming out, and then the first finger
//! goes on alone.

use super::android::{Finger, TOUCH_SLOP};
use super::content::{ToContent, TouchPhase as Phase};
use super::pinch::Pinch;
use super::touch::{Gesture, Owner, PinchAnswer, TouchRoute};
use super::{crash, App};
use std::time::Instant;
use winit::dpi::PhysicalPosition;
use winit::event::{Touch, TouchPhase};
use winit::event_loop::ActiveEventLoop;

#[derive(Debug)]
pub(super) struct Second {
    finger: Finger,
    gesture: Option<Gesture>,
    pinch: Pinch,
}

fn at(p: PhysicalPosition<f64>) -> (f32, f32) {
    (p.x as f32, p.y as f32)
}

impl App {
    /// Take a touch event that has to do with two fingers. False: it is one
    /// finger's business.
    pub(super) fn two_fingers(&mut self, touch: Touch, pos: PhysicalPosition<f64>, now: Instant, event_loop: &ActiveEventLoop) -> bool {
        let Some(first) = self.touch.finger else { return false };
        let Some(id) = self.touch.second.as_ref().map(|s| s.finger.id) else {
            if touch.phase != TouchPhase::Started || first.id == touch.id {
                return false;
            }
            self.second_down(first, touch.id, pos, now);
            return true;
        };
        if touch.id != id && touch.id != first.id {
            return true; // A third finger.
        }
        match touch.phase {
            TouchPhase::Started => true,
            TouchPhase::Moved => self.pair_moved(touch.id == id, pos, now),
            TouchPhase::Ended | TouchPhase::Cancelled => {
                self.pair_lifted(touch, pos, now, event_loop);
                true
            }
        }
    }

    fn second_down(&mut self, first: Finger, id: u64, pos: PhysicalPosition<f64>, now: Instant) {
        let on_page = self.to_css(pos).is_some() && !self.over_page_bar(pos.x as f32, pos.y as f32);
        if !first.on_page || first.popup || first.consumed || !on_page {
            return;
        }
        crash::event(format_args!("second touch down {:.0},{:.0}", pos.x, pos.y));
        self.clear_touch_hover();
        self.cancel_pull();
        if let Some(f) = self.touch.finger.as_mut() {
            f.paired = true;
        }
        let gesture = first.touching.then(|| {
            if let Some(tab) = self.tab() {
                tab.embeds.second_finger();
            }
            self.start_touch(id, pos)
        });
        let slop = TOUCH_SLOP * self.ui_scale();
        let mut pinch = Pinch::new([at(first.pos), at(pos)], slop);
        // (On a page that may not be zoomed they move it, as in Chrome.)
        if first.page_owned {
            pinch.refuse();
        }
        let finger = Finger { id, start: pos, last: pos, pos, down_at: now, dragging: false, crossed: false, paired: true, ..first };
        self.touch.second = Some(Second { finger, gesture, pinch });
    }

    /// One of the two moved. False: the first finger, in a gesture of its own.
    fn pair_moved(&mut self, second: bool, pos: PhysicalPosition<f64>, now: Instant) -> bool {
        let Some(mut s) = self.touch.second.take() else { return false };
        s.pinch.moved(second as usize, at(pos));
        let own = !second && !s.pinch.active() && !(s.pinch.waiting() && self.touch.finger.is_some_and(|f| !f.dragging));
        if second {
            s.finger.pos = pos;
            if let Some(g) = s.gesture.as_mut() {
                self.report_move(g, s.finger.id, pos);
            }
        } else if !own {
            if let Some(mut f) = self.touch.finger {
                f.pos = pos;
                self.touch.finger = Some(f);
                if let Some(mut g) = self.touch.gesture.take() {
                    self.report_move(&mut g, f.id, pos);
                    self.touch.gesture = Some(g);
                }
            }
        }
        self.touch.second = Some(s);
        self.settle_pinch(now, false);
        // (The first finger's drag ends where the pinch begins.)
        if own && !self.touch.second.as_ref().is_some_and(|s| s.pinch.active()) {
            return false;
        }
        self.apply_pinch();
        true
    }

    /// Are two fingers still deciding whether they zoom?
    pub(super) fn pinch_pending(&self) -> bool {
        self.touch.second.as_ref().is_some_and(|s| s.pinch.waiting())
    }

    /// Two fingers that moved enough: ask, and start or give up the pinch.
    pub(super) fn settle_pinch(&mut self, now: Instant, force: bool) {
        let down = |g: Option<&Gesture>| g.and_then(|g| g.down());
        let flags = [
            self.wait_flags(down(self.touch.gesture.as_ref())),
            self.wait_flags(down(self.touch.second.as_ref().and_then(|s| s.gesture.as_ref()))),
        ];
        let busy = self.touch_busy();
        let Some(s) = self.touch.second.as_mut().filter(|s| s.pinch.crossed()) else { return };
        let ask = |g: Option<&mut Gesture>, flags| g.map_or(PinchAnswer::Allowed, |g| g.pinch_answer(now, flags, force, busy));
        let answers = [ask(self.touch.gesture.as_mut(), flags[0]), ask(s.gesture.as_mut(), flags[1])];
        let scrolling = self.touch.finger.is_some_and(|f| f.dragging);
        if answers.contains(&PinchAnswer::Prevented) {
            s.pinch.refuse();
            if scrolling {
                return; // The page may keep the second finger, not the scroll.
            }
            crash::event(format_args!("two fingers owned by the page"));
            s.finger.page_owned = true;
            for g in [s.gesture.as_mut(), self.touch.gesture.as_mut()].into_iter().flatten() {
                g.give_to(Owner::Page);
            }
            if let Some(f) = self.touch.finger.as_mut() {
                f.page_owned = true;
            }
            self.touch.samples.clear();
        } else if answers.contains(&PinchAnswer::Forbidden) {
            s.pinch.refuse();
            if !scrolling {
                self.touch.page_pos = self.tab().map(|t| t.scroll);
            }
        } else if answers.contains(&PinchAnswer::Wait) {
            // (`pinch_deadline` wakes the loop.)
        } else {
            crash::event(format_args!("pinch start"));
            s.pinch.start();
            for g in [s.gesture.as_mut(), self.touch.gesture.as_mut()].into_iter().flatten() {
                g.give_to(Owner::Browser);
            }
            if let Some(f) = self.touch.finger.as_mut() {
                (f.crossed, f.dragging) = (true, true);
            }
            if let (Some(mut g), Some(f)) = (self.touch.gesture.take(), self.touch.finger) {
                self.cancel_pointer(&mut g, f.id);
                self.touch.gesture = Some(g);
            }
            self.take_second();
            self.scroll_anim = None;
            self.touch.samples.clear();
            self.touch.route = TouchRoute::Page;
            if self.touch.page_pos.is_none() {
                self.touch.page_pos = self.tab().map(|t| t.scroll);
            }
        }
    }

    fn cancel_pointer(&mut self, g: &mut Gesture, id: u64) {
        if g.pointer_cancel_due() {
            let mods = self.pointer_modifiers();
            self.send_active(ToContent::TouchPointerCancel { id: id as u32, mods });
        }
    }

    /// The browser took the gesture: the second finger's events with it.
    pub(super) fn take_second(&mut self) {
        let Some(mut s) = self.touch.second.take() else { return };
        if let Some(g) = s.gesture.as_mut() {
            g.give_to(Owner::Browser);
            self.cancel_pointer(g, s.finger.id);
        }
        self.touch.second = Some(s);
    }

    fn apply_pinch(&mut self) {
        let Some(step) = self.touch.second.as_mut().and_then(|s| s.pinch.step()) else { return };
        let Some(scroll) = self.touch.page_pos else { return };
        self.touch.page_pos = Some(self.pinch_by(scroll, step.ratio, step.from, step.to));
    }

    /// One finger lifts; the other one goes on alone.
    fn pair_lifted(&mut self, touch: Touch, pos: PhysicalPosition<f64>, now: Instant, event_loop: &ActiveEventLoop) {
        let phase = if touch.phase == TouchPhase::Ended { Phase::End } else { Phase::Cancel };
        let Some(s) = self.touch.second.take() else { return };
        let (active, second) = (s.pinch.active(), s.finger.id == touch.id);
        let mut stays = None;
        if second {
            if let Some(g) = s.gesture {
                self.end_touch(g, phase, touch.id, pos);
            }
            if let Some(f) = self.touch.finger.as_mut().filter(|f| !f.crossed) {
                (f.start, f.last) = (f.pos, f.pos);
            }
        } else if active {
            self.finish_touch(phase, touch.id, pos);
            stays = Some((s.finger, s.gesture));
        } else {
            // Its own gesture ends as it would alone, but it does not coast
            // under the other finger.
            self.handle_touch(touch, event_loop);
            self.touch.fling = None;
            stays = Some((s.finger, s.gesture));
        }
        if let Some((f, g)) = stays {
            // (Where it is now, it starts as if it had just come down.)
            self.touch.finger = Some(Finger { start: f.pos, last: f.pos, ..f });
            self.touch.gesture = g;
            self.touch.press_target = None;
            if !active && self.touch.gesture.as_ref().is_some_and(|g| g.owner() == Owner::Browser) {
                // The page was told that the browser has this finger: it pans.
                self.touch.page_pos = self.tab().map(|t| t.scroll);
                self.touch.route = TouchRoute::Page;
                self.touch.finger = Some(Finger { start: f.pos, last: f.pos, crossed: true, dragging: true, ..f });
            }
        }
        if active {
            crash::event(format_args!("pinch end scale={:.2}", self.visual().scale));
            self.end_pinch();
            self.touch.samples.clear();
            self.touch.unpaired_at = Some(now);
            if let Some(f) = self.touch.finger.as_mut() {
                // It drags the page on from here.
                (f.last, f.start, f.crossed, f.dragging) = (f.pos, f.pos, true, true);
            }
        }
    }

    /// An answer of the page: true when it was about the second finger.
    pub(super) fn second_ack(&mut self, seq: u32, prevented: bool, touch_action: u8, listening: bool) -> bool {
        let Some(g) = self.touch.second.as_mut().and_then(|s| s.gesture.as_mut()).filter(|g| g.awaits(seq)) else { return false };
        g.ack(seq, prevented, touch_action, listening);
        self.settle_pinch(Instant::now(), false);
        true
    }

    /// The page lost the fingers (a menu opened, the tab changed).
    pub(super) fn cancel_second(&mut self) {
        let Some(s) = self.touch.second.take() else { return };
        if let Some(g) = s.gesture {
            self.end_touch(g, Phase::Cancel, s.finger.id, s.finger.pos);
        }
        self.end_pinch();
    }

    /// When the answers about a pinch are overdue.
    pub(super) fn pinch_deadline(&self) -> Option<Instant> {
        let s = self.touch.second.as_ref().filter(|s| s.pinch.crossed())?;
        // (Both answers are needed.)
        [self.touch.gesture.as_ref(), s.gesture.as_ref()].into_iter().flatten().filter_map(|g| g.deadline()).max()
    }
}
