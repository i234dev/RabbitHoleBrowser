//! Tells the UI that a page has not answered for [`HANG_AFTER`], so that it
//! draws the "not responding" bar on a screen nobody touches.
//!
//! A renderer process watches its own tabs (`ipc::renderer`). Tabs on a thread
//! of the browser share the watcher here. While pages run tasks it looks at
//! them twice per `HANG_AFTER` at most, and while they have nothing to do it
//! sleeps.

use super::{now_ms, FromContent, Sink};
use crate::gui::HANG_AFTER;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, Weak};
use std::thread::Thread;
use std::time::Duration;

/// Does `since`, the start of a busy spell (0: idle), lie [`HANG_AFTER`] or
/// more back?
pub(in crate::gui) fn hangs(since: u64) -> bool {
    since != 0 && now_ms().saturating_sub(since) >= HANG_AFTER.as_millis() as u64
}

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
    /// The watcher looks again without being woken, within `HANG_AFTER`.
    awake: AtomicBool,
    thread: OnceLock<Thread>,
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
    WATCHER.task_started();
}

impl Watcher {
    const fn new() -> Watcher {
        Watcher {
            tabs: Mutex::new(Vec::new()),
            awake: AtomicBool::new(false),
            thread: OnceLock::new(),
            #[cfg(test)]
            looks: AtomicU64::new(0),
        }
    }

    fn watch(&'static self, tab: u64, epoch: u64, busy: Weak<AtomicU64>, sink: Sink) {
        self.tabs.lock().unwrap().push(Watched { tab, epoch, busy, sink, told: 0 });
        self.thread.get_or_init(|| match std::thread::Builder::new().name("hang-watch".into()).spawn(|| self.run()) {
            Ok(watcher) => watcher.thread().clone(),
            // (Without a watcher the bar waits for the next input.)
            Err(_) => std::thread::current(),
        });
        // The tab may have begun its first task before it was on the list.
        self.task_started();
    }

    /// Wakes the watcher if it sleeps. (A renderer process has none.)
    fn task_started(&self) {
        if let Some(thread) = self.thread.get() {
            if !self.awake.swap(true, Ordering::SeqCst) {
                thread.unpark();
            }
        }
    }

    fn run(&self) {
        loop {
            // Cleared before looking: a task that starts from here on is
            // seen below, or wakes the thread.
            self.awake.store(false, Ordering::SeqCst);
            match self.look() {
                Some(wait) => {
                    self.awake.store(true, Ordering::SeqCst);
                    std::thread::sleep(wait);
                }
                None => {
                    std::thread::park();
                    // A task began just now and cannot hang before this is
                    // over. Looking at once would find most tasks finished
                    // and have each of the next ones wake the thread again.
                    self.awake.store(true, Ordering::SeqCst);
                    std::thread::sleep(HANG_AFTER);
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
        let start = std::time::Instant::now();
        for i in 0..600 {
            busy.store(now_ms(), Ordering::SeqCst);
            watcher.task_started();
            // (Most are over before the watcher could look.)
            if i % 4 == 0 { std::thread::sleep(Duration::from_millis(10)); }
            busy.store(0, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(5));
        }
        let most = 2 * (start.elapsed().as_millis() / HANG_AFTER.as_millis()) as u64 + 4;
        assert!(watcher.looks.load(Ordering::SeqCst) - looks <= most, "looked at every task");
        assert!(rx.try_recv().is_err());
        for _ in 0..2 {
            let start = std::time::Instant::now();
            busy.store(now_ms(), Ordering::SeqCst);
            watcher.task_started();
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
