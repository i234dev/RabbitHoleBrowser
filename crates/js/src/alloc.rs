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

fn register(base: usize) {
    let mut i = slot_of(base);
    loop {
        match CHUNKS[i].compare_exchange(0, base, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => {
                NCHUNKS.fetch_add(1, Ordering::Relaxed);
                return;
            }
            Err(_) => i = (i + 1) & ((1 << TABLE_BITS) - 1),
        }
    }
}

/// Free blocks shared by all threads: per class, a list linked through
/// the blocks' first word, plus the chunk being carved.
struct Pool {
    lists: [usize; NCLASS],
    carve: usize,
    carve_end: usize,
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
        lists: [0; NCLASS], carve: 0, carve_end: 0,
        #[cfg(windows)]
        arena: Arena { next: 0, end: 0 },
    }),
};

struct Cache {
    enabled: bool,
    lists: [*mut u8; NCLASS],
    /// Bytes allocated minus bytes freed by this thread while enabled
    /// (see [`thread_bytes_in_use`]).
    net: isize,
}

thread_local! {
    static CACHE: UnsafeCell<Cache> = const { UnsafeCell::new(Cache { enabled: false, lists: [null_mut(); NCLASS], net: 0 }) };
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
    let _ = CACHE.try_with(|c| {
        // SAFETY: the cache is only touched by its own thread.
        let c = unsafe { &mut *c.get() };
        if c.enabled {
            c.net += delta;
        }
    });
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
            // Registration is insert-only, serialized here by the pool lock.
            // Check capacity before committing memory that cannot be released.
            if NCHUNKS.load(Ordering::Relaxed) >= (1 << TABLE_BITS) / 2 { break; }
            #[cfg(windows)]
            let chunk = pool.arena.chunk();
            #[cfg(not(windows))]
            let chunk = System.alloc(Layout::from_size_align_unchecked(CHUNK, CHUNK));
            if chunk.is_null() { break; }
            register(chunk as usize);
            pool.carve = chunk as usize;
            pool.carve_end = chunk as usize + CHUNK;
        }
        let b = pool.carve as *mut u8;
        pool.carve += size;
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
                set_next(p, c.lists[k]);
                c.lists[k] = p;
                c.net -= layout.size() as isize;
                true
            });
            if done != Ok(true) {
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
