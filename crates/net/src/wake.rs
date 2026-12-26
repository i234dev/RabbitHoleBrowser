//! Wakes an event loop when a result of the network is there for it.
//!
//! Results arrive on channels that the loop's thread reads without waiting.
//! A [`NetworkSignal`] in the [`Fetcher`](crate::Fetcher) counts them and
//! calls the embedder, so that the loop can sleep until one arrives. Whoever
//! waits for results keeps a [`Look`], which tells whether something may have
//! arrived since it last looked: the count moves after the result is in its
//! channel, and a look takes the count before it reads the channel, so a
//! result that arrives in between makes the look stale and is not missed.
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, SendError, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Counts the results that arrived for one event loop (shared by clones).
#[derive(Clone)]
pub struct NetworkSignal(Arc<Shared>);

struct Shared {
    arrivals: AtomicU64,
    /// The embedder was called and has not asked to be called again.
    told: AtomicBool,
    wake: Option<Box<dyn Fn() + Send + Sync>>,
    /// Threads in [`NetworkSignal::wait`].
    sleepers: AtomicUsize,
    lock: Mutex<()>,
    arrived: Condvar,
}

impl std::fmt::Debug for NetworkSignal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "NetworkSignal({})", self.arrivals())
    }
}

impl NetworkSignal {
    /// `wake` is called, on whichever thread has the result, for the first
    /// result after each [`NetworkSignal::listen`]. It must not block.
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> NetworkSignal {
        Self::with(Some(Box::new(wake)))
    }

    /// For a loop that sleeps in [`NetworkSignal::wait`].
    pub fn for_waiting() -> NetworkSignal {
        Self::with(None)
    }

    fn with(wake: Option<Box<dyn Fn() + Send + Sync>>) -> NetworkSignal {
        NetworkSignal(Arc::new(Shared {
            arrivals: AtomicU64::new(0),
            told: AtomicBool::new(false),
            wake,
            sleepers: AtomicUsize::new(0),
            lock: Mutex::new(()),
            arrived: Condvar::new(),
        }))
    }

    /// Something arrived (and can be read already).
    pub fn notify(&self) {
        let s = &*self.0;
        s.arrivals.fetch_add(1, Ordering::SeqCst);
        if s.sleepers.load(Ordering::SeqCst) != 0 {
            drop(s.lock.lock().unwrap_or_else(|e| e.into_inner()));
            s.arrived.notify_all();
        }
        if let Some(wake) = &s.wake {
            if !s.told.swap(true, Ordering::SeqCst) {
                wake();
            }
        }
    }

    /// How many results have arrived.
    pub fn arrivals(&self) -> u64 {
        self.0.arrivals.load(Ordering::SeqCst)
    }

    /// The loop is about to sleep: the next result calls the embedder. What
    /// the loop knows of the arrivals must be read after this.
    pub fn listen(&self) {
        self.0.told.store(false, Ordering::SeqCst);
    }

    /// Sleep until there are more than `seen` arrivals, or for `limit`.
    pub fn wait(&self, seen: u64, limit: Option<Duration>) {
        let s = &*self.0;
        let deadline = limit.and_then(|l| Instant::now().checked_add(l));
        let mut guard = s.lock.lock().unwrap_or_else(|e| e.into_inner());
        s.sleepers.fetch_add(1, Ordering::SeqCst);
        while self.arrivals() == seen {
            guard = match deadline {
                Some(deadline) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        break;
                    }
                    s.arrived.wait_timeout(guard, left).unwrap_or_else(|e| e.into_inner()).0
                }
                None => s.arrived.wait(guard).unwrap_or_else(|e| e.into_inner()),
            };
        }
        s.sleepers.fetch_sub(1, Ordering::SeqCst);
        drop(guard);
    }
}

/// What a consumer of results knows of the arrivals. Without a signal (the
/// embedder polls), and before the first look, there may always be something.
#[derive(Clone, Debug, Default)]
pub struct Look {
    signal: Option<NetworkSignal>,
    seen: u64,
}

impl Look {
    /// The consumer is about to read everything it waits for.
    pub fn take(&mut self, signal: Option<&NetworkSignal>) {
        self.seen = signal.map_or(0, NetworkSignal::arrivals);
        self.signal = signal.cloned();
    }

    /// The consumer left something unread, or waits for something new that
    /// may be there already.
    pub fn again(&mut self) {
        self.signal = None;
    }

    /// Whether something may have arrived since the last look.
    pub fn stale(&self) -> bool {
        self.signal.as_ref().is_none_or(|s| s.arrivals() != self.seen)
    }
}

/// The sending side of a channel whose receiver an event loop reads.
pub struct WakeSender<T> {
    tx: Option<Sender<T>>,
    signal: Option<NetworkSignal>,
    sent: Cell<bool>,
}

/// A channel for results, with `signal` told of each.
pub fn wake_channel<T>(signal: Option<&NetworkSignal>) -> (WakeSender<T>, Receiver<T>) {
    let (tx, rx) = channel();
    (WakeSender { tx: Some(tx), signal: signal.cloned(), sent: Cell::new(false) }, rx)
}

impl<T> WakeSender<T> {
    pub fn send(&self, value: T) -> Result<(), SendError<T>> {
        self.tx.as_ref().expect("the sender lives as long as this").send(value)?;
        self.sent.set(true);
        if let Some(signal) = &self.signal {
            signal.notify();
        }
        Ok(())
    }
}

impl<T> Drop for WakeSender<T> {
    fn drop(&mut self) {
        // Without an answer the receiver sees the channel close, which is a
        // result too.
        drop(self.tx.take());
        if let Some(signal) = self.signal.take().filter(|_| !self.sent.get()) {
            signal.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::TryRecvError;

    #[test]
    fn a_burst_calls_the_embedder_once_until_it_listens_again() {
        let calls = Arc::new(AtomicUsize::new(0));
        let signal = NetworkSignal::new({
            let calls = calls.clone();
            move || { calls.fetch_add(1, Ordering::SeqCst); }
        });
        let (tx, rx) = wake_channel(Some(&signal));
        for i in 0..1000 {
            tx.send(i).unwrap();
        }
        assert_eq!((calls.load(Ordering::SeqCst), signal.arrivals()), (1, 1000));
        signal.listen();
        tx.send(1000).unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(rx.try_iter().count(), 1001);
    }

    #[test]
    fn a_channel_closed_without_an_answer_is_an_arrival_and_one_after_it_is_not() {
        let signal = NetworkSignal::for_waiting();
        let (tx, rx) = wake_channel::<u8>(Some(&signal));
        drop(tx);
        assert_eq!((signal.arrivals(), rx.try_recv()), (1, Err(TryRecvError::Disconnected)));
        let (tx, rx) = wake_channel::<u8>(Some(&signal));
        tx.send(1).unwrap();
        drop(tx);
        assert_eq!((signal.arrivals(), rx.try_recv()), (2, Ok(1)));
    }

    #[test]
    fn a_look_is_stale_without_a_signal_before_the_first_and_after_an_arrival() {
        let signal = NetworkSignal::for_waiting();
        let mut look = Look::default();
        assert!(look.stale());
        look.take(None);
        assert!(look.stale(), "an embedder that polls always looks");
        look.take(Some(&signal));
        assert!(!look.stale());
        signal.notify();
        assert!(look.stale());
        look.take(Some(&signal));
        assert!(!look.stale());
        look.again();
        assert!(look.stale());
    }

    /// The loop of a page: look, compute how long to sleep, sleep. Results
    /// come at every possible moment of it, and none may be left lying.
    #[test]
    fn no_wakeup_is_lost_between_the_look_and_the_sleep() {
        const ROUNDS: u32 = 60_000;
        for waits in [false, true] {
            let (bell, rung) = channel::<()>();
            let bell = Mutex::new(bell);
            let signal = if waits { NetworkSignal::for_waiting() } else { NetworkSignal::new(move || { let _ = bell.lock().unwrap().send(()); }) };
            let (ask, asked) = channel::<WakeSender<u32>>();
            let server = std::thread::spawn(move || {
                let mut n = 0u32;
                while let Ok(reply) = asked.recv() {
                    for _ in 0..(n * 7) % 97 {
                        std::hint::spin_loop();
                    }
                    n += 1;
                    if n % 5 != 0 {
                        let _ = reply.send(n);
                    }
                }
            });
            let mut look = Look::default();
            let mut turns = 0u64;
            for round in 0..ROUNDS {
                let (tx, rx) = wake_channel(Some(&signal));
                ask.send(tx).unwrap();
                loop {
                    turns += 1;
                    look.take(Some(&signal));
                    if !matches!(rx.try_recv(), Err(TryRecvError::Empty)) {
                        break;
                    }
                    if waits {
                        let seen = look.seen;
                        let start = Instant::now();
                        signal.wait(seen, Some(Duration::from_secs(20)));
                        assert!(start.elapsed() < Duration::from_secs(20), "a lost wakeup in round {round}");
                    } else {
                        signal.listen();
                        if !look.stale() {
                            rung.recv_timeout(Duration::from_secs(20)).unwrap_or_else(|_| panic!("a lost wakeup in round {round}"));
                        }
                    }
                }
            }
            drop(ask);
            server.join().unwrap();
            assert!(turns <= u64::from(ROUNDS) * 4, "{turns} turns for {ROUNDS} results");
        }
    }
}
