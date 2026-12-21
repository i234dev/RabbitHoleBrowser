//! A persistent pool of worker threads for the parallel triangle pass.
//!
//! A draw used to spawn its helper threads with `std::thread::scope`, which
//! created and destroyed dozens of threads per second on a page that draws
//! every animation frame. The pool creates its workers once, on first use,
//! and keeps them parked between draws.
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, OnceLock};

/// One call of `run_parallel`: the closure every participant runs.
struct Scope {
    /// Erased reference to the caller's closure. It is dereferenced only while
    /// `state.closed` is false, and `run_parallel` does not return before every
    /// participant that started has finished.
    f: *const (dyn Fn() + Sync),
    state: Mutex<State>,
    idle: Condvar,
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
    queue: Mutex<VecDeque<Arc<Scope>>>,
    wake: Condvar,
    workers: Mutex<usize>,
}

static POOL: OnceLock<Pool> = OnceLock::new();

fn pool() -> &'static Pool {
    POOL.get_or_init(|| Pool { queue: Mutex::new(VecDeque::new()), wake: Condvar::new(), workers: Mutex::new(0) })
}

/// Worker threads created so far (they are never destroyed).
#[cfg(test)]
pub(crate) fn worker_count() -> usize {
    *pool().workers.lock().unwrap()
}

fn worker() {
    let pool = pool();
    loop {
        let scope = {
            let mut q = pool.queue.lock().unwrap();
            loop {
                if let Some(s) = q.pop_front() {
                    break s;
                }
                q = pool.wake.wait(q).unwrap();
            }
        };
        participate(&scope);
    }
}

/// Runs the scope's closure on this thread unless its caller already closed it.
fn participate(scope: &Scope) {
    {
        let mut st = scope.state.lock().unwrap();
        if st.closed {
            return;
        }
        st.started += 1;
    }
    // SAFETY: the scope is open and this participant is counted in `started`, so the
    // caller is still inside `run_parallel` and the closure is alive.
    let f = unsafe { &*scope.f };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    let mut st = scope.state.lock().unwrap();
    st.finished += 1;
    if let Err(p) = result {
        st.panic.get_or_insert(p);
    }
    scope.idle.notify_all();
}

/// Runs `f` on the calling thread and on up to `threads - 1` pool workers at the
/// same time, and returns when all of them are done. `f` is expected to pull its
/// work from a shared queue, so the result does not depend on how many threads
/// took part. A panic in any participant is raised again here.
pub(crate) fn run_parallel(threads: usize, f: &(dyn Fn() + Sync)) {
    let helpers = threads.saturating_sub(1);
    if helpers == 0 {
        f();
        return;
    }
    let pool = pool();
    // SAFETY: only the lifetime is erased; see `Scope::f`.
    let erased: *const (dyn Fn() + Sync) = unsafe { std::mem::transmute::<&(dyn Fn() + Sync), &'static (dyn Fn() + Sync)>(f) };
    let scope = Arc::new(Scope { f: erased, state: Mutex::new(State { started: 0, finished: 0, closed: false, panic: None }), idle: Condvar::new() });
    {
        let mut workers = pool.workers.lock().unwrap();
        while *workers < helpers.min(super::raster::MAX_THREADS - 1) {
            if std::thread::Builder::new().name("webgl-raster".into()).spawn(worker).is_err() {
                break;
            }
            *workers += 1;
        }
    }
    {
        let mut q = pool.queue.lock().unwrap();
        for _ in 0..helpers {
            q.push_back(scope.clone());
        }
    }
    pool.wake.notify_all();
    let own = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    // Helpers that have not started yet find the scope closed and do nothing.
    let mut st = scope.state.lock().unwrap();
    st.closed = true;
    while st.finished < st.started {
        st = scope.idle.wait(st).unwrap();
    }
    let helper_panic = st.panic.take();
    drop(st);
    if let Err(p) = own {
        std::panic::resume_unwind(p);
    }
    if let Some(p) = helper_panic {
        std::panic::resume_unwind(p);
    }
}
