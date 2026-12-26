//! Counts the heap allocations of the current thread, for tests that pin
//! "no allocation per call" behaviour.
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

/// Counts the heap allocations made by the current thread.
pub struct Counting;
thread_local! {
    static COUNT: Cell<usize> = const { Cell::new(0) };
    static BYTES: Cell<usize> = const { Cell::new(0) };
}
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let _ = COUNT.try_with(|c| c.set(c.get() + 1));
        let _ = BYTES.try_with(|c| c.set(c.get() + l.size()));
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        let _ = COUNT.try_with(|c| c.set(c.get() + 1));
        let _ = BYTES.try_with(|c| c.set(c.get() + n));
        unsafe { System.realloc(p, l, n) }
    }
}
pub fn count() -> usize {
    COUNT.with(|c| c.get())
}
/// Bytes asked for by the current thread so far.
pub fn bytes() -> usize {
    BYTES.with(|c| c.get())
}

#[global_allocator]
static COUNTING: Counting = Counting;
