//! The blocks that do not come from the chunks: the system allocator's, but on
//! macOS the largest are mapped one by one. Its allocator keeps such a block
//! when it is freed (a dozen of 16 MB were still in the footprint of an idle
//! page) and `malloc_zone_pressure_relief` does not return them.

use std::alloc::{GlobalAlloc, Layout, System};

#[cfg(target_os = "macos")]
mod map {
    use std::alloc::Layout;
    use std::ffi::c_void;

    /// From here on a block is a mapping of its own.
    const MIN: usize = 8 << 20;
    /// The smallest page of the system: a mapping starts at a multiple of it.
    const PAGE: usize = 4096;

    const PROT_READ_WRITE: i32 = 1 | 2;
    const MAP_PRIVATE_ANON: i32 = 0x2 | 0x1000;

    extern "C" {
        fn mmap(at: *mut c_void, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut c_void;
        fn munmap(at: *mut c_void, len: usize) -> i32;
    }

    /// Told by the layout alone, so that whoever frees the block knows.
    #[inline]
    pub fn is(size: usize, align: usize) -> bool {
        size >= MIN && align <= PAGE
    }

    /// Zeroed; null if there is no room.
    pub fn alloc(layout: Layout) -> *mut u8 {
        // SAFETY: a new private mapping, wherever the system puts it.
        let p = unsafe { mmap(std::ptr::null_mut(), layout.size(), PROT_READ_WRITE, MAP_PRIVATE_ANON, -1, 0) };
        if p as isize == -1 { std::ptr::null_mut() } else { p as *mut u8 }
    }

    /// # Safety
    /// `p` is from [`alloc`] with the same size.
    pub unsafe fn free(p: *mut u8, size: usize) {
        // SAFETY: the whole mapping, which nothing uses any more.
        unsafe { munmap(p as *mut c_void, size) };
    }
}

/// # Safety
/// As `GlobalAlloc::alloc`.
#[inline]
pub unsafe fn alloc(layout: Layout) -> *mut u8 {
    #[cfg(target_os = "macos")]
    if map::is(layout.size(), layout.align()) {
        return map::alloc(layout);
    }
    unsafe { System.alloc(layout) }
}

/// # Safety
/// As `GlobalAlloc::alloc_zeroed`.
#[inline]
pub unsafe fn alloc_zeroed(layout: Layout) -> *mut u8 {
    #[cfg(target_os = "macos")]
    if map::is(layout.size(), layout.align()) {
        return map::alloc(layout);
    }
    unsafe { System.alloc_zeroed(layout) }
}

/// # Safety
/// As `GlobalAlloc::dealloc`, for a block of this module.
#[inline]
pub unsafe fn dealloc(p: *mut u8, layout: Layout) {
    #[cfg(target_os = "macos")]
    if map::is(layout.size(), layout.align()) {
        return unsafe { map::free(p, layout.size()) };
    }
    unsafe { System.dealloc(p, layout) }
}

/// # Safety
/// As `GlobalAlloc::realloc`, for a block of this module.
#[inline]
pub unsafe fn realloc(p: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
    #[cfg(target_os = "macos")]
    if map::is(layout.size(), layout.align()) || map::is(new_size, layout.align()) {
        // SAFETY: the caller's: `new_size` is not zero and fits a layout.
        unsafe {
            let q = alloc(Layout::from_size_align_unchecked(new_size, layout.align()));
            if !q.is_null() {
                std::ptr::copy_nonoverlapping(p, q, layout.size().min(new_size));
                dealloc(p, layout);
            }
            return q;
        }
    }
    unsafe { System.realloc(p, layout, new_size) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sizes on both sides of the limit for blocks of their own, and blocks that cross it.
    #[test]
    fn blocks_of_every_size_keep_what_they_hold() {
        let sizes = [2 << 10, 1 << 20, (8 << 20) - 1, 8 << 20, (8 << 20) + 1, 40 << 20];
        for from in sizes {
            for to in sizes {
                let layout = Layout::from_size_align(from, 16).unwrap();
                // SAFETY: each block is used within its size and freed with its layout.
                unsafe {
                    let p = alloc_zeroed(layout);
                    assert!(!p.is_null() && p as usize % 16 == 0);
                    assert!((0..from).step_by(511).all(|i| *p.add(i) == 0) && *p.add(from - 1) == 0);
                    (0..from).step_by(511).for_each(|i| *p.add(i) = (i % 251) as u8);
                    let q = realloc(p, layout, to);
                    assert!(!q.is_null());
                    assert!((0..from.min(to)).step_by(511).all(|i| *q.add(i) == (i % 251) as u8));
                    *q.add(to - 1) = 1;
                    dealloc(q, Layout::from_size_align(to, 16).unwrap());
                }
            }
        }
    }
}
