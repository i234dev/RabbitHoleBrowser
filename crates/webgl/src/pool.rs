//! A persistent pool of worker threads for the parallel triangle pass.
//!
//! A draw used to spawn its helper threads with `std::thread::scope`, which
//! created and destroyed dozens of threads per second on a page that draws
//! every animation frame. The pool creates its workers once, on first use,
//! and keeps them parked between draws.
use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// One call of `run_parallel`: the closure every participant runs.
struct Scope {
    /// Erased reference to the caller's closure. It is dereferenced only while
    /// `state.closed` is false, and `run_parallel` does not return before every
    /// participant that started has finished.
    f: *const (dyn Fn() + Sync),
    state: Mutex<State>,
    idle: Condvar,
    /// CPU time of the participants so far (ns), if their work counts as the
    /// caller's (see [`vertex_time`]).
    spent: Option<AtomicU64>,
}
struct State {
    started: usize,
    finished: usize,
    closed: bool,
    panic: Option<Box<dyn std::any::Any + Send>>,
}
// SAFETY: `f` points to a `Sync` closure that outlives every dereference (see `Scope::f`).
unsafe impl Send for Scope {}
unsafe impl Sync for Scope {}

struct Pool {
    queue: Mutex<Queue>,
    wake: Condvar,
}
#[derive(Default)]
struct Queue {
    jobs: VecDeque<Arc<Scope>>,
    workers: usize,
    /// Workers not running a job.
    idle: usize,
}

/// Workers there may be. One draw asks for at most
/// [`MAX_THREADS`](super::raster::MAX_THREADS); more are started while others
/// are busy, so that draws of several contexts (tabs, web workers) do not wait
/// for each other.
const MAX_WORKERS: usize = 32;

rabbithole_tls::thread_local! {
    static WAITED: Cell<Duration> = const { Cell::new(Duration::ZERO) };
    static VERTEX_TIME: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

/// How long the calling thread has slept so far while workers did its draws.
pub fn waited() -> Duration {
    WAITED.with(Cell::get)
}

/// CPU time workers have spent so far on the vertices of the calling thread's
/// draws, as told by the clock of [`set_cpu_clock`]. Pixels are not in it.
pub fn vertex_time() -> Duration {
    VERTEX_TIME.with(Cell::get)
}

static CPU_CLOCK: OnceLock<fn() -> Option<Duration>> = OnceLock::new();

/// Set the clock of the CPU time of the thread that asks. The first one set
/// stays; without one [`vertex_time`] is zero.
pub fn set_cpu_clock(clock: fn() -> Option<Duration>) {
    let _ = CPU_CLOCK.set(clock);
}

static WORKER_START: OnceLock<fn()> = OnceLock::new();

/// Set what a worker does before its first job (its priority, which this crate
/// knows nothing of). The first one set stays.
pub fn set_worker_start(start: fn()) {
    let _ = WORKER_START.set(start);
}

fn cpu_time() -> Duration {
    CPU_CLOCK.get().and_then(|clock| clock()).unwrap_or_default()
}

static POOL: OnceLock<Pool> = OnceLock::new();

fn pool() -> &'static Pool {
    POOL.get_or_init(|| Pool { queue: Mutex::default(), wake: Condvar::new() })
}

/// Worker threads created so far (they are never destroyed).
#[cfg(test)]
pub(crate) fn worker_count() -> usize {
    pool().queue.lock().unwrap().workers
}

fn worker() {
    if let Some(start) = WORKER_START.get() { start(); }
    let pool = pool();
    loop {
        let scope = {
            let mut q = pool.queue.lock().unwrap();
            loop {
                let Some(s) = q.jobs.pop_front() else {
                    q = pool.wake.wait(q).unwrap();
                    continue;
                };
                // Joined while the queue is held, so that a worker is never
                // counted busy with a scope that was already over.
                let mut st = s.state.lock().unwrap();
                if st.closed {
                    continue;
                }
                st.started += 1;
                q.idle -= 1;
                drop(st);
                break s;
            }
        };
        participate(pool, &scope);
    }
}

/// Runs the closure of a scope this worker has joined.
fn participate(pool: &Pool, scope: &Scope) {
    // SAFETY: this participant is counted in `started`, so the caller is still
    // inside `run_parallel` and the closure is alive.
    let f = unsafe { &*scope.f };
    let start = scope.spent.as_ref().map(|_| cpu_time());
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    if let (Some(spent), Some(start)) = (&scope.spent, start) {
        spent.fetch_add(cpu_time().saturating_sub(start).as_nanos() as u64, Ordering::Relaxed);
    }
    // Free again before the caller can return and ask for the next draw.
    pool.queue.lock().unwrap().idle += 1;
    let mut st = scope.state.lock().unwrap();
    st.finished += 1;
    if let Err(p) = result {
        st.panic.get_or_insert(p);
    }
    scope.idle.notify_all();
}

/// Runs `f` on up to `threads` pool workers at the same time while the calling
/// thread sleeps, and returns when all of them are done. `f` is expected to pull
/// its work from a shared queue until that is empty, so the result does not depend
/// on how many threads took part. A panic in any participant is raised again here.
///
/// The caller does not help: it is a tab's thread, whose CPU time is what limits a
/// script, and a thread that never sleeps is not moved to a faster core on phones.
/// Its sleep is on record in [`waited`].
pub(crate) fn run_parallel(threads: usize, f: &(dyn Fn() + Sync)) {
    run(threads, false, f);
}

/// [`run_parallel`] for vertices: what the workers spend is added to the
/// caller's [`vertex_time`].
pub(crate) fn run_vertices(threads: usize, f: &(dyn Fn() + Sync)) {
    run(threads, true, f);
}

fn run(threads: usize, vertices: bool, f: &(dyn Fn() + Sync)) {
    if threads <= 1 {
        f();
        return;
    }
    let pool = pool();
    // SAFETY: only the lifetime is erased; see `Scope::f`.
    let erased: *const (dyn Fn() + Sync) = unsafe { std::mem::transmute::<&(dyn Fn() + Sync), &'static (dyn Fn() + Sync)>(f) };
    let scope = Arc::new(Scope { f: erased, state: Mutex::new(State { started: 0, finished: 0, closed: false, panic: None }), idle: Condvar::new(), spent: vertices.then(AtomicU64::default) });
    {
        let mut q = pool.queue.lock().unwrap();
        let wanted = threads.min(super::raster::MAX_THREADS);
        let mut free = q.idle.saturating_sub(q.jobs.len());
        while free < wanted && q.workers < MAX_WORKERS {
            if std::thread::Builder::new().name("webgl-raster".into()).spawn(worker).is_err() {
                break;
            }
            q.workers += 1;
            q.idle += 1;
            free += 1;
        }
        // With no worker to be had the caller does the work itself.
        if free == 0 {
            drop(q);
            f();
            return;
        }
        for _ in 0..free.min(wanted) {
            q.jobs.push_back(scope.clone());
        }
    }
    pool.wake.notify_all();
    let asleep = Instant::now();
    // A participant returns when the work is all taken: later ones find the scope
    // closed and do nothing.
    let mut st = scope.state.lock().unwrap();
    while st.finished == 0 {
        st = scope.idle.wait(st).unwrap();
    }
    st.closed = true;
    drop(st);
    // Entries nobody took up would count against the free workers.
    pool.queue.lock().unwrap().jobs.retain(|s| !Arc::ptr_eq(s, &scope));
    let mut st = scope.state.lock().unwrap();
    while st.finished < st.started {
        st = scope.idle.wait(st).unwrap();
    }
    let panic = st.panic.take();
    drop(st);
    WAITED.with(|w| w.set(w.get() + asleep.elapsed()));
    if let Some(spent) = &scope.spent {
        VERTEX_TIME.with(|t| t.set(t.get() + Duration::from_nanos(spent.load(Ordering::Relaxed))));
    }
    if let Some(p) = panic {
        std::panic::resume_unwind(p);
    }
}

#[cfg(test)]
mod shared_pool_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    /// Draws of other contexts hold every worker they asked for: a new draw
    /// still gets its own, and past the cap its caller does the work.
    #[test]
    fn a_blocked_draw_does_not_hold_up_another() {
        let _one = crate::raster::pool_test_lock();
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let (entered, has_entered) = mpsc::channel();
        let mut blocked = Vec::new();
        // Runs a draw on another thread and reports whether it got through
        // without that thread doing the work.
        let other = || {
            let (done, is_done) = mpsc::channel();
            std::thread::spawn(move || {
                let caller = std::thread::current().id();
                let on_caller = AtomicUsize::new(0);
                run_parallel(8, &|| {
                    if std::thread::current().id() == caller {
                        on_caller.fetch_add(1, Ordering::Relaxed);
                    }
                });
                done.send(on_caller.into_inner()).unwrap();
            });
            is_done.recv_timeout(Duration::from_secs(20)).expect("the draw waited for the blocked ones")
        };
        // Four draws of eight fill the pool.
        for holders in 1..=4 {
            let (release, entered) = (release.clone(), entered.clone());
            blocked.push(std::thread::spawn(move || {
                run_parallel(8, &|| {
                    entered.send(()).unwrap();
                    let mut free = release.0.lock().unwrap();
                    while !*free {
                        free = release.1.wait(free).unwrap();
                    }
                });
            }));
            for _ in 0..8 {
                has_entered.recv_timeout(Duration::from_secs(20)).expect("a draw did not get its workers");
            }
            if holders < 4 {
                assert_eq!(other(), 0, "with {holders} draws blocked");
            }
        }
        assert_eq!(other(), 1, "with every worker taken the caller shades");
        assert_eq!(worker_count(), 32);
        *release.0.lock().unwrap() = true;
        release.1.notify_all();
        blocked.into_iter().for_each(|t| t.join().unwrap());
    }
}
