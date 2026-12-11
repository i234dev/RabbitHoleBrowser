//! Built-in sampling profiler for machines without `perf` (Linux x86-64).
//!
//! When `RH_PROF=<file>` is set, the first realm starts a SIGPROF interval
//! timer; each sample records the interrupted instruction pointer and (in
//! builds with `-Cforce-frame-pointers=yes`) the return addresses of the
//! frame-pointer chain. At process exit the samples are written to the file
//! (one line per sample), preceded by the runtime address of
//! `rh_sampler_marker` and followed by a copy of `/proc/self/maps`, so an
//! offline script can symbolize them against an unstripped binary.
//! `<file>.times` holds each sample's CLOCK_REALTIME in nanoseconds (to
//! match samples with page-side marks such as `Date.now()`).
//! `RH_PROF_US=<n>` sets the interval (default 500 µs; CPU-time timers are
//! limited to the kernel tick, e.g. 4 ms with HZ=250). `RH_PROF_WALL=1`
//! samples the thread that created the first realm on a high-resolution
//! wall-clock timer instead, so idle waits are sampled too.

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod imp {
    use std::sync::atomic::{AtomicUsize, Ordering};

    const DEPTH: usize = 48;
    const MAX: usize = 1 << 17;
    /// Sample stacks and their CLOCK_REALTIME in nanoseconds (written to
    /// `<file>.times`). Allocated only when profiling starts: static arrays
    /// would reserve ~50 MB of address space in every process.
    static SAMPLES: AtomicUsize = AtomicUsize::new(0);
    static TIMES: AtomicUsize = AtomicUsize::new(0);
    static COUNT: AtomicUsize = AtomicUsize::new(0);
    /// Set on every tick; the VM takes a JavaScript-level sample at its
    /// next safe point (`RH_JSPROF`).
    pub static JS_PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static STARTED: std::sync::Once = std::sync::Once::new();
    static WALL_TIMER: AtomicUsize = AtomicUsize::new(0);

    #[repr(C)]
    struct Timeval {
        sec: i64,
        usec: i64,
    }
    #[repr(C)]
    struct Itimerval {
        interval: Timeval,
        value: Timeval,
    }
    #[repr(C)]
    struct Timespec {
        sec: i64,
        nsec: i64,
    }
    #[repr(C)]
    struct Itimerspec {
        interval: Timespec,
        value: Timespec,
    }
    /// glibc `struct sigevent` (64 bytes) with the Linux `_tid` member.
    #[repr(C)]
    struct SigEvent {
        value: u64,
        signo: i32,
        notify: i32,
        tid: i32,
        pad: [i32; 11],
    }
    #[repr(C)]
    struct SigAction {
        handler: usize,
        mask: [u64; 16],
        flags: i32,
        restorer: usize,
    }
    extern "C" {
        fn sigaction(sig: i32, act: *const SigAction, old: *mut SigAction) -> i32;
        fn setitimer(which: i32, new: *const Itimerval, old: *mut Itimerval) -> i32;
        fn atexit(cb: extern "C" fn()) -> i32;
        fn clock_gettime(clock: i32, ts: *mut Timespec) -> i32;
        fn timer_create(clock: i32, sev: *mut SigEvent, timer: *mut usize) -> i32;
        fn timer_settime(timer: usize, flags: i32, new: *const Itimerspec, old: *mut Itimerspec) -> i32;
        fn gettid() -> i32;
    }

    #[inline(never)]
    #[no_mangle]
    pub extern "C" fn rh_sampler_marker() {}

    extern "C" fn on_prof(_sig: i32, _info: *mut u8, ctx: *mut u8) {
        // ucontext_t.uc_mcontext.gregs[REG_RIP / REG_RBP / REG_RSP]
        // SAFETY: the kernel passes a valid ucontext_t.
        let greg = |n: usize| unsafe { *(ctx.add(40 + n * 8) as *const u64) };
        JS_PENDING.store(true, Ordering::Relaxed);
        let (rip, mut rbp, rsp) = (greg(16), greg(10), greg(15));
        let (samples, times) = (SAMPLES.load(Ordering::Acquire) as *mut [u64; DEPTH], TIMES.load(Ordering::Acquire) as *mut u64);
        if samples.is_null() || times.is_null() {
            return;
        }
        let i = COUNT.fetch_add(1, Ordering::Relaxed);
        if i >= MAX {
            return;
        }
        let mut ts = Timespec { sec: 0, nsec: 0 };
        // SAFETY: async-signal-safe; each index is written once.
        unsafe {
            clock_gettime(0, &mut ts);
            *times.add(i) = ts.sec as u64 * 1_000_000_000 + ts.nsec as u64;
        }
        let mut chain = [0u64; DEPTH];
        chain[0] = rip;
        let mut n = 1;
        // Follow the frame-pointer chain while it stays on this stack.
        while n < DEPTH && rbp >= rsp && rbp < rsp + (8 << 20) && rbp % 8 == 0 {
            // SAFETY: bounded to the interrupted thread's stack.
            let ret = unsafe { *((rbp + 8) as *const u64) };
            let next = unsafe { *(rbp as *const u64) };
            if ret == 0 {
                break;
            }
            chain[n] = ret;
            n += 1;
            if next <= rbp {
                break;
            }
            rbp = next;
        }
        // SAFETY: each index is written once (atomic counter).
        unsafe { *samples.add(i) = chain };
    }

    extern "C" fn dump() {
        let Some(path) = std::env::var_os("RH_PROF") else { return };
        let t = Itimerval { interval: Timeval { sec: 0, usec: 0 }, value: Timeval { sec: 0, usec: 0 } };
        // SAFETY: plain libc calls.
        unsafe {
            setitimer(2, &t, std::ptr::null_mut());
            let wall = WALL_TIMER.load(Ordering::Relaxed);
            if wall != 0 {
                let zero = Itimerspec { interval: Timespec { sec: 0, nsec: 0 }, value: Timespec { sec: 0, nsec: 0 } };
                timer_settime(wall, 0, &zero, std::ptr::null_mut());
            }
        }
        let (samples, times) = (SAMPLES.load(Ordering::Acquire) as *const [u64; DEPTH], TIMES.load(Ordering::Acquire) as *const u64);
        if samples.is_null() || times.is_null() {
            return;
        }
        let n = COUNT.load(Ordering::Relaxed).min(MAX);
        let mut out = format!("marker {:x}\n", rh_sampler_marker as *const () as usize);
        for i in 0..n {
            // SAFETY: the timer is stopped.
            let s = unsafe { *samples.add(i) };
            let line: Vec<String> = s.iter().take_while(|a| **a != 0).map(|a| format!("{:x}", a)).collect();
            out.push_str(&line.join(" "));
            out.push('\n');
        }
        let _ = std::fs::write(&path, out);
        if let Ok(maps) = std::fs::read_to_string("/proc/self/maps") {
            let mut p = std::path::PathBuf::from(&path);
            p.set_extension("maps");
            let _ = std::fs::write(p, maps);
        }
        let mut times_text = String::new();
        for i in 0..n {
            // SAFETY: the timer is stopped.
            times_text.push_str(&format!("{}\n", unsafe { *times.add(i) }));
        }
        let mut p = std::path::PathBuf::from(&path);
        p.set_extension("times");
        let _ = std::fs::write(p, times_text);
    }

    pub fn start_from_env() {
        if std::env::var_os("RH_PROF").is_none() && std::env::var_os("RH_JSPROF").is_none() {
            return;
        }
        STARTED.call_once(|| {
            let samples = Box::leak(vec![[0u64; DEPTH]; MAX].into_boxed_slice());
            let times = Box::leak(vec![0u64; MAX].into_boxed_slice());
            SAMPLES.store(samples.as_mut_ptr() as usize, Ordering::Release);
            TIMES.store(times.as_mut_ptr() as usize, Ordering::Release);
            let act = SigAction { handler: on_prof as *const () as usize, mask: [0; 16], flags: 4 | 0x1000_0000, restorer: 0 };
            // SAFETY: installs a handler that only writes to static storage.
            unsafe {
                sigaction(27, &act, std::ptr::null_mut());
                // RH_PROF_US: sampling interval in microseconds of CPU time.
                let us = std::env::var("RH_PROF_US").ok().and_then(|v| v.parse().ok()).unwrap_or(500);
                if std::env::var_os("RH_PROF_WALL").is_some() {
                    // Wall-clock sampling of this thread with a high-resolution
                    // timer (CPU-time interval timers tick at the kernel's HZ):
                    // idle waits show up too.
                    let mut sev = SigEvent { value: 0, signo: 27, notify: 4, tid: gettid(), pad: [0; 11] };
                    let mut timer = 0usize;
                    if timer_create(1, &mut sev, &mut timer) == 0 {
                        let ns = us * 1000;
                        let spec = Itimerspec { interval: Timespec { sec: 0, nsec: ns }, value: Timespec { sec: 0, nsec: ns } };
                        timer_settime(timer, 0, &spec, std::ptr::null_mut());
                        WALL_TIMER.store(timer, Ordering::Relaxed);
                    }
                } else {
                    let t = Itimerval { interval: Timeval { sec: 0, usec: us }, value: Timeval { sec: 0, usec: us } };
                    setitimer(2, &t, std::ptr::null_mut());
                }
                atexit(dump);
            }
        });
    }
}

/// Start sampling when `RH_PROF` is set (see the module docs).
pub fn start_from_env() {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    imp::start_from_env();
}

/// JavaScript-level profile: with `RH_JSPROF=<file>`, the first VM safe
/// point after each profiling-timer tick (every 0.5 ms of CPU time on
/// Linux x86-64; every safe point elsewhere) counts the running function
/// and its callers, so time spent in natives called from a function counts
/// as that function's; the table is rewritten to the file every few
/// thousand samples (`self  inclusive  function@file:line`).
pub(crate) mod js {
    use std::cell::RefCell;
    use std::collections::HashMap;

    rabbithole_tls::thread_local! {
        static PATH: Option<String> = std::env::var("RH_JSPROF").ok();
        static TABLE: RefCell<(u64, HashMap<String, (u64, u64)>)> = RefCell::new((0, HashMap::new()));
    }

    pub(crate) fn enabled() -> bool {
        PATH.with(|p| p.is_some())
    }

    /// A timer tick asked for a sample.
    pub(crate) fn take_pending() -> bool {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            super::imp::JS_PENDING.swap(false, std::sync::atomic::Ordering::Relaxed)
        }
        #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
        {
            true
        }
    }

    /// Record one sample: `frames` innermost first.
    pub(crate) fn sample(frames: &[String]) {
        TABLE.with(|t| {
            let mut t = t.borrow_mut();
            t.0 += 1;
            let mut seen = std::collections::HashSet::new();
            for (i, f) in frames.iter().enumerate() {
                if !seen.insert(f.as_str()) {
                    continue;
                }
                let e = t.1.entry(f.clone()).or_insert((0, 0));
                if i == 0 {
                    e.0 += 1;
                }
                e.1 += 1;
            }
            if t.0 % 256 == 0 {
                let mut rows: Vec<(&String, &(u64, u64))> = t.1.iter().collect();
                rows.sort_by(|a, b| b.1 .1.cmp(&a.1 .1));
                let mut out = format!("samples {}\n", t.0);
                for (k, (s, c)) in rows.iter().take(300) {
                    out.push_str(&format!("{s:8} {c:8}  {k}\n"));
                }
                PATH.with(|p| {
                    if let Some(p) = p {
                        let _ = std::fs::write(p, out);
                    }
                });
            }
        });
    }
}
