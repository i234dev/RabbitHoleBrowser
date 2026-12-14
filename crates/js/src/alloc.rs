//! A small-object memory allocator for the threads that run JavaScript.
//!
//! Script execution allocates and frees enormous numbers of small blocks
//! (strings, property vectors, frames, AST nodes); in the system allocator
//! that was a fifth of a page load. [`RhAlloc`] serves blocks of up to
//! [`MAX_SMALL`] bytes from per-thread free lists of fixed size classes,
//! carved from 256 KiB chunks, on threads that opted in
//! ([`enable_for_this_thread`], done by every new [`crate::Realm`]); every
//! other request goes to the system allocator.
//!
//! * A block's size class follows from the `Layout` passed to `dealloc`, so
//!   blocks carry no header.
//! * Chunks are registered in a lock-free table, so `dealloc` can tell its
//!   own blocks from system ones on any thread.
//! * A thread frees into its own lists (blocks of one class are
//!   interchangeable). Threads that did not opt in hand freed blocks to a
//!   global pool, which opted-in threads drain before carving new memory.
//! * Chunk memory is reused, never returned to the operating system.
//!
//! Install it in a binary with
//! `#[global_allocator] static A: rabbithole_js::alloc::RhAlloc = rabbithole_js::alloc::RhAlloc;`.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::UnsafeCell;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Largest request served from size classes.
pub const MAX_SMALL: usize = 1024;
const CHUNK: usize = 1 << 18;
/// 16-byte granularity up to 256 bytes, then 64-byte steps.
const NCLASS: usize = 16 + 12;
const TABLE_BITS: u32 = 16;

#[inline(always)]
fn class_of(size: usize) -> usize {
    if size <= 256 {
        (size.max(1) + 15) / 16 - 1
    } else {
        16 + (size - 256 + 63) / 64 - 1
    }
}

#[inline(always)]
fn class_size(c: usize) -> usize {
    if c < 16 {
        (c + 1) * 16
    } else {
        256 + (c - 15) * 64
    }
}

/// Registered chunk bases (open addressing, insert-only).
static CHUNKS: [AtomicUsize; 1 << TABLE_BITS] = [const { AtomicUsize::new(0) }; 1 << TABLE_BITS];
static NCHUNKS: AtomicUsize = AtomicUsize::new(0);

/// Table slot of a chunk: its chunk number, so that chunks carved from
/// neighbouring memory (the usual case) have neighbouring entries and the
/// entries `dealloc` looks up stay in a few cache lines (a scattering hash
/// made most lookups miss the cache).
#[inline(always)]
fn slot_of(base: usize) -> usize {
    (base >> 18) & ((1 << TABLE_BITS) - 1)
}

#[inline]
fn is_ours(p: *mut u8) -> bool {
    if NCHUNKS.load(Ordering::Relaxed) == 0 {
        return false;
    }
    let base = p as usize & !(CHUNK - 1);
    let mut i = slot_of(base);
    loop {
        let e = CHUNKS[i].load(Ordering::Acquire);
        if e == base {
            return true;
        }
        if e == 0 {
            return false;
        }
        i = (i + 1) & ((1 << TABLE_BITS) - 1);
    }
}

/// Marks a table slot whose chunk was returned to the system (probing
/// continues past it; a new chunk may take the slot).
const TOMB: usize = usize::MAX;

/// Bytes carved from each chunk (by table slot), and scratch space for
/// [`reclaim`] to count free bytes per chunk. Only touched under the pool
/// lock, so the allocation paths are unchanged.
static USED: [AtomicUsize; 1 << TABLE_BITS] = [const { AtomicUsize::new(0) }; 1 << TABLE_BITS];
static FREE_SCRATCH: [AtomicUsize; 1 << TABLE_BITS] = [const { AtomicUsize::new(0) }; 1 << TABLE_BITS];
/// Chunks given back to the system by [`reclaim`] so far.
static RECLAIMED: AtomicUsize = AtomicUsize::new(0);

/// Chunks [`reclaim`] has returned to the system.
pub fn reclaimed_chunks() -> usize {
    RECLAIMED.load(Ordering::Relaxed)
}

fn find_slot(base: usize) -> Option<usize> {
    let mut i = slot_of(base);
    loop {
        let e = CHUNKS[i].load(Ordering::Acquire);
        if e == base {
            return Some(i);
        }
        if e == 0 {
            return None;
        }
        i = (i + 1) & ((1 << TABLE_BITS) - 1);
    }
}

/// Enter a chunk in the table; returns its slot.
fn register(base: usize) -> usize {
    let mut i = slot_of(base);
    loop {
        let e = CHUNKS[i].load(Ordering::Acquire);
        if e == 0 || e == TOMB {
            if CHUNKS[i].compare_exchange(e, base, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                if e == 0 {
                    NCHUNKS.fetch_add(1, Ordering::Relaxed);
                }
                USED[i].store(0, Ordering::Relaxed);
                return i;
            }
            continue;
        }
        i = (i + 1) & ((1 << TABLE_BITS) - 1);
    }
}

/// Free blocks shared by all threads: per class, a list linked through
/// the blocks' first word, plus the chunk being carved.
struct Pool {
    lists: [usize; NCLASS],
    carve: usize,
    carve_end: usize,
    /// Table slot of the chunk being carved.
    carve_slot: usize,
    /// Where [`take_decommitted`] resumes its search.
    dec_cursor: usize,
    #[cfg(windows)]
    arena: Arena,
}

/// Windows' system heap overallocates to satisfy a 256 KiB alignment.
/// Reserve addresses in groups, then commit only each registered chunk.
/// The pool lock serializes reservation, commitment and registration.
#[cfg(windows)]
struct Arena {
    next: usize,
    end: usize,
}

#[cfg(windows)]
impl Arena {
    unsafe fn chunk(&mut self) -> *mut u8 {
        use std::ffi::c_void;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn VirtualAlloc(address: *mut c_void, size: usize, flags: u32, protection: u32) -> *mut c_void;
        }
        const MEM_COMMIT: u32 = 0x1000;
        const MEM_RESERVE: u32 = 0x2000;
        const PAGE_NOACCESS: u32 = 1;
        const PAGE_READWRITE: u32 = 4;
        const ARENA_BYTES: usize = 32 * CHUNK;
        if self.next == self.end {
            let base = VirtualAlloc(null_mut(), ARENA_BYTES, MEM_RESERVE, PAGE_NOACCESS) as usize;
            if base == 0 { return null_mut(); }
            // VirtualAlloc guarantees allocation-granularity alignment
            // (normally 64 KiB), which can be smaller than our chunk.
            self.next = (base + CHUNK - 1) & !(CHUNK - 1);
            self.end = (base + ARENA_BYTES) & !(CHUNK - 1);
        }
        let p = VirtualAlloc(self.next as *mut c_void, CHUNK, MEM_COMMIT, PAGE_READWRITE);
        if !p.is_null() { self.next += CHUNK; }
        p.cast()
    }
}

/// A spin lock that never allocates. `std::sync::Mutex` must not be used
/// inside a global allocator: on macOS (and other pthread-backed targets)
/// it may allocate on first lock, which re-enters this allocator and
/// recurses until the stack overflows.
struct PoolLock {
    locked: std::sync::atomic::AtomicBool,
    pool: UnsafeCell<Pool>,
}

// SAFETY: the pool is only reached through `with`, which holds `locked`.
unsafe impl Sync for PoolLock {}

impl PoolLock {
    #[inline]
    fn with<R>(&self, f: impl FnOnce(&mut Pool) -> R) -> R {
        use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
        while self.locked.compare_exchange_weak(false, true, Acquire, Relaxed).is_err() {
            while self.locked.load(Relaxed) {
                std::hint::spin_loop();
            }
        }
        // SAFETY: we hold the lock, so this is the only reference.
        let r = f(unsafe { &mut *self.pool.get() });
        self.locked.store(false, Release);
        r
    }
}

static POOL: PoolLock = PoolLock {
    locked: std::sync::atomic::AtomicBool::new(false),
    pool: UnsafeCell::new(Pool {
        lists: [0; NCLASS], carve: 0, carve_end: 0, carve_slot: 0, dec_cursor: 0,
        #[cfg(windows)]
        arena: Arena { next: 0, end: 0 },
    }),
};

struct Cache {
    enabled: bool,
    /// The lists allocation takes from (`0..NCLASS`), then the quarantine
    /// lists (see [`quarantine_frees`]).
    lists: [*mut u8; 2 * NCLASS],
    /// Where frees go: 0, or `NCLASS` while quarantining.
    q: usize,
    /// Bytes allocated minus bytes freed by this thread while enabled
    /// (see [`thread_bytes_in_use`]).
    net: isize,
    /// Bytes allocated minus freed by this thread (while enabled) not yet
    /// added to [`LIVE`] (flushed past [`LIVE_FLUSH`] and at thread exit).
    live: isize,
}

thread_local! {
    static CACHE: UnsafeCell<Cache> = const { UnsafeCell::new(Cache { enabled: false, lists: [null_mut(); 2 * NCLASS], q: 0, net: 0, live: 0 }) };
}

/// Bytes live in the process: everything allocated through [`RhAlloc`] minus
/// everything freed, whichever thread did it. The per-thread
/// [`thread_bytes_in_use`] is not a measure of what a page holds: a block
/// allocated on one thread and freed on another (messages, the reclaim and
/// teardown threads, IO threads) raises the first thread's counter forever
/// and lowers the second's. Each thread batches its changes (see
/// [`LIVE_FLUSH`]), so the total is exact to within that per running thread.
static LIVE: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
const LIVE_FLUSH: isize = 256 * 1024;

/// Live bytes in the process (see [`LIVE`]); 0 when `RhAlloc` is not the
/// global allocator. Includes the calling thread's own pending change.
pub fn process_bytes_in_use() -> isize {
    let own = CACHE.try_with(|c| unsafe { (*c.get()).live }).unwrap_or(0);
    LIVE.load(Ordering::Relaxed) + own
}

#[inline]
fn live_add(c: &mut Cache, delta: isize) {
    if !c.enabled {
        // A thread that never enables the size classes has no exit hook to
        // flush a pending change, and allocates little: add it directly.
        LIVE.fetch_add(delta, Ordering::Relaxed);
        return;
    }
    c.live += delta;
    if c.live.abs() >= LIVE_FLUSH {
        LIVE.fetch_add(c.live, Ordering::Relaxed);
        c.live = 0;
    }
}

/// Bytes this thread allocated minus the bytes it freed through [`RhAlloc`]
/// since [`enable_for_this_thread`] (0 when `RhAlloc` is not the global
/// allocator). Only differences between two readings mean anything: the
/// garbage collector triggers on how much it grew since the last
/// collection, so garbage made of big objects (closures, errors with
/// stacks, strings) is collected before it piles up.
pub fn thread_bytes_in_use() -> isize {
    // SAFETY: the cache is only touched by its own thread.
    CACHE.try_with(|c| unsafe { (*c.get()).net }).unwrap_or(0)
}

#[inline]
fn account(delta: isize) {
    let r = CACHE.try_with(|c| {
        // SAFETY: the cache is only touched by its own thread.
        let c = unsafe { &mut *c.get() };
        if c.enabled {
            c.net += delta;
        }
        live_add(c, delta);
    });
    if r.is_err() {
        // Thread-local storage is gone (thread exit): count it directly.
        LIVE.fetch_add(delta, Ordering::Relaxed);
    }
}

/// Serve this thread's small allocations from the size-class allocator
/// (when it is the global allocator). Meant for long-lived threads that
/// allocate heavily (script and layout threads).
pub fn enable_for_this_thread() {
    if DISABLED.load(Ordering::Relaxed) {
        return;
    }
    // SAFETY: the cache is only touched by its own thread.
    CACHE.with(|c| unsafe { (*c.get()).enabled = true });
    // Hand the thread's free blocks back to the shared pool when it ends.
    EXIT_GUARD.with(|_| ());
}

/// Serve no thread from the size-class allocator (call before threads
/// enable it): small blocks then come from the system allocator, which
/// can return memory to the OS. The size-class chunks never go back, so
/// a page that allocated millions of small objects keeps that memory for
/// the life of the process.
pub fn disable_size_classes() {
    DISABLED.store(true, Ordering::Relaxed);
}

static DISABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// While on, this thread's frees of small blocks go to separate lists that
/// allocation never takes from, so blocks freed in bulk (a page being torn
/// down) are not reused by what is allocated meanwhile (the next page),
/// which would scatter live objects over their chunks and keep them from
/// being returned. Turn it off when the bulk is freed;
/// [`reclaim_in_background`] and [`reclaim_stats`] take the quarantined
/// blocks too (they are otherwise unused until then).
pub fn quarantine_frees(on: bool) {
    // (Windows has no reclaim to take the quarantined blocks back.)
    #[cfg(windows)]
    let _ = on;
    #[cfg(not(windows))]
    let _ = CACHE.try_with(|c| {
        // SAFETY: the cache is only touched by its own thread.
        unsafe { (*c.get()).q = if on { NCLASS } else { 0 } };
    });
}

/// Move the quarantined blocks to the lists allocation uses.
unsafe fn merge_quarantine(c: &mut Cache) {
    for k in 0..NCLASS {
        let head = c.lists[NCLASS + k];
        if head.is_null() {
            continue;
        }
        c.lists[NCLASS + k] = null_mut();
        let mut tail = head;
        loop {
            let n = next_of(tail);
            if n.is_null() {
                break;
            }
            tail = n;
        }
        set_next(tail, c.lists[k]);
        c.lists[k] = head;
    }
}

/// Returns a finished thread's cached free blocks to the shared pool (they
/// were lost with the thread, along with their chunks' memory).
struct ExitGuard;

thread_local! {
    static EXIT_GUARD: ExitGuard = const { ExitGuard };
}

impl Drop for ExitGuard {
    fn drop(&mut self) {
        let _ = CACHE.try_with(|c| unsafe {
            // SAFETY: the cache is only touched by its own thread.
            let c = &mut *c.get();
            c.enabled = false;
            LIVE.fetch_add(c.live, Ordering::Relaxed);
            c.live = 0;
            merge_quarantine(c);
            for k in 0..NCLASS {
                let head = c.lists[k];
                if head.is_null() {
                    continue;
                }
                c.lists[k] = null_mut();
                let mut tail = head;
                loop {
                    let n = next_of(tail);
                    if n.is_null() {
                        break;
                    }
                    tail = n;
                }
                POOL.with(|pool| {
                    set_next(tail, pool.lists[k] as *mut u8);
                    pool.lists[k] = head as usize;
                });
            }
        });
    }
}

/// Ask the CPU to start loading the cache line at `p` (a hint: never
/// faults, also for null or dangling pointers).
#[inline(always)]
pub(crate) fn prefetch<T>(p: *const T) {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: a prefetch is only a hint; it never faults.
    unsafe {
        std::arch::x86_64::_mm_prefetch::<{ std::arch::x86_64::_MM_HINT_T0 }>(p as *const i8)
    };
    #[cfg(not(target_arch = "x86_64"))]
    let _ = p;
}

#[inline(always)]
unsafe fn next_of(p: *mut u8) -> *mut u8 {
    *(p as *mut *mut u8)
}

#[inline(always)]
unsafe fn set_next(p: *mut u8, n: *mut u8) {
    *(p as *mut *mut u8) = n;
}

/// Fill `c`'s list for class `k` (empty) from the pool or new memory.
#[cold]
unsafe fn refill(c: &mut Cache, k: usize) -> bool {
    let size = class_size(k);
    POOL.with(|pool| refill_locked(pool, c, k, size))
}

unsafe fn refill_locked(pool: &mut Pool, c: &mut Cache, k: usize, size: usize) -> bool {
    let shared = pool.lists[k];
    if shared != 0 {
        // Take the whole shared list.
        pool.lists[k] = 0;
        c.lists[k] = shared as *mut u8;
        return true;
    }
    // Carve a batch of about 8 KiB.
    let want = (8192 / size).max(4);
    let mut head: *mut u8 = null_mut();
    let mut n = 0usize;
    for _ in 0..want {
        if pool.carve + size > pool.carve_end {
            if let Some((slot, start)) = take_decommitted(pool) {
                pool.carve_slot = slot;
                pool.carve = start;
                pool.carve_end = start + page_size();
            } else {
            // Registration is insert-only, serialized here by the pool lock.
            // Check capacity before committing memory that cannot be released.
            if NCHUNKS.load(Ordering::Relaxed) >= (1 << TABLE_BITS) / 2 { break; }
            #[cfg(windows)]
            let chunk = pool.arena.chunk();
            #[cfg(not(windows))]
            let chunk = System.alloc(Layout::from_size_align_unchecked(CHUNK, CHUNK));
            if chunk.is_null() { break; }
            pool.carve_slot = register(chunk as usize);
            pool.carve = chunk as usize;
            pool.carve_end = chunk as usize + CHUNK;
            }
        }
        let b = pool.carve as *mut u8;
        pool.carve += size;
        USED[pool.carve_slot].fetch_add(size, Ordering::Relaxed);
        set_next(b, head);
        head = b;
        n += 1;
    }
    if n == 0 {
        return false;
    }
    c.lists[k] = head;
    true
}

unsafe fn free_to_pool(p: *mut u8, k: usize) {
    POOL.with(|pool| {
        set_next(p, pool.lists[k] as *mut u8);
        pool.lists[k] = p as usize;
    });
}

/// Requests at least this big are reported with a backtrace on stderr
/// (0 = off; see [`trap_large_allocations`]).
static TRAP_BYTES: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static IN_TRAP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Debugging aid: report every allocation of at least `bytes` bytes (with
/// a backtrace) on stderr; 0 turns it off. `rabbithole` sets it from the
/// environment variable `RH_ALLOC_TRAP_MB`.
pub fn trap_large_allocations(bytes: usize) {
    TRAP_BYTES.store(bytes, Ordering::Relaxed);
}

#[cold]
#[inline(never)]
fn report_large(size: usize) {
    let _ = IN_TRAP.try_with(|t| {
        if t.replace(true) {
            return;
        }
        let bt = std::backtrace::Backtrace::force_capture();
        eprintln!("rabbithole: large allocation of {size} bytes on {:?}\n{bt}", std::thread::current().name());
        t.set(false);
    });
}

#[inline(always)]
fn check_large(size: usize) {
    let t = TRAP_BYTES.load(Ordering::Relaxed);
    if t != 0 && size >= t {
        report_large(size);
    }
}

/// Decommit granularity: the kernel's page size (at least 4 KiB, so at
/// most 64 pages per chunk).
fn page_size() -> usize {
    static CACHED: AtomicUsize = AtomicUsize::new(0);
    let c = CACHED.load(Ordering::Relaxed);
    if c != 0 {
        return c;
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let size = {
        extern "C" {
            fn sysconf(name: i32) -> isize;
        }
        #[cfg(target_os = "android")]
        const SC_PAGESIZE: i32 = 39;
        #[cfg(not(target_os = "android"))]
        const SC_PAGESIZE: i32 = 30;
        // SAFETY: plain libc query.
        unsafe { sysconf(SC_PAGESIZE) }
    };
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let size = 16384isize;
    let size = if size >= 4096 && (size as usize).is_power_of_two() && size as usize <= CHUNK / 4 { size as usize } else { 16384 };
    CACHED.store(size, Ordering::Relaxed);
    size
}

const MAX_PAGES: usize = CHUNK / 4096;

/// Per chunk slot: bit `i` set when page `i` was decommitted (its memory
/// returned to the OS, its blocks removed from the free lists) and waits to
/// be carved again. Only touched under the pool lock.
static DECOMMITTED: [std::sync::atomic::AtomicU64; 1 << TABLE_BITS] = [const { std::sync::atomic::AtomicU64::new(0) }; 1 << TABLE_BITS];
/// Scratch for [`reclaim`]: candidate number + 1 per chunk slot.
static CAND: [AtomicUsize; 1 << TABLE_BITS] = [const { AtomicUsize::new(0) }; 1 << TABLE_BITS];
/// Some page may be decommitted (a search can end the wait).
static DEC_PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static DECOMMITTED_BYTES: AtomicUsize = AtomicUsize::new(0);

/// Bytes handed back to the OS by page decommits so far.
pub fn decommitted_bytes() -> usize {
    DECOMMITTED_BYTES.load(Ordering::Relaxed)
}

/// Take a decommitted page to carve from again: (slot, start address).
fn take_decommitted(pool: &mut Pool) -> Option<(usize, usize)> {
    if !DEC_PENDING.load(Ordering::Relaxed) {
        return None;
    }
    let n = 1usize << TABLE_BITS;
    for step in 0..n {
        let slot = (pool.dec_cursor + step) % n;
        let mask = DECOMMITTED[slot].load(Ordering::Relaxed);
        if mask == 0 {
            continue;
        }
        let base = CHUNKS[slot].load(Ordering::Relaxed);
        if base == 0 || base == TOMB {
            DECOMMITTED[slot].store(0, Ordering::Relaxed);
            continue;
        }
        let bit = mask.trailing_zeros() as usize;
        DECOMMITTED[slot].store(mask & !(1u64 << bit), Ordering::Relaxed);
        pool.dec_cursor = slot;
        return Some((slot, base + bit * page_size()));
    }
    DEC_PENDING.store(false, Ordering::Relaxed);
    None
}

/// What [`reclaim_stats`] saw and did.
#[derive(Debug, Default, Clone, Copy)]
pub struct ReclaimStats {
    /// Live chunks, chunks whose free blocks cover everything carved (and
    /// were released), and chunks at least 99 / 90 / 50 percent free.
    pub chunks: usize,
    pub released_chunks: usize,
    pub free99: usize,
    pub free90: usize,
    pub free50: usize,
    /// Free bytes in the calling thread's lists and in the shared pool.
    pub thread_free: usize,
    pub pool_free: usize,
    /// Carved bytes that are neither in those lists nor released: blocks in
    /// use, or free blocks cached by other threads.
    pub unseen: usize,
    /// Pages returned to the OS by this call.
    pub decommitted_pages: usize,
}

/// Give memory the allocator holds back to the system: whole chunks that
/// hold nothing but free blocks, and pages inside other chunks that
/// are covered by free blocks only.
///
/// Looks at the calling thread's free lists and the shared pool (blocks
/// other threads cache are invisible, so memory they use stays; a thread
/// that ends hands its blocks to the pool, and a thread that frees a block
/// puts it in its own list wherever the block was allocated). Returns the
/// number of chunks released. Nothing is allocated through this allocator
/// while the pool is locked, and the allocation paths are untouched.
pub fn reclaim() -> usize {
    reclaim_stats().released_chunks
}

pub fn reclaim_stats() -> ReclaimStats {
    #[cfg(windows)]
    return ReclaimStats::default();
    #[cfg(not(windows))]
    {
        let mut stats = ReclaimStats::default();
        // One reclaim at a time (a background one may be running).
        if !bg::acquire(std::time::Duration::from_secs(3)) {
            return stats;
        }
        let _ = CACHE.try_with(|c| unsafe {
            // SAFETY: the cache is only touched by its own thread.
            let c = &mut *c.get();
            merge_quarantine(c);
            POOL.with(|pool| stats = reclaim_locked(pool, c));
        });
        bg::release();
        stats
    }
}

/// Like [`reclaim_stats`], but the work is done by another thread: this
/// one only hands over its free lists (and the shared pool's) in
/// O(size classes), and goes on allocating (from the pool and new chunks,
/// until the survivors are given back). `done` runs on the reclaiming
/// thread with what it saw and did, and how long it took. Returns false
/// (and does nothing) when a reclaim is already running, the thread cannot
/// be started, or on Windows.
pub fn reclaim_in_background(done: impl FnOnce(ReclaimStats, std::time::Duration) + Send + 'static) -> bool {
    #[cfg(windows)]
    {
        let _ = done;
        false
    }
    #[cfg(not(windows))]
    {
        bg::start(Box::new(done), true)
    }
}

/// [`reclaim_in_background`] limited to the quarantined blocks and the
/// shared pool: the blocks this thread caches stay where they are, so it
/// keeps allocating from them instead of carving new chunks meanwhile.
pub fn reclaim_quarantine_in_background(done: impl FnOnce(ReclaimStats, std::time::Duration) + Send + 'static) -> bool {
    #[cfg(windows)]
    {
        let _ = done;
        false
    }
    #[cfg(not(windows))]
    {
        bg::start(Box::new(done), false)
    }
}

/// Move the blocks this thread caches to its quarantine lists (see
/// [`quarantine_frees`]): what is allocated next comes from other chunks,
/// so the chunks of a page being replaced are not refilled with the next
/// page's objects before the reclaim can give them back. Costs a walk of
/// the quarantine lists only (normally empty here).
pub fn quarantine_cache() {
    #[cfg(windows)]
    {}
    #[cfg(not(windows))]
    let _ = CACHE.try_with(|c| unsafe {
        // SAFETY: the cache is only touched by its own thread.
        let c = &mut *c.get();
        for k in 0..NCLASS {
            let head = c.lists[k];
            if head.is_null() {
                continue;
            }
            c.lists[k] = null_mut();
            let q = c.lists[NCLASS + k];
            if !q.is_null() {
                let mut tail = q;
                loop {
                    let n = next_of(tail);
                    if n.is_null() {
                        break;
                    }
                    tail = n;
                }
                set_next(tail, head);
            } else {
                c.lists[NCLASS + k] = head;
            }
        }
    });
}

/// Is a background reclaim running?
pub fn background_reclaim_running() -> bool {
    #[cfg(windows)]
    {
        false
    }
    #[cfg(not(windows))]
    {
        bg::BUSY.load(Ordering::Acquire)
    }
}

#[cfg(not(windows))]
unsafe fn reclaim_locked(pool: &mut Pool, c: &mut Cache) -> ReclaimStats {
    let n = 1usize << TABLE_BITS;
    let mut st = ReclaimStats::default();
    // Pass 1: free bytes per chunk.
    let count = |head: *mut u8, k: usize, total: &mut usize| {
        let mut p = head;
        while !p.is_null() {
            if let Some(slot) = find_slot(p as usize & !(CHUNK - 1)) {
                FREE_SCRATCH[slot].fetch_add(class_size(k), Ordering::Relaxed);
                *total += class_size(k);
            }
            p = next_of(p);
        }
    };
    for k in 0..NCLASS {
        count(c.lists[k], k, &mut st.thread_free);
        count(pool.lists[k] as *mut u8, k, &mut st.pool_free);
    }
    let current = if pool.carve_end != 0 { Some(pool.carve_slot) } else { None };
    let live = |slot: usize| -> bool {
        let base = CHUNKS[slot].load(Ordering::Relaxed);
        base != 0 && base != TOMB
    };
    let whole = |slot: usize| -> bool {
        live(slot) && Some(slot) != current && {
            let used = USED[slot].load(Ordering::Relaxed);
            used != 0 && FREE_SCRATCH[slot].load(Ordering::Relaxed) == used
        }
    };
    let mut any_whole = false;
    let mut ncand = 0usize;
    for slot in 0..n {
        if !live(slot) {
            continue;
        }
        let used = USED[slot].load(Ordering::Relaxed);
        let free = FREE_SCRATCH[slot].load(Ordering::Relaxed);
        st.chunks += 1;
        st.unseen += used.saturating_sub(free);
        if used > 0 {
            if free * 100 >= used * 99 { st.free99 += 1; }
            if free * 100 >= used * 90 { st.free90 += 1; }
            if free * 100 >= used * 50 { st.free50 += 1; }
        }
        if whole(slot) {
            any_whole = true;
        } else if Some(slot) != current && free >= page_size() {
            ncand += 1;
            CAND[slot].store(ncand, Ordering::Relaxed);
        }
    }
    // Pass 2: unlink the blocks that will go, given a predicate on (block, size).
    let filter = |head: *mut u8, k: usize, gone: &dyn Fn(usize, usize) -> bool, removed: &mut dyn FnMut(usize, usize)| -> *mut u8 {
        let mut new_head: *mut u8 = null_mut();
        let mut tail: *mut u8 = null_mut();
        let mut p = head;
        while !p.is_null() {
            let next = next_of(p);
            if gone(p as usize, class_size(k)) {
                removed(p as usize, class_size(k));
            } else {
                if tail.is_null() {
                    new_head = p;
                } else {
                    set_next(tail, p);
                }
                tail = p;
            }
            p = next;
        }
        if !tail.is_null() {
            set_next(tail, null_mut());
        }
        new_head
    };
    if any_whole {
        let gone = |p: usize, _size: usize| find_slot(p & !(CHUNK - 1)).is_some_and(whole);
        for k in 0..NCLASS {
            c.lists[k] = filter(c.lists[k], k, &gone, &mut |_, _| {});
            pool.lists[k] = filter(pool.lists[k] as *mut u8, k, &gone, &mut |_, _| {}) as usize;
        }
        for slot in 0..n {
            if whole(slot) {
                let base = CHUNKS[slot].load(Ordering::Relaxed);
                CHUNKS[slot].store(TOMB, Ordering::Release);
                USED[slot].store(0, Ordering::Relaxed);
                DECOMMITTED[slot].store(0, Ordering::Relaxed);
                CAND[slot].store(0, Ordering::Relaxed);
                System.dealloc(base as *mut u8, Layout::from_size_align_unchecked(CHUNK, CHUNK));
                st.released_chunks += 1;
            }
        }
        RECLAIMED.fetch_add(st.released_chunks, Ordering::Relaxed);
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        if ncand > 0 {
            decommit_pages(pool, c, ncand, &filter, &mut st);
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let _ = ncand;
    for slot in 0..n {
        FREE_SCRATCH[slot].store(0, Ordering::Relaxed);
        CAND[slot].store(0, Ordering::Relaxed);
    }
    st
}

/// Decommit pages of the candidate chunks that free blocks cover entirely.
#[cfg(all(not(windows), any(target_os = "linux", target_os = "android")))]
unsafe fn decommit_pages(
    pool: &mut Pool,
    c: &mut Cache,
    ncand: usize,
    filter: &dyn Fn(*mut u8, usize, &dyn Fn(usize, usize) -> bool, &mut dyn FnMut(usize, usize)) -> *mut u8,
    st: &mut ReclaimStats,
) {
    extern "C" {
        fn madvise(addr: *mut std::ffi::c_void, len: usize, advice: i32) -> i32;
    }
    const MADV_DONTNEED: i32 = 4;
    let page = page_size();
    let npages = CHUNK / page;
    let n = 1usize << TABLE_BITS;
    // Coverage bytes per candidate page, from the system allocator.
    let cover_layout = Layout::from_size_align_unchecked(ncand * MAX_PAGES * 4, 8);
    let cover = System.alloc_zeroed(cover_layout) as *mut u32;
    let masks_layout = Layout::from_size_align_unchecked(ncand * 8, 8);
    let masks = System.alloc_zeroed(masks_layout) as *mut u64;
    if cover.is_null() || masks.is_null() {
        if !cover.is_null() { System.dealloc(cover as *mut u8, cover_layout); }
        if !masks.is_null() { System.dealloc(masks as *mut u8, masks_layout); }
        return;
    }
    let add = |head: *mut u8, k: usize| {
        let size = class_size(k);
        let mut p = head;
        while !p.is_null() {
            let base = p as usize & !(CHUNK - 1);
            if let Some(slot) = find_slot(base) {
                let cand = CAND[slot].load(Ordering::Relaxed);
                if cand != 0 {
                    let (off, end) = (p as usize - base, p as usize - base + size);
                    let mut pi = off / page;
                    while pi * page < end && pi < npages {
                        let ov = end.min((pi + 1) * page) - off.max(pi * page);
                        *cover.add((cand - 1) * MAX_PAGES + pi) += ov as u32;
                        pi += 1;
                    }
                }
            }
            p = next_of(p);
        }
    };
    for k in 0..NCLASS {
        add(c.lists[k], k);
        add(pool.lists[k] as *mut u8, k);
    }
    let mut any = false;
    for slot in 0..n {
        let cand = CAND[slot].load(Ordering::Relaxed);
        if cand == 0 {
            continue;
        }
        for pi in 0..npages {
            if *cover.add((cand - 1) * MAX_PAGES + pi) as usize == page {
                *masks.add(cand - 1) |= 1u64 << pi;
                any = true;
            }
        }
    }
    if any {
        // Remove every block that touches a decommitted page.
        let gone = |p: usize, size: usize| -> bool {
            let base = p & !(CHUNK - 1);
            let Some(slot) = find_slot(base) else { return false };
            let cand = CAND[slot].load(Ordering::Relaxed);
            if cand == 0 {
                return false;
            }
            let m = *masks.add(cand - 1);
            let (off, end) = (p - base, p - base + size);
            (off / page..=((end - 1) / page).min(npages - 1)).any(|pi| m & (1u64 << pi) != 0)
        };
        let mut removed = |p: usize, size: usize| {
            if let Some(slot) = find_slot(p & !(CHUNK - 1)) {
                USED[slot].fetch_sub(size, Ordering::Relaxed);
            }
        };
        for k in 0..NCLASS {
            c.lists[k] = filter(c.lists[k], k, &gone, &mut removed);
            pool.lists[k] = filter(pool.lists[k] as *mut u8, k, &gone, &mut removed) as usize;
        }
        for slot in 0..n {
            let cand = CAND[slot].load(Ordering::Relaxed);
            if cand == 0 {
                continue;
            }
            let m = *masks.add(cand - 1);
            let base = CHUNKS[slot].load(Ordering::Relaxed);
            for pi in 0..npages {
                if m & (1u64 << pi) == 0 {
                    continue;
                }
                if madvise((base + pi * page) as *mut std::ffi::c_void, page, MADV_DONTNEED) == 0 {
                    DECOMMITTED[slot].fetch_or(1u64 << pi, Ordering::Relaxed);
                    DEC_PENDING.store(true, Ordering::Relaxed);
                    st.decommitted_pages += 1;
                    DECOMMITTED_BYTES.fetch_add(page, Ordering::Relaxed);
                }
            }
        }
    }
    System.dealloc(cover as *mut u8, cover_layout);
    System.dealloc(masks as *mut u8, masks_layout);
}

/// The reclaim done by a thread of its own (see [`reclaim_in_background`]).
///
/// The caller detaches its free lists and the pool's (O(size classes)); the
/// thread then owns those blocks exclusively: nothing allocates them, so it
/// can walk them without the pool lock. The lock is taken only for short
/// steps: to decide which chunks hold nothing but the blocks it owns
/// (`free == USED`, not the chunk being carved) and tombstone them in one
/// step, to record the decommitted pages, and to give the surviving blocks
/// back. Its bookkeeping is made of system memory (this allocator must
/// not be entered while the lock is held, nor while sizing its own tables).
#[cfg(not(windows))]
mod bg {
    use super::*;
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    pub(super) static BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    /// Wait until no reclaim runs and become the running one.
    pub(super) fn acquire(wait: Duration) -> bool {
        let t = Instant::now();
        while BUSY.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
            if t.elapsed() >= wait {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        true
    }

    pub(super) fn release() {
        BUSY.store(false, Ordering::Release);
    }

    type Done = Box<dyn FnOnce(ReclaimStats, Duration) + Send>;

    /// Heads of the lists to work on: the thread cache's and the pool's.
    struct Job {
        lists: [[usize; NCLASS]; 3],
        done: Done,
    }

    static WORKER: Mutex<Option<Sender<Job>>> = Mutex::new(None);

    fn sender() -> Option<Sender<Job>> {
        let mut w = WORKER.lock().unwrap_or_else(|e| e.into_inner());
        if w.is_none() {
            let (tx, rx) = channel::<Job>();
            std::thread::Builder::new().name("rh-reclaim".into()).spawn(move || main(rx)).ok()?;
            *w = Some(tx);
        }
        w.clone()
    }

    pub(super) fn start(done: Done, cache: bool) -> bool {
        let Some(tx) = sender() else { return false };
        if BUSY.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
            return false;
        }
        let mut job = Job { lists: [[0; NCLASS]; 3], done };
        // SAFETY: the cache is only touched by its own thread; the pool by
        // its lock.
        unsafe {
            let _ = CACHE.try_with(|c| {
                let c = &mut *c.get();
                for k in 0..NCLASS {
                    if cache {
                        job.lists[0][k] = c.lists[k] as usize;
                        c.lists[k] = null_mut();
                    }
                    job.lists[1][k] = c.lists[NCLASS + k] as usize;
                    c.lists[NCLASS + k] = null_mut();
                }
            });
            POOL.with(|pool| {
                for k in 0..NCLASS {
                    job.lists[2][k] = pool.lists[k];
                    pool.lists[k] = 0;
                }
            });
        }
        if let Err(e) = tx.send(job) {
            // The thread is gone: give the blocks back.
            unsafe { restore(&e.0.lists) };
            *WORKER.lock().unwrap_or_else(|e| e.into_inner()) = None;
            release();
            return false;
        }
        true
    }

    fn main(rx: Receiver<Job>) {
        while let Ok(job) = rx.recv() {
            let t = Instant::now();
            // SAFETY: the job owns its lists exclusively.
            let st = unsafe { reclaim_job(&job.lists) };
            let took = t.elapsed();
            release();
            (job.done)(st, took);
        }
    }

    /// Put blocks back into the pool (walking each list for its tail).
    unsafe fn restore(lists: &[[usize; NCLASS]; 3]) {
        for g in 0..3 {
            for k in 0..NCLASS {
                let head = lists[g][k] as *mut u8;
                if head.is_null() {
                    continue;
                }
                let mut tail = head;
                loop {
                    let n = next_of(tail);
                    if n.is_null() {
                        break;
                    }
                    tail = n;
                }
                POOL.with(|pool| {
                    set_next(tail, pool.lists[k] as *mut u8);
                    pool.lists[k] = head as usize;
                });
            }
        }
    }

    /// A zeroed array of system memory.
    struct Arr<T> {
        ptr: *mut T,
        len: usize,
    }

    impl<T> Arr<T> {
        fn zeroed(len: usize) -> Option<Arr<T>> {
            let len = len.max(1);
            let layout = Layout::array::<T>(len).ok()?;
            // SAFETY: non-zero size; all-zero bytes are a valid `T` for the
            // integer types used here.
            let ptr = unsafe { System.alloc_zeroed(layout) } as *mut T;
            if ptr.is_null() { None } else { Some(Arr { ptr, len }) }
        }
        #[inline(always)]
        fn get(&self, i: usize) -> T
        where
            T: Copy,
        {
            debug_assert!(i < self.len);
            // SAFETY: in bounds.
            unsafe { *self.ptr.add(i) }
        }
        #[inline(always)]
        fn set(&self, i: usize, v: T) {
            debug_assert!(i < self.len);
            // SAFETY: in bounds.
            unsafe { *self.ptr.add(i) = v }
        }
    }

    impl<T> Drop for Arr<T> {
        fn drop(&mut self) {
            // SAFETY: allocated in `zeroed` with this layout.
            unsafe { System.dealloc(self.ptr as *mut u8, Layout::array::<T>(self.len).unwrap()) }
        }
    }

    type Lists = [[*mut u8; NCLASS]; 3];

    /// Rebuild every list without the blocks `gone` names; the others go to
    /// `kept` (block, class). Returns nothing: `heads` and `tails` are updated.
    unsafe fn filter(heads: &mut Lists, tails: &mut Lists, gone: &mut dyn FnMut(usize, usize) -> bool, kept: &mut dyn FnMut(usize, usize)) {
        for g in 0..3 {
            for k in 0..NCLASS {
                let size = class_size(k);
                let mut head: *mut u8 = null_mut();
                let mut tail: *mut u8 = null_mut();
                let mut p = heads[g][k];
                while !p.is_null() {
                    let next = next_of(p);
                    if !gone(p as usize, size) {
                        kept(p as usize, size);
                        if tail.is_null() {
                            head = p;
                        } else {
                            set_next(tail, p);
                        }
                        tail = p;
                    }
                    p = next;
                }
                if !tail.is_null() {
                    set_next(tail, null_mut());
                }
                heads[g][k] = head;
                tails[g][k] = tail;
            }
        }
    }

    #[allow(unused_variables, unused_mut)]
    unsafe fn reclaim_job(job: &[[usize; NCLASS]; 3]) -> ReclaimStats {
        let mut st = ReclaimStats::default();
        let n = 1usize << TABLE_BITS;
        let mut heads: Lists = [[null_mut(); NCLASS]; 3];
        for g in 0..3 {
            for k in 0..NCLASS {
                heads[g][k] = job[g][k] as *mut u8;
            }
        }
        let mut tails: Lists = [[null_mut(); NCLASS]; 3];
        let (Some(free), Some(whole), Some(maybe), Some(cand)) = (Arr::<usize>::zeroed(n), Arr::<u8>::zeroed(n), Arr::<u32>::zeroed(n), Arr::<u32>::zeroed(n)) else {
            restore(job);
            return st;
        };
        // Pass 1: free bytes per chunk.
        for g in 0..3 {
            for k in 0..NCLASS {
                let size = class_size(k);
                let mut total = 0usize;
                let mut p = heads[g][k];
                while !p.is_null() {
                    if let Some(slot) = find_slot(p as usize & !(CHUNK - 1)) {
                        free.set(slot, free.get(slot) + size);
                        total += size;
                    }
                    p = next_of(p);
                }
                if g < 2 { st.thread_free += total } else { st.pool_free += total }
            }
        }
        let live = |slot: usize| -> bool {
            let base = CHUNKS[slot].load(Ordering::Relaxed);
            base != 0 && base != TOMB
        };
        // Statistics, and the chunks that look entirely free (to be
        // checked under the lock).
        let mut nmaybe = 0usize;
        for slot in 0..n {
            if !live(slot) {
                continue;
            }
            let used = USED[slot].load(Ordering::Relaxed);
            let f = free.get(slot);
            st.chunks += 1;
            st.unseen += used.saturating_sub(f);
            if used > 0 {
                if f * 100 >= used * 99 { st.free99 += 1; }
                if f * 100 >= used * 90 { st.free90 += 1; }
                if f * 100 >= used * 50 { st.free50 += 1; }
                if f == used {
                    maybe.set(nmaybe, slot as u32);
                    nmaybe += 1;
                }
            }
        }
        // Step 2, under the lock: chunks whose every carved byte is in
        // the lists we own go out of the table (nothing can carve from or
        // register over them any more); O(candidates).
        let bases = Arr::<usize>::zeroed(nmaybe);
        let Some(bases) = bases else {
            restore(job);
            return st;
        };
        let mut nwhole = 0usize;
        let current = POOL.with(|pool| {
            let current = if pool.carve_end != 0 { Some(pool.carve_slot) } else { None };
            for i in 0..nmaybe {
                let slot = maybe.get(i) as usize;
                let base = CHUNKS[slot].load(Ordering::Relaxed);
                if base == 0 || base == TOMB || Some(slot) == current {
                    continue;
                }
                let used = USED[slot].load(Ordering::Relaxed);
                if used != 0 && free.get(slot) == used {
                    bases.set(nwhole, base);
                    nwhole += 1;
                    whole.set(slot, 1);
                    CHUNKS[slot].store(TOMB, Ordering::Release);
                    USED[slot].store(0, Ordering::Relaxed);
                    DECOMMITTED[slot].store(0, Ordering::Relaxed);
                }
            }
            current
        });
        // Pages to decommit: free blocks of the other chunks, except the one
        // being carved, may cover whole pages.
        let page = page_size();
        let mut ncand = 0usize;
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            for slot in 0..n {
                if live(slot) && whole.get(slot) == 0 && Some(slot) != current && free.get(slot) >= page {
                    ncand += 1;
                    cand.set(slot, ncand as u32);
                    // (`maybe` is free again: candidate number -> slot.)
                    maybe.set(ncand - 1, slot as u32);
                }
            }
        }
        let npages = CHUNK / page;
        let cover = Arr::<u32>::zeroed(ncand * MAX_PAGES);
        let masks = Arr::<u64>::zeroed(ncand);
        if ncand > 0 && (cover.is_none() || masks.is_none()) {
            ncand = 0;
        }
        // Pass 2: unlink the blocks of the tombstoned chunks (their chunks
        // are still mapped) and count what covers the candidate pages.
        {
            let mut gone = |p: usize, _size: usize| find_slot(p & !(CHUNK - 1)).is_none();
            let mut kept = |p: usize, size: usize| {
                if ncand == 0 {
                    return;
                }
                let base = p & !(CHUNK - 1);
                let Some(slot) = find_slot(base) else { return };
                let c = cand.get(slot) as usize;
                if c != 0 {
                    let cover = cover.as_ref().unwrap();
                    let (off, end) = (p - base, p - base + size);
                    let mut pi = off / page;
                    while pi * page < end && pi < npages {
                        let ov = end.min((pi + 1) * page) - off.max(pi * page);
                        cover.set((c - 1) * MAX_PAGES + pi, cover.get((c - 1) * MAX_PAGES + pi) + ov as u32);
                        pi += 1;
                    }
                }
            };
            filter(&mut heads, &mut tails, &mut gone, &mut kept);
        }
        for i in 0..nwhole {
            System.dealloc(bases.get(i) as *mut u8, Layout::from_size_align_unchecked(CHUNK, CHUNK));
        }
        st.released_chunks = nwhole;
        if nwhole > 0 {
            RECLAIMED.fetch_add(nwhole, Ordering::Relaxed);
        }
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            if ncand > 0 {
                let (cover, masks) = (cover.as_ref().unwrap(), masks.as_ref().unwrap());
                let mut any = false;
                for slot in 0..n {
                    let c = cand.get(slot) as usize;
                    if c == 0 {
                        continue;
                    }
                    for pi in 0..npages {
                        if cover.get((c - 1) * MAX_PAGES + pi) as usize == page {
                            masks.set(c - 1, masks.get(c - 1) | (1u64 << pi));
                            any = true;
                        }
                    }
                }
                if any {
                    // Remove every block that touches a page to decommit.
                    let mut gone = |p: usize, size: usize| -> bool {
                        let base = p & !(CHUNK - 1);
                        let Some(slot) = find_slot(base) else { return false };
                        let c = cand.get(slot) as usize;
                        if c == 0 {
                            return false;
                        }
                        let m = masks.get(c - 1);
                        let (off, end) = (p - base, p - base + size);
                        let hit = (off / page..=((end - 1) / page).min(npages - 1)).any(|pi| m & (1u64 << pi) != 0);
                        if hit {
                            USED[slot].fetch_sub(size, Ordering::Relaxed);
                        }
                        hit
                    };
                    filter(&mut heads, &mut tails, &mut gone, &mut |_, _| {});
                    // The pages go back to the OS outside the lock; only then
                    // may they be carved again.
                    extern "C" {
                        fn madvise(addr: *mut std::ffi::c_void, len: usize, advice: i32) -> i32;
                    }
                    const MADV_DONTNEED: i32 = 4;
                    for slot in 0..n {
                        let c = cand.get(slot) as usize;
                        if c == 0 {
                            continue;
                        }
                        let m = masks.get(c - 1);
                        let base = CHUNKS[slot].load(Ordering::Relaxed);
                        let mut done = 0u64;
                        for pi in 0..npages {
                            if m & (1u64 << pi) != 0 && madvise((base + pi * page) as *mut std::ffi::c_void, page, MADV_DONTNEED) == 0 {
                                done |= 1u64 << pi;
                                st.decommitted_pages += 1;
                                DECOMMITTED_BYTES.fetch_add(page, Ordering::Relaxed);
                            }
                        }
                        masks.set(c - 1, done);
                    }
                    POOL.with(|_pool| {
                        for c in 0..ncand {
                            if masks.get(c) != 0 {
                                DECOMMITTED[maybe.get(c) as usize].fetch_or(masks.get(c), Ordering::Relaxed);
                            }
                        }
                        DEC_PENDING.store(true, Ordering::Relaxed);
                    });
                }
            }
        }
        // Give the surviving blocks back.
        POOL.with(|pool| {
            for g in 0..3 {
                for k in 0..NCLASS {
                    if !heads[g][k].is_null() {
                        set_next(tails[g][k], pool.lists[k] as *mut u8);
                        pool.lists[k] = heads[g][k] as usize;
                    }
                }
            }
        });
        st
    }
}

/// The allocator (see the module docs).
pub struct RhAlloc;

unsafe impl GlobalAlloc for RhAlloc {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if layout.size() <= MAX_SMALL && layout.align() <= 16 {
            let k = class_of(layout.size());
            let r = CACHE.try_with(|c| {
                let c = &mut *c.get();
                if !c.enabled {
                    return null_mut();
                }
                if c.lists[k].is_null() && !refill(c, k) {
                    return null_mut();
                }
                let p = c.lists[k];
                let next = next_of(p);
                c.lists[k] = next;
                // Freed blocks are usually cold: start loading the one the
                // next request of this class will take, whose first word
                // that request reads.
                prefetch(next);
                c.net += layout.size() as isize;
                live_add(c, layout.size() as isize);
                p
            });
            if let Ok(p) = r {
                if !p.is_null() {
                    return p;
                }
            }
        }
        check_large(layout.size());
        account(layout.size() as isize);
        System.alloc(layout)
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if layout.size() <= MAX_SMALL && layout.align() <= 16 {
            let p = self.alloc(layout);
            if !p.is_null() {
                std::ptr::write_bytes(p, 0, layout.size());
            }
            return p;
        }
        // Big zeroed blocks come straight from the system (calloc: fresh
        // pages are already zero and are not touched until used).
        check_large(layout.size());
        account(layout.size() as isize);
        System.alloc_zeroed(layout)
    }

    #[inline]
    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        if layout.size() <= MAX_SMALL && layout.align() <= 16 && is_ours(p) {
            let k = class_of(layout.size());
            let done = CACHE.try_with(|c| {
                let c = &mut *c.get();
                if !c.enabled {
                    return false;
                }
                let i = c.q + k;
                set_next(p, c.lists[i]);
                c.lists[i] = p;
                c.net -= layout.size() as isize;
                live_add(c, -(layout.size() as isize));
                true
            });
            if done != Ok(true) {
                account(-(layout.size() as isize));
                free_to_pool(p, k);
            }
            return;
        }
        account(-(layout.size() as isize));
        System.dealloc(p, layout)
    }

    #[inline]
    unsafe fn realloc(&self, p: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if layout.size() <= MAX_SMALL && layout.align() <= 16 && is_ours(p) {
            if new_size <= MAX_SMALL && class_of(new_size) == class_of(layout.size()) {
                account(new_size as isize - layout.size() as isize);
                return p;
            }
            let q = self.alloc(Layout::from_size_align_unchecked(new_size, layout.align()));
            if !q.is_null() {
                std::ptr::copy_nonoverlapping(p, q, layout.size().min(new_size));
                self.dealloc(p, layout);
            }
            return q;
        }
        // A system block stays one (`dealloc` tells them apart by address).
        check_large(new_size);
        account(new_size as isize - layout.size() as isize);
        System.realloc(p, layout, new_size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reclaim tests share the pool: chunks must hold one test's blocks only.
    static RECLAIM_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Blocks allocated on one thread and freed on another: the allocating
    /// thread's own counter keeps them (it only means anything as a
    /// difference over a short time), the process counter does not.
    #[test]
    fn process_counter_follows_blocks_across_threads() {
        let _serial = RECLAIM_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let before = process_bytes_in_use();
        let layout = Layout::from_size_align(100, 8).unwrap();
        let (tx, rx) = std::sync::mpsc::channel::<Vec<usize>>();
        let (net_tx, net_rx) = std::sync::mpsc::channel::<(isize, isize)>();
        let alloc_thread = std::thread::spawn(move || unsafe {
            let a = RhAlloc;
            enable_for_this_thread();
            let start = thread_bytes_in_use();
            let blocks: Vec<usize> = (0..20_000).map(|_| a.alloc(layout) as usize).collect();
            let net = thread_bytes_in_use() - start;
            let proc_now = process_bytes_in_use();
            tx.send(blocks).unwrap();
            net_tx.send((net, proc_now)).unwrap();
        });
        let free_thread = std::thread::spawn(move || unsafe {
            let a = RhAlloc;
            for p in rx.recv().unwrap() {
                a.dealloc(p as *mut u8, layout);
            }
        });
        alloc_thread.join().unwrap();
        free_thread.join().unwrap();
        let (net, _) = net_rx.recv().unwrap();
        assert_eq!(net, 20_000 * 100, "the allocating thread counted its blocks");
        // Everything was freed: the process total is back (the freeing thread
        // never enabled the size classes, so its frees were added directly).
        let after = process_bytes_in_use();
        assert!((after - before).abs() < 2 * LIVE_FLUSH, "process live bytes {before} -> {after}");
    }

    #[cfg(not(windows))]
    #[test]
    fn reclaim_returns_free_chunks() {
        let _serial = RECLAIM_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let before = reclaimed_chunks();
        let released = std::thread::spawn(|| unsafe {
            let a = RhAlloc;
            enable_for_this_thread();
            let layout = Layout::from_size_align(100, 8).unwrap();
            let blocks: Vec<usize> = (0..40_000).map(|_| a.alloc(layout) as usize).collect();
            for p in &blocks {
                std::ptr::write_bytes(*p as *mut u8, 7, 100);
            }
            for p in blocks {
                a.dealloc(p as *mut u8, layout);
            }
            let n = reclaim();
            // The memory is usable again afterwards.
            let p = a.alloc(layout);
            assert!(!p.is_null());
            std::ptr::write_bytes(p, 1, 100);
            a.dealloc(p, layout);
            n
        })
        .join()
        .unwrap();
        // 40 000 blocks of 112 bytes span about 17 chunks.
        assert!(released >= 3, "released {released}");
        assert!(reclaimed_chunks() - before >= released);
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn reclaim_decommits_pages_around_long_lived_blocks() {
        let _serial = RECLAIM_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let before = decommitted_bytes();
        let (pages, kept_ok) = std::thread::spawn(|| unsafe {
            let a = RhAlloc;
            enable_for_this_thread();
            let layout = Layout::from_size_align(100, 8).unwrap();
            let blocks: Vec<usize> = (0..60_000).map(|_| a.alloc(layout) as usize).collect();
            for (i, p) in blocks.iter().enumerate() {
                std::ptr::write_bytes(*p as *mut u8, (i % 200) as u8 + 1, 100);
            }
            // Every 500th block lives on (one per ~56 KB); the rest are freed.
            let mut kept = Vec::new();
            for (i, p) in blocks.into_iter().enumerate() {
                if i % 500 == 0 {
                    kept.push((i, p));
                } else {
                    a.dealloc(p as *mut u8, layout);
                }
            }
            let st = reclaim_stats();
            // Survivors are intact, and freed memory can be carved again.
            let ok = kept.iter().all(|(i, p)| *(*p as *const u8) == (i % 200) as u8 + 1 && *((*p + 99) as *const u8) == (i % 200) as u8 + 1);
            let again: Vec<usize> = (0..60_000).map(|_| a.alloc(layout) as usize).collect();
            for p in &again {
                std::ptr::write_bytes(*p as *mut u8, 9, 100);
            }
            for p in again {
                a.dealloc(p as *mut u8, layout);
            }
            for (_, p) in kept {
                a.dealloc(p as *mut u8, layout);
            }
            (st.decommitted_pages, ok)
        })
        .join()
        .unwrap();
        assert!(kept_ok);
        // The 60 000 blocks span about 6.7 MB; most pages hold no survivor
        // when they come from fresh chunks. Other tests of this process
        // free blocks into the shared pool (threads that end hand theirs
        // over), and this test's blocks may come from there, mixed with
        // theirs: only ask for some pages.
        assert!(pages >= 16, "decommitted {pages} pages");
        assert!(decommitted_bytes() - before >= pages * page_size());
    }

    /// Allocate, fill and check blocks on this thread until `stop` says so.
    #[cfg(not(windows))]
    unsafe fn churn(layout: Layout, rounds: usize, stop: &dyn Fn() -> bool) -> usize {
        let a = RhAlloc;
        let mut done = 0;
        for r in 0..rounds {
            let blocks: Vec<usize> = (0..2_000).map(|_| a.alloc(layout) as usize).collect();
            let tag = (r % 250) as u8 + 1;
            for p in &blocks {
                assert!(*p != 0);
                std::ptr::write_bytes(*p as *mut u8, tag, layout.size());
            }
            for p in &blocks {
                assert_eq!(*(*p as *const u8), tag, "block overwritten");
                assert_eq!(*((*p + layout.size() - 1) as *const u8), tag, "block overwritten");
            }
            for p in blocks {
                a.dealloc(p as *mut u8, layout);
            }
            done += 1;
            if stop() {
                break;
            }
        }
        done
    }

    #[cfg(not(windows))]
    #[test]
    fn background_reclaim_returns_chunks_while_threads_allocate() {
        let _serial = RECLAIM_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let before = reclaimed_chunks();
        let finished = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();
        let f2 = finished.clone();
        let (st, took_ok, rounds, other) = std::thread::spawn(move || unsafe {
            let a = RhAlloc;
            enable_for_this_thread();
            let layout = Layout::from_size_align(100, 8).unwrap();
            let blocks: Vec<usize> = (0..40_000).map(|_| a.alloc(layout) as usize).collect();
            for p in &blocks {
                std::ptr::write_bytes(*p as *mut u8, 7, 100);
            }
            for p in blocks {
                a.dealloc(p as *mut u8, layout);
            }
            // Another opted-in thread keeps allocating while the reclaim
            // runs (started after the blocks above, so that it does not
            // share their chunks).
            let other = std::thread::spawn(move || {
                enable_for_this_thread();
                churn(Layout::from_size_align(48, 8).unwrap(), 1_000_000, &|| f2.load(Ordering::Relaxed))
            });
            assert!(reclaim_in_background(move |st, took| tx.send((st, took)).unwrap()));
            let mut rounds = 0;
            let got = loop {
                rounds += churn(layout, 1, &|| false);
                if let Ok(r) = rx.try_recv() {
                    break r;
                }
                assert!(rounds < 100_000, "the reclaim never finished");
            };
            // Still serving after the survivors came back.
            rounds += churn(layout, 20, &|| false);
            (got.0, got.1 < std::time::Duration::from_secs(60), rounds, other)
        })
        .join()
        .unwrap();
        finished.store(true, Ordering::Relaxed);
        assert!(other.join().unwrap() > 0);
        assert!(took_ok && rounds > 0);
        // 40 000 blocks of 112 bytes span about 17 chunks.
        assert!(st.released_chunks >= 3, "{st:?}");
        assert!(reclaimed_chunks() - before >= st.released_chunks);
        assert!(!background_reclaim_running());
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn background_reclaim_decommits_pages_around_long_lived_blocks() {
        let _serial = RECLAIM_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let before = decommitted_bytes();
        let (tx, rx) = std::sync::mpsc::channel();
        let (pages, ok) = std::thread::spawn(move || unsafe {
            let a = RhAlloc;
            enable_for_this_thread();
            let layout = Layout::from_size_align(100, 8).unwrap();
            let blocks: Vec<usize> = (0..60_000).map(|_| a.alloc(layout) as usize).collect();
            for (i, p) in blocks.iter().enumerate() {
                std::ptr::write_bytes(*p as *mut u8, (i % 200) as u8 + 1, 100);
            }
            let mut kept = Vec::new();
            for (i, p) in blocks.into_iter().enumerate() {
                if i % 500 == 0 {
                    kept.push((i, p));
                } else {
                    a.dealloc(p as *mut u8, layout);
                }
            }
            assert!(reclaim_in_background(move |st, _| tx.send(st).unwrap()));
            // Allocating meanwhile does not disturb the survivors.
            churn(layout, 5, &|| false);
            let st = rx.recv_timeout(std::time::Duration::from_secs(60)).unwrap();
            let intact = |kept: &[(usize, usize)]| kept.iter().all(|(i, p)| *(*p as *const u8) == (i % 200) as u8 + 1 && *((*p + 99) as *const u8) == (i % 200) as u8 + 1);
            let mut ok = intact(&kept);
            // Freed memory can be carved again, without overlapping survivors.
            let again: Vec<usize> = (0..60_000).map(|_| a.alloc(layout) as usize).collect();
            let live: std::collections::HashSet<usize> = kept.iter().map(|(_, p)| *p).collect();
            ok &= again.iter().all(|p| !live.contains(p));
            for p in &again {
                std::ptr::write_bytes(*p as *mut u8, 9, 100);
            }
            ok &= intact(&kept);
            for p in again {
                a.dealloc(p as *mut u8, layout);
            }
            for (_, p) in kept {
                a.dealloc(p as *mut u8, layout);
            }
            (st.decommitted_pages, ok)
        })
        .join()
        .unwrap();
        assert!(ok);
        assert!(pages >= 100, "decommitted {pages} pages");
        assert!(decommitted_bytes() - before >= pages * page_size());
    }

    #[cfg(not(windows))]
    #[test]
    fn quarantined_frees_are_not_reused_until_the_reclaim_takes_them() {
        let _serial = RECLAIM_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        std::thread::spawn(|| unsafe {
            let a = RhAlloc;
            enable_for_this_thread();
            let layout = Layout::from_size_align(80, 8).unwrap();
            let first: Vec<usize> = (0..3000).map(|_| a.alloc(layout) as usize).collect();
            let old: std::collections::HashSet<usize> = first.iter().copied().collect();
            quarantine_frees(true);
            for p in first {
                a.dealloc(p as *mut u8, layout);
            }
            // Allocation does not take from the quarantine.
            let second: Vec<usize> = (0..3000).map(|_| a.alloc(layout) as usize).collect();
            assert!(second.iter().all(|p| !old.contains(p)), "reused a quarantined block");
            for p in &second {
                std::ptr::write_bytes(*p as *mut u8, 5, 80);
            }
            quarantine_frees(false);
            // Frees now go back to the usual lists, and the reclaim finds
            // the quarantined blocks again (nothing is lost).
            for p in second {
                a.dealloc(p as *mut u8, layout);
            }
            let (tx, rx) = std::sync::mpsc::channel();
            assert!(reclaim_in_background(move |st, _| tx.send(st).unwrap()));
            let st = rx.recv_timeout(std::time::Duration::from_secs(60)).unwrap();
            assert!(st.thread_free >= 6000 * 80, "{st:?}");
            // Blocks are served again afterwards.
            let third: Vec<usize> = (0..3000).map(|_| a.alloc(layout) as usize).collect();
            for p in &third {
                std::ptr::write_bytes(*p as *mut u8, 7, 80);
            }
            for p in third {
                a.dealloc(p as *mut u8, layout);
            }
            // Quarantined frees are also merged by the synchronous reclaim.
            let more: Vec<usize> = (0..1000).map(|_| a.alloc(layout) as usize).collect();
            quarantine_frees(true);
            for p in more {
                a.dealloc(p as *mut u8, layout);
            }
            quarantine_frees(false);
            let st = reclaim_stats();
            assert!(st.thread_free >= 1000 * 80, "{st:?}");
        })
        .join()
        .unwrap();
    }

    #[test]
    fn classes_cover_sizes() {
        for s in 1..=MAX_SMALL {
            let k = class_of(s);
            assert!(k < NCLASS, "size {s}");
            assert!(class_size(k) >= s, "size {s} class {k}");
            if k > 0 {
                assert!(class_size(k - 1) < s, "size {s} not in the smallest class");
            }
            assert_eq!(class_size(k) % 16, 0);
        }
    }

    #[test]
    fn blocks_round_trip_across_threads() {
        // It carves from the shared pool: not while a reclaim test counts on
        // chunks holding its own blocks only.
        let _serial = RECLAIM_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let a = RhAlloc;
        enable_for_this_thread();
        unsafe {
            let mut v = Vec::new();
            for i in 0..5000usize {
                let l = Layout::from_size_align(1 + i % 700, 8).unwrap();
                let p = a.alloc(l);
                assert!(!p.is_null());
                std::ptr::write_bytes(p, (i % 251) as u8, l.size());
                v.push((p as usize, l));
            }
            for (i, (p, l)) in v.iter().enumerate() {
                assert_eq!(*(*p as *const u8) as usize, i % 251);
                assert_eq!(*((*p + l.size() - 1) as *const u8) as usize, i % 251);
            }
            // Free half on another (not opted-in) thread, half here.
            let (here, there): (Vec<_>, Vec<_>) = v.into_iter().enumerate().partition(|(i, _)| i % 2 == 0);
            std::thread::spawn(move || {
                for (_, (p, l)) in there {
                    RhAlloc.dealloc(p as *mut u8, l);
                }
            })
            .join()
            .unwrap();
            for (_, (p, l)) in here {
                a.dealloc(p as *mut u8, l);
            }
            // Reuse and grow.
            let l = Layout::from_size_align(24, 8).unwrap();
            let p = a.alloc(l);
            std::ptr::write_bytes(p, 7, 24);
            let q = a.realloc(p, l, 2000);
            assert_eq!(*q.add(23), 7);
            a.dealloc(q, Layout::from_size_align(2000, 8).unwrap());
        }
    }
}
