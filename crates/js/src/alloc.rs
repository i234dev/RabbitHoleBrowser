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
//! * Free blocks are reused. The reclaim passes below can also release
//!   whole chunks and, on Linux and Android, decommit individual pages.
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

/// Copy the words at `p`, up to the largest block there is, if `p` points
/// into memory of ours; returns how many. What a block is not long enough for
/// is from the blocks after it, in use or free.
pub(crate) fn copy_block(p: usize, to: &mut [u64; MAX_SMALL / 8]) -> usize {
    if p % 8 != 0 || !is_ours(p as *mut u8) {
        return 0;
    }
    // A chunk leaves the table under the lock, and is released after that: one
    // found in it while the lock is held stays mapped until the lock is free.
    POOL.with(|_| {
        if !is_ours(p as *mut u8) {
            return 0;
        }
        let end = (p & !(CHUNK - 1)) + CHUNK;
        let n = ((end - p) / 8).min(to.len());
        for (i, word) in to[..n].iter_mut().enumerate() {
            // SAFETY: aligned and within a chunk that is mapped; any bit pattern is a
            // u64. Another thread may write there meanwhile: whole words, then or before.
            *word = unsafe { std::ptr::read_volatile((p + 8 * i) as *const u64) };
        }
        n
    })
}

/// Bytes carved from each chunk (by table slot).
static USED: [AtomicUsize; 1 << TABLE_BITS] = [const { AtomicUsize::new(0) }; 1 << TABLE_BITS];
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

/// Free blocks shared by all threads, plus the chunk being carved. Per class,
/// a chain of batches: the blocks of a batch are linked through their first
/// word, and the second word of its first block points to the next batch (the
/// smallest class has room for both). So a list of any length is given and
/// taken in constant time, and nobody walks one to find its end.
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
    /// The [`FLUSH_EPOCH`] this thread last answered (see [`flush_if_requested`]).
    flush_seen: usize,
}

thread_local! {
    static CACHE: UnsafeCell<Cache> = const { UnsafeCell::new(Cache { enabled: false, lists: [null_mut(); 2 * NCLASS], q: 0, net: 0, live: 0, flush_seen: 0 }) };
}

/// Bytes live in the process: everything allocated through [`RhAlloc`] minus
/// everything freed, whichever thread did it. The per-thread
/// [`thread_bytes_in_use`] is not a measure of what a page holds: a block
/// allocated on one thread and freed on another (messages, the reclaim and
/// teardown threads, IO threads) raises the first thread's counter forever
/// and lowers the second's. Each thread batches its changes (see
/// [`LIVE_FLUSH`]), so the total is exact to within that per running thread.
///
/// The threads that cannot batch count every allocation: the total is the
/// sum of several counters, each on cache lines of its own and picked by
/// thread, so that such threads running side by side (one per frame and
/// style sheet being loaded) do not wait for each other at one address.
static LIVE: [LiveShard; LIVE_SHARDS] = [const { LiveShard(std::sync::atomic::AtomicIsize::new(0)) }; LIVE_SHARDS];
const LIVE_SHARDS: usize = 32;

/// (128 bytes: the cache line of Apple's processors, and the pair that x86
/// processors fetch together.)
#[repr(align(128))]
struct LiveShard(std::sync::atomic::AtomicIsize);

/// Add to the live total of the process through the counter of the thread
/// whose cache is at `cache`.
#[inline]
fn live_total_add(cache: usize, delta: isize) {
    // Thread-local blocks lie at least some hundred bytes apart, often a
    // power of two: mix the address and take high bits.
    let shard = (cache >> 4).wrapping_mul(0x9E37_79B9) >> 16 & (LIVE_SHARDS - 1);
    LIVE[shard].0.fetch_add(delta, Ordering::Relaxed);
}

/// The sum of the counters. A counter alone may be negative (a block freed
/// by another thread than the one that allocated it).
fn live_total() -> isize {
    LIVE.iter().map(|shard| shard.0.load(Ordering::Relaxed)).sum()
}
const LIVE_FLUSH: isize = 256 * 1024;

/// Live bytes in the process (see [`LIVE`]); 0 when `RhAlloc` is not the
/// global allocator. Includes the calling thread's own pending change.
pub fn process_bytes_in_use() -> isize {
    let own = CACHE.try_with(|c| unsafe { (*c.get()).live }).unwrap_or(0);
    live_total() + own
}

#[inline]
fn live_add(c: &mut Cache, delta: isize) {
    if !c.enabled {
        // A thread that never enables the size classes has no exit hook to
        // flush a pending change, and allocates little: add it directly.
        live_total_add(c as *const Cache as usize, delta);
        return;
    }
    c.live += delta;
    if c.live.abs() >= LIVE_FLUSH {
        live_total_add(c as *const Cache as usize, c.live);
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
    let net = CACHE.try_with(|c| unsafe { (*c.get()).net }).unwrap_or(0);
    clamp_to_process(net, process_bytes_in_use())
}

/// A thread cannot hold more than the process does: blocks this thread
/// allocated and other threads freed (see [`LIVE`]) keep raising its net
/// for good, so the reading is bounded by the process total instead of
/// growing past what the whole process ever held.
fn clamp_to_process(net: isize, live: isize) -> isize {
    if live <= 0 {
        return net;
    }
    net.clamp(-live, live)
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
        live_total_add(0, delta);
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

/// Move every free block this thread caches (allocation and quarantine
/// lists) to the shared pool, where reclaim sees them. O(size classes),
/// however long the lists are: a tab's thread does this between two messages.
unsafe fn flush_cache(c: &mut Cache) {
    let mut moved = false;
    for i in 0..2 * NCLASS {
        let head = c.lists[i];
        if head.is_null() {
            continue;
        }
        c.lists[i] = null_mut();
        POOL.with(|pool| push_batch(pool, i % NCLASS, head));
        moved = true;
    }
    if moved {
        POOL_DIRTY.store(true, Ordering::Relaxed);
    }
}

/// Free blocks reached the shared pool from a thread's cache since the last
/// pool-return round (see [`pool_return_tick`]).
static POOL_DIRTY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Bumped to ask every opted-in thread to hand its cached free blocks to the
/// pool at its next [`flush_if_requested`].
static FLUSH_EPOCH: AtomicUsize = AtomicUsize::new(0);

/// Ask all threads to give their cached free blocks to the shared pool (each
/// does it when it calls [`flush_if_requested`], normally at idle).
pub fn request_flush() {
    FLUSH_EPOCH.fetch_add(1, Ordering::Release);
}

/// If a flush was requested since this thread last looked, move its cached
/// free blocks to the pool. One atomic load otherwise; meant for idle ticks,
/// not for the allocation path.
pub fn flush_if_requested() {
    let epoch = FLUSH_EPOCH.load(Ordering::Acquire);
    let _ = CACHE.try_with(|c| unsafe {
        // SAFETY: the cache is only touched by its own thread.
        let c = &mut *c.get();
        if c.flush_seen != epoch {
            c.flush_seen = epoch;
            if c.enabled {
                flush_cache(c);
            }
        }
    });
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
            live_total_add(c as *const Cache as usize, c.live);
            c.live = 0;
            flush_cache(c);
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

/// The batch after the one that starts with block `p` (see [`Pool`]).
#[inline(always)]
unsafe fn next_batch(p: *mut u8) -> *mut u8 {
    *(p as *mut *mut u8).add(1)
}

/// Give the pool a list (linked by [`set_next`], ended by null) as a batch.
#[inline]
unsafe fn push_batch(pool: &mut Pool, k: usize, head: *mut u8) {
    *(head as *mut *mut u8).add(1) = pool.lists[k] as *mut u8;
    pool.lists[k] = head as usize;
}

/// Take a batch, null when there is none.
#[inline]
unsafe fn pop_batch(pool: &mut Pool, k: usize) -> *mut u8 {
    let head = pool.lists[k] as *mut u8;
    if !head.is_null() {
        pool.lists[k] = next_batch(head) as usize;
    }
    head
}

/// Call `f` with every block of a chain of batches and join them into one
/// list with the same first block.
unsafe fn join_batches(chain: *mut u8, mut f: impl FnMut(*mut u8)) {
    let mut batch = chain;
    while !batch.is_null() {
        let following = next_batch(batch);
        let mut p = batch;
        loop {
            f(p);
            let next = next_of(p);
            if next.is_null() {
                break;
            }
            p = next;
        }
        set_next(p, following);
        batch = following;
    }
}

/// The most a thread takes from the pool at once: the rest stays for others.
const REFILL_BYTES: usize = 32 << 10;

/// Fill `c`'s list for class `k` (empty) from the pool or new memory.
#[cold]
unsafe fn refill(c: &mut Cache, k: usize) -> bool {
    let size = class_size(k);
    if !POOL.with(|pool| refill_locked(pool, c, k, size)) {
        return false;
    }
    // Cut a long batch without holding the pool: it is this thread's now.
    let mut last = c.lists[k];
    for _ in 1..REFILL_BYTES / size {
        let next = next_of(last);
        if next.is_null() {
            return true;
        }
        last = next;
    }
    let rest = next_of(last);
    if !rest.is_null() {
        set_next(last, null_mut());
        POOL.with(|pool| push_batch(pool, k, rest));
    }
    true
}

unsafe fn refill_locked(pool: &mut Pool, c: &mut Cache, k: usize, size: usize) -> bool {
    let shared = pop_batch(pool, k);
    if !shared.is_null() {
        c.lists[k] = shared;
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
        // It joins the first batch: a batch of one block would make the
        // threads that take from the pool come for each.
        let first = pool.lists[k] as *mut u8;
        let following = if first.is_null() { null_mut() } else { next_batch(first) };
        set_next(p, first);
        *(p as *mut *mut u8).add(1) = following;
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

/// Per chunk slot: bit `i` set when page `i` was decommitted (its memory
/// returned to the OS, its blocks removed from the free lists) and waits to
/// be carved again. Only touched under the pool lock.
static DECOMMITTED: [std::sync::atomic::AtomicU64; 1 << TABLE_BITS] = [const { std::sync::atomic::AtomicU64::new(0) }; 1 << TABLE_BITS];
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
/// number of chunks released. The pool is locked only to take the lists and to
/// give them back: other threads go on meanwhile, from new memory.
pub fn reclaim() -> usize {
    reclaim_stats().released_chunks
}

pub fn reclaim_stats() -> ReclaimStats {
    #[cfg(windows)]
    return ReclaimStats::default();
    #[cfg(not(windows))]
    {
        // One reclaim at a time (a background one may be running).
        if !bg::acquire(std::time::Duration::from_secs(3)) {
            return ReclaimStats::default();
        }
        // As in the background: the walk is long, and the other threads need
        // the pool meanwhile.
        // SAFETY: the lists taken belong to this call alone.
        let stats = unsafe { bg::reclaim_job(&bg::detach(true)) };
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
        bg::start(Box::new(done), true, 0)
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
        bg::start(Box::new(done), false, 0)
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

/// Live bytes must have fallen this far from their high mark since the last
/// pool-return round to start another (see [`pool_return_tick`]).
const RETURN_MIN_FALL: isize = 8 << 20;
/// When they fell this far, in one round or several, the system allocator is
/// told to return what it keeps of the large blocks, too.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const TRIM_MIN_FALL: isize = 64 << 20;
/// How far they fell in the rounds since that was last done.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
static UNTRIMMED: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
const RETURN_MIN_INTERVAL_MS: u64 = 2_000;
/// The last round that was due did not start: another reclaim ran.
static RETURN_REFUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
const RETURN_BACKOFF_MS: u64 = 30_000;
/// A round starts no sooner than this many times what the last one took.
const RETURN_SHARE: u64 = 20;
/// Milliseconds the last round took.
static LAST_RETURN_TOOK_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How long after a round began another may. A round holds every free block
/// while it runs, so what a page allocates meanwhile takes new chunks, which
/// makes the next round longer: with rounds of a second every two, a page on
/// a phone that kept freeing and allocating as much grew without bound.
/// (What it holds is not all of them: see [`return_reserve`].)
fn return_wait(took_ms: u64, nothing_new: bool) -> u64 {
    let least = if nothing_new { RETURN_BACKOFF_MS } else { RETURN_MIN_INTERVAL_MS };
    least.max(took_ms.saturating_mul(RETURN_SHARE))
}
static HIGH_LIVE: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
static LAST_RETURN_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// The free blocks of each size class a round leaves in the pool, for what the
/// threads allocate while it runs: more when the last one was long, none when
/// it was short. In refills of a thread (see [`REFILL_BYTES`]).
fn return_reserve(took_ms: u64) -> usize {
    (took_ms / 20).min(64) as usize
}

/// The last round found nothing to return: wait longer unless live bytes fell.
static LAST_RETURN_EMPTY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Pages and chunks returned to the OS by [`pool_return_tick`] rounds.
static RETURN_ROUNDS: AtomicUsize = AtomicUsize::new(0);

/// Number of pool-return rounds [`pool_return_tick`] has started.
pub fn pool_return_rounds() -> usize {
    RETURN_ROUNDS.load(Ordering::Relaxed)
}

fn mono_ms() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64 + 1
}

/// How long until [`pool_return_tick`] starts the round it put off because the
/// last one was too recent; None: live bytes have not fallen. For a thread
/// that sleeps until something happens: nothing else would call it again.
pub fn pool_return_due() -> Option<std::time::Duration> {
    if HIGH_LIVE.load(Ordering::Relaxed) - process_bytes_in_use() < RETURN_MIN_FALL {
        return None;
    }
    let since = mono_ms().saturating_sub(LAST_RETURN_MS.load(Ordering::Relaxed));
    let left = return_wait(LAST_RETURN_TOOK_MS.load(Ordering::Relaxed), false).saturating_sub(since);
    // (Another reclaim runs, which can take seconds: no busy waiting.)
    let least = if RETURN_REFUSED.load(Ordering::Relaxed) { RETURN_MIN_INTERVAL_MS } else { 100 };
    Some(std::time::Duration::from_millis(left.max(least)))
}

/// Make glibc give back the free pages inside its heaps. Once it had to free a
/// large block with `munmap` it serves the next ones of up to 32 MB from there,
/// and it returns only the free end of each heap by itself. (macOS: [`large`].)
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn trim_system_heap() {
    extern "C" {
        fn malloc_trim(pad: usize) -> i32;
    }
    // SAFETY: a plain libc call; any thread may make it at any time.
    unsafe { malloc_trim(0) };
}

/// The policy that gives freed memory back to the OS without a request from a
/// page navigation: call it from a thread's idle tick or after it freed a lot
/// (a frame removed, a collection). Cheap when nothing is due (a few atomic
/// loads). Starts [`reclaim_in_background`] (the walk runs on the reclaim
/// thread; the caller only hands over its lists) when live bytes fell by 8 MB
/// below their high mark, or free blocks reached the pool from another
/// thread's cache, at most every 2 s (30 s after a round that returned
/// nothing, unless live bytes fell) and a twentieth of the time. Also answers a pending flush request and
/// asks the other threads to flush for the next round. Returns whether a
/// round started; `done` then runs on the reclaim thread. (On Windows a round
/// returns nothing to the OS: it puts the free blocks in order, as elsewhere.)
pub fn pool_return_tick(done: impl FnOnce(ReclaimStats, std::time::Duration) + Send + 'static) -> bool {
    flush_if_requested();
    let live = process_bytes_in_use();
    let high = HIGH_LIVE.fetch_max(live, Ordering::Relaxed).max(live);
    let fell = high - live >= RETURN_MIN_FALL;
    let dirty = POOL_DIRTY.load(Ordering::Relaxed);
    if !fell && !dirty {
        return false;
    }
    let now = mono_ms();
    let wait = return_wait(LAST_RETURN_TOOK_MS.load(Ordering::Relaxed), !fell && LAST_RETURN_EMPTY.load(Ordering::Relaxed));
    let last = LAST_RETURN_MS.load(Ordering::Relaxed);
    if last != 0 && now.saturating_sub(last) < wait {
        return false;
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    let fall = high - live;
    let wrapped = move |st: ReclaimStats, took: std::time::Duration| {
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        if UNTRIMMED.fetch_add(fall, Ordering::Relaxed) + fall >= TRIM_MIN_FALL {
            UNTRIMMED.store(0, Ordering::Relaxed);
            trim_system_heap();
        }
        LAST_RETURN_EMPTY.store(st.released_chunks == 0 && st.decommitted_pages == 0, Ordering::Relaxed);
        LAST_RETURN_TOOK_MS.store(took.as_millis() as u64, Ordering::Relaxed);
        done(st, took)
    };
    let started = bg::start(Box::new(wrapped), true, return_reserve(LAST_RETURN_TOOK_MS.load(Ordering::Relaxed)));
    RETURN_REFUSED.store(!started, Ordering::Relaxed);
    if !started {
        return false;
    }
    RETURN_ROUNDS.fetch_add(1, Ordering::Relaxed);
    LAST_RETURN_MS.store(now, Ordering::Relaxed);
    HIGH_LIVE.store(live, Ordering::Relaxed);
    POOL_DIRTY.store(false, Ordering::Relaxed);
    request_flush();
    // This thread's own lists went to the round already.
    let epoch = FLUSH_EPOCH.load(Ordering::Acquire);
    let _ = CACHE.try_with(|c| unsafe { (*c.get()).flush_seen = epoch });
    true
}

/// As if a long reclaim ran until this is dropped (tests of what goes on
/// meanwhile).
#[doc(hidden)]
#[cfg(not(windows))]
pub struct HeldReclaim(());

#[cfg(not(windows))]
impl HeldReclaim {
    pub fn new() -> Option<Self> {
        bg::acquire(std::time::Duration::from_secs(60)).then_some(Self(()))
    }
}

#[cfg(not(windows))]
impl Drop for HeldReclaim {
    fn drop(&mut self) {
        bg::release();
    }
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

/// Give a chunk back to the system allocator. The system allocator may keep
/// the block (glibc serves 256 KiB aligned blocks from its heap and does not
/// trim them), so the pages are returned to the kernel first.
unsafe fn release_chunk(base: usize) {
    if cfg!(windows) {
        unreachable!("the chunks of an arena stay");
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        extern "C" {
            fn madvise(addr: *mut std::ffi::c_void, len: usize, advice: i32) -> i32;
        }
        const MADV_DONTNEED: i32 = 4;
        madvise(base as *mut std::ffi::c_void, CHUNK, MADV_DONTNEED);
    }
    System.dealloc(base as *mut u8, Layout::from_size_align_unchecked(CHUNK, CHUNK));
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
#[cfg_attr(windows, allow(dead_code))]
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

    /// Heads of the lists to work on: the thread cache's and the pool's (the
    /// latter are chains of batches, see [`Pool`]).
    struct Job {
        lists: [[usize; NCLASS]; 3],
        /// See [`return_reserve`].
        reserve: usize,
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

    /// Take the free blocks away for a job: this thread's (`cache`), its
    /// quarantined ones, and the pool's.
    pub(super) unsafe fn detach(cache: bool) -> [[usize; NCLASS]; 3] {
        let mut lists = [[0; NCLASS]; 3];
        // The cache is only touched by its own thread; the pool by its lock.
        let _ = CACHE.try_with(|c| {
            let c = &mut *c.get();
            for k in 0..NCLASS {
                if cache {
                    lists[0][k] = std::mem::replace(&mut c.lists[k], null_mut()) as usize;
                }
                lists[1][k] = std::mem::replace(&mut c.lists[NCLASS + k], null_mut()) as usize;
            }
        });
        POOL.with(|pool| lists[2] = std::mem::take(&mut pool.lists));
        lists
    }

    /// Give back to the pool up to `refills` refills of each class from the
    /// blocks of the pool a job took, before it walks the rest.
    pub(super) unsafe fn keep_reserve(lists: &mut [usize; NCLASS], refills: usize) {
        if refills == 0 { return; }
        for (k, list) in lists.iter_mut().enumerate() {
            let head = *list as *mut u8;
            if head.is_null() { continue; }
            // (The blocks follow each other within a batch, and the batches too.)
            let (mut batch, mut last, mut left) = (head, head, refills * REFILL_BYTES / class_size(k));
            let rest = loop {
                left -= 1;
                let next = next_of(last);
                if left == 0 {
                    if next.is_null() { break next_batch(batch); }
                    // The batch is cut here: what follows is one of its own.
                    *(next as *mut *mut u8).add(1) = next_batch(batch);
                    set_next(last, null_mut());
                    break next;
                }
                if !next.is_null() { last = next; continue; }
                let following = next_batch(batch);
                if following.is_null() { break following; }
                (batch, last) = (following, following);
            };
            *list = rest as usize;
            POOL.with(|pool| {
                *(batch as *mut *mut u8).add(1) = pool.lists[k] as *mut u8;
                pool.lists[k] = head as usize;
            });
        }
    }

    pub(super) fn start(done: Done, cache: bool, reserve: usize) -> bool {
        let Some(tx) = sender() else { return false };
        if BUSY.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
            return false;
        }
        // SAFETY: the job owns the lists until it gives them back.
        let job = Job { lists: unsafe { detach(cache) }, reserve, done };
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
        while let Ok(mut job) = rx.recv() {
            let t = Instant::now();
            // SAFETY: as below.
            unsafe { keep_reserve(&mut job.lists[2], job.reserve) };
            // SAFETY: the job owns its lists exclusively.
            let st = unsafe { reclaim_job(&job.lists) };
            let took = t.elapsed();
            release();
            (job.done)(st, took);
        }
    }

    /// Put the blocks of a job that was not done back into the pool.
    unsafe fn restore(lists: &[[usize; NCLASS]; 3]) {
        for k in 0..NCLASS {
            join_batches(lists[2][k] as *mut u8, |_| {});
            for g in 0..3 {
                let head = lists[g][k] as *mut u8;
                if !head.is_null() {
                    POOL.with(|pool| push_batch(pool, k, head));
                }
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

    /// One row per live chunk at the start of this job. Only this reclaim
    /// can remove those chunks. A chunk registered later cannot own a block
    /// in our detached lists. Allocate the rows before walking the lists so
    /// the first walk can count both chunk and page coverage.
    struct PageCoverage {
        row: Arr<u32>, // index + 1, zero for slots absent at the start
        bytes: Arr<u32>,
        masks: Arr<u64>,
        page: usize,
        npages: usize,
    }

    impl PageCoverage {
        fn new() -> Option<Self> {
            if !cfg!(any(target_os = "linux", target_os = "android")) {
                return None;
            }
            let row = Arr::zeroed(CHUNKS.len())?;
            let mut rows = 0;
            for (slot, atom) in CHUNKS.iter().enumerate() {
                let base = atom.load(Ordering::Relaxed);
                if base != 0 && base != TOMB {
                    rows += 1;
                    row.set(slot, rows as u32);
                }
            }
            let page = page_size();
            let npages = CHUNK / page;
            Some(Self { row, bytes: Arr::zeroed(rows * npages)?, masks: Arr::zeroed(rows)?, page, npages })
        }

        #[inline]
        fn add(&self, slot: usize, p: usize, size: usize) {
            let row = self.row.get(slot) as usize;
            if row == 0 {
                return;
            }
            let off = p & (CHUNK - 1);
            // The allocator never carves a block across a chunk boundary.
            let end = off + size;
            debug_assert!(end <= CHUNK);
            for pi in off / self.page..=(end - 1) / self.page {
                let idx = (row - 1) * self.npages + pi;
                let n = end.min((pi + 1) * self.page) - off.max(pi * self.page);
                self.bytes.set(idx, self.bytes.get(idx) + n as u32);
            }
        }

        /// Reuse the whole-chunk work list for slots needing madvise.
        fn mark(&self, current: Option<usize>, whole: &Arr<u8>, free: &Arr<usize>, slots: &Arr<u32>) -> usize {
            let mut count = 0;
            for slot in 0..CHUNKS.len() {
                let row = self.row.get(slot) as usize;
                if row == 0 || Some(slot) == current || whole.get(slot) != 0 || free.get(slot) < self.page {
                    continue;
                }
                let mut mask = 0;
                for pi in 0..self.npages {
                    if self.bytes.get((row - 1) * self.npages + pi) as usize == self.page {
                        mask |= 1u64 << pi;
                    }
                }
                if mask != 0 {
                    self.masks.set(row - 1, mask);
                    slots.set(count, slot as u32);
                    count += 1;
                }
            }
            count
        }

        #[inline]
        fn touches_marked_page(&self, slot: usize, p: usize, size: usize) -> bool {
            let row = self.row.get(slot) as usize;
            if row == 0 {
                return false;
            }
            let mask = self.masks.get(row - 1);
            let off = p & (CHUNK - 1);
            (off / self.page..=(off + size - 1) / self.page).any(|pi| mask & (1u64 << pi) != 0)
        }

        #[cfg(any(target_os = "linux", target_os = "android"))]
        unsafe fn decommit(&self, slots: &Arr<u32>, count: usize, st: &mut ReclaimStats) {
            // The pages go back to the OS outside the lock. Only after
            // successful madvise may the pool carve from them again.
            extern "C" {
                fn madvise(addr: *mut std::ffi::c_void, len: usize, advice: i32) -> i32;
            }
            const MADV_DONTNEED: i32 = 4;
            for i in 0..count {
                let slot = slots.get(i) as usize;
                let row = self.row.get(slot) as usize - 1;
                let mask = self.masks.get(row);
                let base = CHUNKS[slot].load(Ordering::Relaxed);
                let mut done = 0u64;
                for pi in 0..self.npages {
                    if mask & (1u64 << pi) != 0 && madvise((base + pi * self.page) as *mut std::ffi::c_void, self.page, MADV_DONTNEED) == 0 {
                        done |= 1u64 << pi;
                        st.decommitted_pages += 1;
                        DECOMMITTED_BYTES.fetch_add(self.page, Ordering::Relaxed);
                    }
                }
                self.masks.set(row, done);
            }
            POOL.with(|_pool| {
                for i in 0..count {
                    let slot = slots.get(i) as usize;
                    let done = self.masks.get(self.row.get(slot) as usize - 1);
                    if done != 0 {
                        DECOMMITTED[slot].fetch_or(done, Ordering::Relaxed);
                    }
                }
                DEC_PENDING.store(true, Ordering::Relaxed);
            });
        }
    }

    #[test]
    fn coverage_counts_both_sides_of_a_page_boundary() {
        for page in [4096, 16384, 65536] {
            let npages = CHUNK / page;
            let c = PageCoverage {
                row: Arr::zeroed(CHUNKS.len()).unwrap(),
                bytes: Arr::zeroed(3 * npages).unwrap(),
                masks: Arr::zeroed(3).unwrap(),
                page,
                npages,
            };
            let free = Arr::zeroed(CHUNKS.len()).unwrap();
            let whole = Arr::zeroed(CHUNKS.len()).unwrap();
            let slots = Arr::zeroed(3).unwrap();
            let start = CHUNK - page;
            for slot in 1..=3 {
                c.row.set(slot, slot as u32);
                // One block crosses into the final page. The preceding
                // page stays live. Only the final page is fully covered.
                c.add(slot, start - 128, 256);
                for off in (start + 128..CHUNK).step_by(128) {
                    c.add(slot, off, 128);
                }
                free.set(slot, page + 128);
            }
            // Skip a chunk released in full and the one being carved.
            whole.set(2, 1);
            assert_eq!(c.mark(Some(3), &whole, &free, &slots), 1);
            assert_eq!(slots.get(0), 1);
            assert!(!c.touches_marked_page(1, start - 128, 128));
            assert!(c.touches_marked_page(1, start - 128, 256));
            assert!(c.touches_marked_page(1, CHUNK - 128, 128));
            assert!(!c.touches_marked_page(2, CHUNK - 128, 128));
            assert!(!c.touches_marked_page(3, CHUNK - 128, 128));
        }
    }

    /// Rebuild every list without the blocks `gone` names.
    unsafe fn filter(heads: &mut Lists, mut gone: impl FnMut(usize, usize) -> bool) {
        for g in 0..3 {
            for k in 0..NCLASS {
                let size = class_size(k);
                let mut head: *mut u8 = null_mut();
                let mut tail: *mut u8 = null_mut();
                let mut p = heads[g][k];
                let mut skipped = false;
                while !p.is_null() {
                    let next = next_of(p);
                    if gone(p as usize, size) {
                        skipped = true;
                    } else {
                        if tail.is_null() {
                            head = p;
                        } else if skipped {
                            set_next(tail, p);
                        }
                        tail = p;
                        skipped = false;
                    }
                    p = next;
                }
                if skipped && !tail.is_null() {
                    set_next(tail, null_mut());
                }
                heads[g][k] = head;
            }
        }
    }

    #[test]
    fn filtered_lists_keep_the_surviving_links_and_end() {
        let mut blocks = [[0usize; 2]; 6];
        let ptrs = blocks.each_mut().map(|b| b.as_mut_ptr().cast::<u8>());
        for mask in 0..1 << ptrs.len() {
            let mut heads: Lists = [[null_mut(); NCLASS]; 3];
            heads[1][0] = ptrs[0];
            // SAFETY: Each block holds a pointer-aligned link, and all
            // six remain in place throughout the walk.
            unsafe {
                for (i, &ptr) in ptrs.iter().enumerate() {
                    set_next(ptr, ptrs.get(i + 1).copied().unwrap_or(null_mut()));
                }
                let mut seen = 0;
                filter(&mut heads, |p, _| {
                    assert_eq!(p, ptrs[seen] as usize);
                    seen += 1;
                    mask & (1 << (seen - 1)) != 0
                });
                assert_eq!(seen, ptrs.len());
                let mut head = heads[1][0];
                for (i, &ptr) in ptrs.iter().enumerate() {
                    if mask & (1 << i) == 0 {
                        assert_eq!(head, ptr);
                        head = next_of(head);
                    }
                }
                assert!(head.is_null());
            }
        }
    }

    /// Give the surviving blocks back, each list as a batch.
    unsafe fn give_back(heads: &Lists) {
        POOL.with(|pool| {
            for list in heads {
                for (k, &head) in list.iter().enumerate() {
                    if !head.is_null() {
                        push_batch(pool, k, head);
                    }
                }
            }
        });
    }

    /// Give the surviving blocks back in the order of their addresses, in
    /// batches of one refill. The blocks of a removed frame come back spread
    /// over its chunks, and a page that takes them in that order waits for
    /// memory at each one: neighbours are loaded ahead. `most` is a bound to
    /// the blocks of a class. Each class goes back as soon as it is ready.
    unsafe fn give_back_in_order(heads: &mut Lists, most: usize) {
        // (The order is not worth more than 32 MB of numbers.)
        if most > 4 << 20 {
            return give_back(heads);
        }
        let Some(blocks) = Arr::<usize>::zeroed(most) else { return give_back(heads) };
        for k in 0..NCLASS {
            let mut n = 0;
            for list in heads.iter_mut() {
                let mut p = std::mem::replace(&mut list[k], null_mut());
                while !p.is_null() {
                    blocks.set(n, p as usize);
                    n += 1;
                    p = next_of(p);
                }
            }
            debug_assert!(n <= most);
            if n == 0 {
                continue;
            }
            // SAFETY: the first `n` were just written, and nobody else has them.
            let sorted = std::slice::from_raw_parts_mut(blocks.ptr, n);
            // (In place: nothing is allocated here.)
            sorted.sort_unstable();
            let piece = (REFILL_BYTES / class_size(k)).max(1);
            for (i, batch) in sorted.chunks(piece).enumerate() {
                for pair in batch.windows(2) {
                    set_next(pair[0] as *mut u8, pair[1] as *mut u8);
                }
                set_next(batch[batch.len() - 1] as *mut u8, null_mut());
                // The next batch, linked while nobody waits for the pool.
                let following = sorted.get((i + 1) * piece).copied().unwrap_or(0);
                *(batch[0] as *mut *mut u8).add(1) = following as *mut u8;
            }
            let (first, last) = (sorted[0], sorted[(n - 1) / piece * piece]);
            POOL.with(|pool| {
                *(last as *mut *mut u8).add(1) = pool.lists[k] as *mut u8;
                pool.lists[k] = first;
            });
        }
    }

    pub(super) unsafe fn reclaim_job(job: &[[usize; NCLASS]; 3]) -> ReclaimStats {
        let mut st = ReclaimStats::default();
        let n = 1usize << TABLE_BITS;
        let mut heads: Lists = [[null_mut(); NCLASS]; 3];
        for g in 0..3 {
            for k in 0..NCLASS {
                heads[g][k] = job[g][k] as *mut u8;
            }
        }
        let (Some(free), Some(whole), Some(maybe)) = (Arr::<usize>::zeroed(n), Arr::<u8>::zeroed(n), Arr::<u32>::zeroed(n)) else {
            restore(job);
            return st;
        };
        // Whole chunks can still be returned if page accounting cannot allocate.
        let pages = if heads.iter().flatten().any(|p| !p.is_null()) { PageCoverage::new() } else { None };
        // Pass 1: count free bytes, and make one list of the pool's batches.
        let mut blocks = [0usize; NCLASS];
        for g in 0..3 {
            for k in 0..NCLASS {
                let size = class_size(k);
                let mut total = 0usize;
                let mut count = |p: *mut u8| {
                    blocks[k] += 1;
                    if let Some(slot) = find_slot(p as usize & !(CHUNK - 1)) {
                        free.set(slot, free.get(slot) + size);
                        total += size;
                        if let Some(pages) = &pages {
                            pages.add(slot, p as usize, size);
                        }
                    }
                };
                if g == 2 {
                    join_batches(heads[g][k], count);
                } else {
                    let mut p = heads[g][k];
                    while !p.is_null() {
                        count(p);
                        p = next_of(p);
                    }
                }
                if g < 2 { st.thread_free += total } else { st.pool_free += total }
            }
        }
        let most = blocks.iter().copied().max().unwrap_or(0);
        if cfg!(windows) {
            give_back_in_order(&mut heads, most);
            return st;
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
            give_back(&heads);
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
        let marked = pages.as_ref().map_or(0, |p| p.mark(current, &whole, &free, &maybe));
        if nwhole > 0 || marked > 0 {
            // Pass 2: remove both kinds of blocks in one walk, before
            // releasing anything. Tombstoned chunks are still mapped.
            filter(&mut heads, |p, size| {
                let Some(slot) = find_slot(p & !(CHUNK - 1)) else { return true };
                let hit = marked != 0 && pages.as_ref().is_some_and(|c| c.touches_marked_page(slot, p, size));
                if hit {
                    USED[slot].fetch_sub(size, Ordering::Relaxed);
                }
                hit
            });
        }
        for i in 0..nwhole {
            release_chunk(bases.get(i));
        }
        st.released_chunks = nwhole;
        if nwhole > 0 {
            RECLAIMED.fetch_add(nwhole, Ordering::Relaxed);
        }
        #[cfg(any(target_os = "linux", target_os = "android"))]
        if let Some(pages) = pages.as_ref().filter(|_| marked != 0) {
            pages.decommit(&maybe, marked, &mut st);
        }
        give_back_in_order(&mut heads, most);
        st
    }
}

/// The allocator (see the module docs).
pub struct RhAlloc;

pub use sample::{dump_samples, sample_start};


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
                    sample::on_alloc(p, layout.size());
                    return p;
                }
            }
        }
        check_large(layout.size());
        account(layout.size() as isize);
        let p = large::alloc(layout);
        sample::on_alloc(p, layout.size());
        p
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
        let p = large::alloc_zeroed(layout);
        sample::on_alloc(p, layout.size());
        p
    }

    #[inline]
    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        sample::on_free(p);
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
        large::dealloc(p, layout)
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
        sample::on_free(p);
        let q = large::realloc(p, layout, new_size);
        sample::on_alloc(q, new_size);
        q
    }
}

#[path = "alloc_large.rs"]
mod large;

#[path = "alloc_sample.rs"]
mod sample;

#[cfg(test)]
mod tests {
    use super::*;

    /// The reclaim tests share the pool: chunks must hold one test's blocks only.
    static RECLAIM_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn thread_reading_is_bounded_by_the_process_total() {
        assert_eq!(clamp_to_process(3_500_000_000, 800_000_000), 800_000_000);
        assert_eq!(clamp_to_process(-3_500_000_000, 800_000_000), -800_000_000);
        assert_eq!(clamp_to_process(123, 800_000_000), 123);
        // No process total (allocator not installed): unchanged.
        assert_eq!(clamp_to_process(42, 0), 42);
    }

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

    /// The blocks of `k` in the pool, batch by batch, each seen once.
    unsafe fn pool_batches(k: usize) -> Vec<Vec<usize>> {
        POOL.with(|pool| {
            // (System memory only: this allocator is locked. The test binary's own is another.)
            let mut all = Vec::new();
            let mut batch = pool.lists[k] as *mut u8;
            while !batch.is_null() {
                let mut one = Vec::new();
                let mut p = batch;
                while !p.is_null() {
                    one.push(p as usize);
                    p = next_of(p);
                }
                all.push(one);
                batch = next_batch(batch);
            }
            all
        })
    }

    /// A thread that gives a long list back does not walk it, and one that
    /// needs blocks takes a bounded piece and leaves the rest to others.
    #[test]
    fn a_long_list_is_given_in_no_time_and_taken_in_pieces() {
        let _serial = RECLAIM_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        const MANY: usize = 1_000_000;
        for size in [16, 48, 1024] {
            let layout = Layout::from_size_align(size, 8).unwrap();
            let k = class_of(size);
            let many = MANY / (size / 16);
            let (blocks, took) = std::thread::spawn(move || unsafe {
                let a = RhAlloc;
                enable_for_this_thread();
                let blocks: Vec<usize> = (0..many).map(|_| a.alloc(layout) as usize).collect();
                // (In no order, as a page frees them: neighbours would be walked in no time.)
                for i in 0..many { a.dealloc(blocks[i * 611_953 % many] as *mut u8, layout); }
                let took = (0..5).map(|_| {
                    request_flush();
                    let t = std::time::Instant::now();
                    flush_if_requested();
                    let took = t.elapsed();
                    // The whole of it again, for the next measure.
                    CACHE.with(|c| (*c.get()).lists[k] = POOL.with(|pool| pop_batch(pool, k)));
                    took
                }).min().unwrap();
                (blocks, took)
            }).join().unwrap();
            assert!(took < std::time::Duration::from_micros(500), "{many} blocks of {size}: {took:?}");
            let before: Vec<usize> = unsafe { pool_batches(k) }.concat();
            let seen: std::collections::HashSet<usize> = before.iter().copied().collect();
            assert_eq!(seen.len(), before.len(), "a block is listed twice");
            assert!(blocks.iter().all(|p| seen.contains(p)), "a block is lost");
            // One block asked for: at most a piece leaves the pool, and with
            // the thread's end it is all back.
            std::thread::spawn(move || unsafe {
                enable_for_this_thread();
                let p = RhAlloc.alloc(layout);
                let left = pool_batches(k).concat().len();
                assert!(before.len() - left <= REFILL_BYTES / size, "{} of {} taken", before.len() - left, before.len());
                assert!(before.len() > left, "nothing taken from the pool");
                RhAlloc.dealloc(p, layout);
            }).join().unwrap();
            let after: Vec<usize> = unsafe { pool_batches(k) }.concat();
            assert_eq!(after.len(), seen.len());
            assert!(after.iter().all(|p| seen.contains(p)));
        }
    }

    /// A reclaim gives back what it keeps in the order of the addresses, in
    /// pieces a thread takes whole, and the next blocks served are neighbours.
    #[test]
    fn a_reclaim_gives_the_blocks_back_in_order() {
        let _serial = RECLAIM_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        for size in [16, 48, 1024] {
            let layout = Layout::from_size_align(size, 8).unwrap();
            let k = class_of(size);
            let many = 200_000 / (size / 16);
            std::thread::spawn(move || unsafe {
                let a = RhAlloc;
                enable_for_this_thread();
                let blocks: Vec<usize> = (0..many).map(|_| a.alloc(layout) as usize).collect();
                // Three of four are freed, in no order: no page is free as a whole.
                let freed: Vec<usize> = (0..many).map(|i| i * 611_953 % many).filter(|i| i % 4 != 0).map(|i| blocks[i]).collect();
                for &p in &freed { a.dealloc(p as *mut u8, layout); }
                // (Not `reclaim`, which does nothing on Windows.)
                assert!(bg::acquire(std::time::Duration::from_secs(10)));
                bg::reclaim_job(&bg::detach(true));
                bg::release();
                let batches = pool_batches(k);
                let all = batches.concat();
                assert!(all.is_sorted_by(|a, b| a < b), "{size}: not in order, or listed twice");
                assert!(batches.iter().all(|b| b.len() <= REFILL_BYTES / size), "{size}: a batch is longer than a refill");
                let listed: std::collections::HashSet<usize> = all.iter().copied().collect();
                // (A page of small blocks may have been free by chance, and is not listed then.)
                let kept = freed.iter().filter(|p| listed.contains(p)).count();
                assert!(kept * 10 >= freed.len() * 9, "{size}: {kept} of {} came back", freed.len());
                assert!((0..many).step_by(4).all(|i| !listed.contains(&blocks[i])), "{size}: a block in use is listed");
                let served: Vec<usize> = (0..batches[0].len()).map(|_| a.alloc(layout) as usize).collect();
                assert_eq!(served, batches[0]);
                for p in served { a.dealloc(p as *mut u8, layout); }
                for i in (0..many).step_by(4) { a.dealloc(blocks[i] as *mut u8, layout); }
            }).join().unwrap();
        }
    }

    /// The thread that reclaims walks every free block; the others can use the
    /// pool meanwhile.
    #[cfg(not(windows))]
    #[test]
    fn a_reclaim_does_not_keep_the_pool_from_other_threads() {
        use std::sync::atomic::AtomicBool;
        use std::time::{Duration, Instant};
        let _serial = RECLAIM_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let layout = Layout::from_size_align(16, 8).unwrap();
        let (busy, over) = (AtomicBool::new(false), AtomicBool::new(false));
        // The longest time the pool could not be had during a reclaim, of its whole time.
        let share = std::thread::scope(|s| {
            let other = s.spawn(|| {
                let (mut shares, mut wait) = (Vec::new(), Duration::ZERO);
                let mut start = None;
                while !over.load(Ordering::SeqCst) {
                    let t = Instant::now();
                    POOL.with(|_| ());
                    let took = t.elapsed();
                    match (start, busy.load(Ordering::SeqCst)) {
                        (None, true) => (start, wait) = (Some(t), took),
                        (Some(_), true) => wait = wait.max(took),
                        (Some(at), false) => { shares.push(wait.max(took).as_secs_f64() / Instant::now().duration_since(at).as_secs_f64()); start = None; }
                        (None, false) => {}
                    }
                }
                shares.into_iter().fold(f64::MAX, f64::min)
            });
            let worker = s.spawn(|| unsafe {
                enable_for_this_thread();
                const MANY: usize = 1_000_000;
                for _ in 0..5 {
                    // (One block in 64 stays, so that every page does.)
                    let blocks: Vec<usize> = (0..MANY).map(|_| RhAlloc.alloc(layout) as usize).collect();
                    let order = || (0..MANY).map(|i| i * 611_953 % MANY);
                    for i in order().filter(|i| i % 64 != 0) { RhAlloc.dealloc(blocks[i] as *mut u8, layout); }
                    busy.store(true, Ordering::SeqCst);
                    assert!(reclaim_stats().chunks > 0);
                    busy.store(false, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(5));
                    for i in order().filter(|i| i % 64 == 0) { RhAlloc.dealloc(blocks[i] as *mut u8, layout); }
                }
                over.store(true, Ordering::SeqCst);
            });
            let share = other.join().unwrap();
            // (The end of a scope does not wait for the blocks a thread gives back as it ends.)
            worker.join().unwrap();
            share
        });
        assert!(share < 0.3, "the pool was held for {:.0} % of a reclaim", share * 100.0);
    }

    /// Threads that take, give, quarantine and end, and others that free into
    /// the pool block by block, with reclaims of both kinds meanwhile: no
    /// block is served twice or lost to the pool.
    #[test]
    fn batches_keep_every_block_across_threads_and_reclaims() {
        let _serial = RECLAIM_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let sizes = [16usize, 32, 200, 700];
        let live: std::sync::Arc<std::sync::Mutex<std::collections::HashSet<usize>>> = Default::default();
        let (tx, rx) = std::sync::mpsc::channel::<Vec<(usize, usize)>>();
        let others = {
            let live = live.clone();
            std::thread::spawn(move || unsafe {
                for blocks in rx {
                    for &(p, size) in &blocks {
                        assert_eq!(*(p as *const u64), p as u64 ^ size as u64, "overwritten");
                        assert!(live.lock().unwrap().remove(&p));
                        RhAlloc.dealloc(p as *mut u8, Layout::from_size_align(size, 8).unwrap());
                    }
                }
            })
        };
        let threads: Vec<_> = (0..4usize).map(|t| {
            let (live, tx) = (live.clone(), tx.clone());
            std::thread::spawn(move || unsafe {
                enable_for_this_thread();
                for round in 0..40usize {
                    let mut blocks = Vec::new();
                    for i in 0..1500 {
                        let size = sizes[(i + t + round) % sizes.len()];
                        let p = RhAlloc.alloc(Layout::from_size_align(size, 8).unwrap()) as usize;
                        *(p as *mut u64) = p as u64 ^ size as u64;
                        assert!(live.lock().unwrap().insert(p), "served twice");
                        blocks.push((p, size));
                    }
                    let away = blocks.split_off(1000);
                    quarantine_frees(round % 3 == 0);
                    for (p, size) in blocks {
                        assert_eq!(*(p as *const u64), p as u64 ^ size as u64, "overwritten");
                        assert!(live.lock().unwrap().remove(&p));
                        RhAlloc.dealloc(p as *mut u8, Layout::from_size_align(size, 8).unwrap());
                    }
                    quarantine_frees(false);
                    tx.send(away).unwrap();
                    match (round + t) % 5 {
                        0 => { request_flush(); flush_if_requested(); }
                        1 => { reclaim_in_background(|_, _| ()); }
                        2 => { quarantine_cache(); reclaim_quarantine_in_background(|_, _| ()); }
                        3 => { reclaim_stats(); }
                        _ => {}
                    }
                }
            })
        }).collect();
        drop(tx);
        for t in threads { t.join().unwrap(); }
        others.join().unwrap();
        while background_reclaim_running() { std::thread::sleep(std::time::Duration::from_millis(1)); }
        assert!(live.lock().unwrap().is_empty());
        // Every carved byte is in a list of the pool: all threads have ended.
        let mut free = std::collections::HashMap::<usize, usize>::new();
        for k in 0..NCLASS {
            let all = unsafe { pool_batches(k) }.concat();
            assert_eq!(all.iter().collect::<std::collections::HashSet<_>>().len(), all.len(), "class {k}: listed twice");
            for p in all { *free.entry(p & !(CHUNK - 1)).or_default() += class_size(k); }
        }
        for (base, bytes) in free {
            let slot = find_slot(base).expect("a free block of a chunk that is gone");
            assert_eq!(bytes, USED[slot].load(Ordering::Relaxed), "blocks lost in a chunk");
        }
    }

    /// Threads find free blocks in the pool while a long round walks the
    /// others, and none is lost or given twice.
    #[cfg(not(windows))]
    #[test]
    fn a_round_leaves_blocks_for_the_threads() {
        assert_eq!((return_reserve(14), return_reserve(200), return_reserve(5_000)), (0, 10, 64));
        let _serial = RECLAIM_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        // A class that nothing else in the tests uses this much.
        let (k, n) = (class_of(960), 400usize);
        let mut blocks = vec![[0u64; 120]; n];
        let at = |i: usize, b: &mut Vec<[u64; 120]>| b[i].as_mut_ptr() as *mut u8;
        for cut in [1usize, 2, 5, 40] {
            // Batches of 7 blocks, chained as the pool chains them.
            let mut lists = [0usize; NCLASS];
            for start in (0..n).step_by(7).rev() {
                let end = (start + 7).min(n);
                for i in start..end {
                    let next = if i + 1 < end { at(i + 1, &mut blocks) } else { null_mut() };
                    unsafe { set_next(at(i, &mut blocks), next) };
                }
                unsafe { *(at(start, &mut blocks) as *mut *mut u8).add(1) = lists[k] as *mut u8 };
                lists[k] = at(start, &mut blocks) as usize;
            }
            // (Of a class of its own: the pool's list is put aside meanwhile.)
            let before = POOL.with(|pool| std::mem::take(&mut pool.lists[k]));
            unsafe { bg::keep_reserve(&mut lists, cut) };
            let kept = POOL.with(|pool| std::mem::replace(&mut pool.lists[k], before));
            let mut seen = std::collections::BTreeSet::new();
            let mut count = |chain: usize| { let mut c = 0; unsafe { join_batches(chain as *mut u8, |p| { assert!(seen.insert(p as usize), "given twice"); c += 1; }) }; c };
            let want = (cut * REFILL_BYTES / class_size(k)).min(n);
            assert_eq!((count(kept), count(lists[k])), (want, n - want), "{cut} refills");
            assert_eq!(seen.len(), n);
        }
    }

    #[test]
    fn long_rounds_are_further_apart() {
        assert_eq!(return_wait(14, false), RETURN_MIN_INTERVAL_MS);
        assert_eq!(return_wait(1_000, false), 20_000);
        assert_eq!(return_wait(14, true), RETURN_BACKOFF_MS);
        assert_eq!(return_wait(2_000, true), 40_000);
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
