//! Tells the UI that a page has not answered for [`HANG_AFTER`], so that it
//! draws the "not responding" bar on a screen nobody touches.
//!
//! A renderer process watches its own tabs (`ipc::renderer`). Tabs on a thread
//! of the browser share the watcher here. While pages run tasks it looks at
//! them twice per `HANG_AFTER` at most, and while they have nothing to do it
//! sleeps. Both watchers sleep on a [`Sleeper`].

use super::{now_ms, FromContent, Sink};
use crate::gui::HANG_AFTER;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, Once, OnceLock, Weak};
use std::thread::Thread;
use std::time::{Duration, Instant};

/// Does `since`, the start of a busy spell (0: idle), lie [`HANG_AFTER`] or
/// more back?
pub(in crate::gui) fn hangs(since: u64) -> bool {
    since != 0 && now_ms().saturating_sub(since) >= HANG_AFTER.as_millis() as u64
}

/// How a watching thread sleeps while there is nothing to watch. It says that
/// it may sleep, looks, and then sleeps; whoever has work for it makes that
/// work visible first and then calls [`Sleeper::wake`]. Both sides are
/// `SeqCst`, so either the look finds the work or the call finds the thread
/// asleep. While the thread is awake, or where there is none, the call is one
/// load.
pub(in crate::gui) struct Sleeper {
    /// The thread looks again without being woken.
    awake: AtomicBool,
    thread: OnceLock<Thread>,
}

impl Sleeper {
    pub(in crate::gui) const fn new() -> Sleeper {
        Sleeper { awake: AtomicBool::new(true), thread: OnceLock::new() }
    }

    /// The calling thread is the one that sleeps. Comes before its first look.
    pub(in crate::gui) fn register(&self) {
        let _ = self.thread.set(std::thread::current());
    }

    /// Comes before each look: work that shows up from here on is seen by the
    /// look, or ends the sleep after it.
    pub(in crate::gui) fn before_look(&self) {
        self.awake.store(false, Ordering::SeqCst);
    }

    /// Nothing to watch: sleep until woken, or for `limit` at most. (The
    /// thread's token may be of a wake that came before the last look, or
    /// during a pause: it ends no sleep.)
    pub(in crate::gui) fn sleep(&self, limit: Option<Duration>) {
        let start = Instant::now();
        while !self.awake.load(Ordering::SeqCst) {
            match limit.map(|limit| limit.saturating_sub(start.elapsed())) {
                Some(Duration::ZERO) => return,
                Some(left) => std::thread::park_timeout(left),
                None => std::thread::park(),
            }
        }
    }

    /// Look again after `time`, whatever happens.
    pub(in crate::gui) fn pause(&self, time: Duration) {
        self.awake.store(true, Ordering::SeqCst);
        std::thread::sleep(time);
    }

    pub(in crate::gui) fn wake(&self) {
        if !self.awake.load(Ordering::SeqCst) && !self.awake.swap(true, Ordering::SeqCst) {
            if let Some(thread) = self.thread.get() {
                thread.unpark();
            }
        }
    }
}

/// The sleep of a renderer process's own watcher (`ipc::renderer`).
pub(in crate::gui) static RENDERER: Sleeper = Sleeper::new();

struct Watched {
    tab: u64,
    epoch: u64,
    /// Gone with the tab's handle and thread.
    busy: Weak<AtomicU64>,
    sink: Sink,
    /// The busy spell the UI was last told about.
    told: u64,
}

struct Watcher {
    tabs: Mutex<Vec<Watched>>,
    started: Once,
    sleeper: Sleeper,
    #[cfg(test)]
    looks: AtomicU64,
}

static WATCHER: Watcher = Watcher::new();

/// Watch a tab whose thread runs in this process.
pub(super) fn watch(tab: u64, epoch: u64, busy: Weak<AtomicU64>, sink: Sink) {
    WATCHER.watch(tab, epoch, busy, sink);
}

/// A tab's thread began a task (its busy value is set).
pub(super) fn task_started() {
    // (A process has one of the two at most.)
    WATCHER.sleeper.wake();
    RENDERER.wake();
}

impl Watcher {
    const fn new() -> Watcher {
        Watcher {
            tabs: Mutex::new(Vec::new()),
            started: Once::new(),
            sleeper: Sleeper::new(),
            #[cfg(test)]
            looks: AtomicU64::new(0),
        }
    }

    fn watch(&'static self, tab: u64, epoch: u64, busy: Weak<AtomicU64>, sink: Sink) {
        self.tabs.lock().unwrap().push(Watched { tab, epoch, busy, sink, told: 0 });
        self.started.call_once(|| {
            // (Without a watcher the bar waits for the next input.)
            let _ = std::thread::Builder::new().name("hang-watch".into()).spawn(|| self.run());
        });
        // The tab may have begun its first task before it was on the list.
        self.sleeper.wake();
    }

    fn run(&self) {
        self.sleeper.register();
        loop {
            self.sleeper.before_look();
            match self.look() {
                Some(wait) => self.sleeper.pause(wait),
                None => {
                    self.sleeper.sleep(None);
                    // A task began just now and cannot hang before this is
                    // over. Looking at once would find most tasks finished
                    // and have each of the next ones wake the thread again.
                    self.sleeper.pause(HANG_AFTER);
                }
            }
        }
    }

    /// Reports the tabs that hang and returns the time until the next one
    /// may, `None` when no other tab is busy.
    fn look(&self) -> Option<Duration> {
        #[cfg(test)]
        self.looks.fetch_add(1, Ordering::SeqCst);
        let mut next: Option<u64> = None;
        let mut hanging = Vec::new();
        self.tabs.lock().unwrap().retain_mut(|t| {
            let Some(busy) = t.busy.upgrade() else { return false };
            let since = busy.load(Ordering::SeqCst);
            if since == 0 || since == t.told {
                return true;
            }
            if hangs(since) {
                t.told = since;
                hanging.push((t.sink.clone(), t.tab, t.epoch));
            } else {
                let left = (since + HANG_AFTER.as_millis() as u64).saturating_sub(now_ms()).max(1);
                next = Some(next.map_or(left, |n| n.min(left)));
            }
            true
        });
        for (sink, tab, epoch) in hanging {
            sink(tab, epoch, FromContent::Hanging);
        }
        next.map(Duration::from_millis)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;
    use std::sync::Arc;

    #[test]
    fn work_that_shows_up_while_the_watcher_goes_to_sleep_wakes_it() {
        const ROUNDS: u64 = 300_000;
        static SLEEPER: Sleeper = Sleeper::new();
        static WORK: AtomicU64 = AtomicU64::new(0);
        static SEEN: AtomicU64 = AtomicU64::new(0);
        std::thread::spawn(|| {
            SLEEPER.register();
            let mut seen = 0;
            while seen < ROUNDS {
                SLEEPER.before_look();
                let work = WORK.load(Ordering::SeqCst);
                if work == seen {
                    SLEEPER.sleep(None);
                } else {
                    seen = work;
                    SEEN.store(seen, Ordering::Release);
                    SLEEPER.pause(Duration::ZERO);
                    // (For the other side to be the faster one at times.)
                    for i in 0..seen * 7 % 512 { std::hint::black_box(i); }
                }
            }
        });
        // Both sides spin, so that they meet within nanoseconds: the next
        // work comes in just as the watcher looks for it.
        for round in 1..=ROUNDS {
            for i in 0..round % 128 { std::hint::black_box(i); }
            WORK.store(round, Ordering::SeqCst);
            SLEEPER.wake();
            let (mut turns, start) = (0u32, Instant::now());
            while SEEN.load(Ordering::Acquire) != round {
                turns += 1;
                if turns % 1024 == 0 {
                    std::thread::yield_now();
                    assert!(start.elapsed() < Duration::from_secs(30), "a lost wake-up in round {round}");
                }
                std::hint::spin_loop();
            }
        }
    }

    #[test]
    fn a_wake_that_the_last_look_saw_does_not_end_the_next_sleep() {
        static SLEEPER: Sleeper = Sleeper::new();
        SLEEPER.register();
        // Work that comes in during the look, which sees it and pauses.
        SLEEPER.before_look();
        SLEEPER.wake();
        SLEEPER.pause(Duration::ZERO);
        // Nothing more: the sleep lasts.
        SLEEPER.before_look();
        let (start, limit) = (Instant::now(), Duration::from_millis(50));
        SLEEPER.sleep(Some(limit));
        assert!(start.elapsed() >= limit, "woken without work after {:?}", start.elapsed());
        // Work that comes in after the look ends the sleep at once.
        SLEEPER.before_look();
        SLEEPER.wake();
        SLEEPER.sleep(None);
        SLEEPER.before_look();
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(20));
            SLEEPER.wake();
        });
        SLEEPER.sleep(None);
    }

    #[test]
    fn a_long_task_is_reported_once_and_an_idle_tab_wakes_nobody() {
        let watcher: &'static Watcher = Box::leak(Box::new(Watcher::new()));
        let (tx, rx) = channel();
        let tx = Mutex::new(tx);
        let sink: Sink = Arc::new(move |tab, epoch, msg| {
            assert!(matches!(msg, FromContent::Hanging));
            let _ = tx.lock().unwrap().send((tab, epoch));
        });
        let busy = Arc::new(AtomicU64::new(0));
        watcher.watch(7, 3, Arc::downgrade(&busy), sink);
        // (Being put on the list wakes the watcher once.)
        std::thread::sleep(HANG_AFTER + Duration::from_millis(500));
        // Idle: the watcher sleeps for good.
        let looks = watcher.looks.load(Ordering::SeqCst);
        std::thread::sleep(HANG_AFTER + Duration::from_millis(500));
        assert_eq!(watcher.looks.load(Ordering::SeqCst), looks, "woken without a task");
        // Short tasks: looked at now and then, never reported.
        let start = Instant::now();
        for i in 0..600 {
            busy.store(now_ms(), Ordering::SeqCst);
            watcher.sleeper.wake();
            // (Most are over before the watcher could look.)
            if i % 4 == 0 { std::thread::sleep(Duration::from_millis(10)); }
            busy.store(0, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(5));
        }
        let most = 2 * (start.elapsed().as_millis() / HANG_AFTER.as_millis()) as u64 + 4;
        assert!(watcher.looks.load(Ordering::SeqCst) - looks <= most, "looked at every task");
        assert!(rx.try_recv().is_err());
        for _ in 0..2 {
            let start = Instant::now();
            busy.store(now_ms(), Ordering::SeqCst);
            watcher.sleeper.wake();
            assert_eq!(rx.recv_timeout(Duration::from_secs(20)), Ok((7, 3)));
            assert!(start.elapsed() >= HANG_AFTER - Duration::from_millis(5), "too early: {:?}", start.elapsed());
            // Told once, and the watcher sleeps although the tab still hangs.
            std::thread::sleep(Duration::from_millis(300));
            let looks = watcher.looks.load(Ordering::SeqCst);
            assert!(rx.recv_timeout(HANG_AFTER + Duration::from_millis(500)).is_err());
            assert_eq!(watcher.looks.load(Ordering::SeqCst), looks);
            busy.store(0, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
