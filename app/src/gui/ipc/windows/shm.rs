//! Browser-created frame and video sections. Only the browser sends handles.
//! Each grant uses an unnamed paging-file section, sized once by the browser.
//! The renderer can map pixels without permission to extend the section,
//! execute code, or change the security descriptor.
//!
//! The renderer can keep writing after presenting a frame. The browser never
//! exposes a Rust slice over its view. It takes one private snapshot per lease
//! using the validated length, so even a torn image is stable for its users.

use std::io;
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut, NonNull};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use windows_sys::Win32::Foundation::{DuplicateHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, UnmapViewOfFile, FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
    SECTION_MAP_READ, SECTION_MAP_WRITE,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

pub const MAX_MAP_LEN: usize = 512 * 1024 * 1024;

fn check_len(len: usize) -> io::Result<()> {
    if len == 0 || len % 4 != 0 || len > MAX_MAP_LEN {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "bad shared buffer length"));
    }
    Ok(())
}

fn create_section(len: usize) -> io::Result<OwnedHandle> {
    check_len(len)?;
    // SAFETY: checked, non-zero size fits in a DWORD. No name or inheritance.
    let raw = unsafe { CreateFileMappingW(INVALID_HANDLE_VALUE, null(), PAGE_READWRITE, 0, len as u32, null()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fresh section handle, closed here after reducing access.
    let section = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut reduced = null_mut();
    // SAFETY: both processes are this one. The source remains open throughout.
    let ok = unsafe {
        let process = GetCurrentProcess();
        DuplicateHandle(process, section.as_raw_handle(), process, &mut reduced, SECTION_MAP_READ | SECTION_MAP_WRITE, 0, 0)
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: DuplicateHandle succeeded and returned a new local handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(reduced) })
}

#[derive(Clone, Debug)]
pub struct SnapshotBudget {
    used: Arc<AtomicUsize>,
    limit: usize,
}

impl SnapshotBudget {
    pub fn new(limit: usize) -> Self {
        Self { used: Arc::new(AtomicUsize::new(0)), limit }
    }

    fn reserve(&self, bytes: usize) -> Option<Arc<Slot>> {
        self.used.try_update(Ordering::Relaxed, Ordering::Relaxed, |used| used.checked_add(bytes).filter(|sum| *sum <= self.limit)).ok()?;
        let mut slot = Slot { used: self.used.clone(), bytes, pixels: Mutex::new(Some(Vec::new())) };
        slot.pixels.get_mut().ok()?.as_mut()?.try_reserve_exact(bytes / 4).ok()?;
        Some(Arc::new(slot))
    }
}

// One reusable allocation per grant. Its charge outlives both the mapped
// section and the last snapshot, regardless of which one is dropped first.
struct Slot {
    used: Arc<AtomicUsize>,
    bytes: usize,
    pixels: Mutex<Option<Vec<u32>>>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.used.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

pub struct SharedBuffer {
    section: OwnedHandle,
    ptr: NonNull<u32>,
    len: usize,
    writable: bool,
    slot: OnceLock<Arc<Slot>>,
}

// SAFETY: the mapping belongs to this value until drop. In the renderer,
// writing requires &mut self. In the browser, only snapshot() reads the
// external mapping and no reference to mapped bytes escapes.
unsafe impl Send for SharedBuffer {}
unsafe impl Sync for SharedBuffer {}

impl std::fmt::Debug for SharedBuffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedBuffer").field("len", &self.len).field("writable", &self.writable).finish()
    }
}

impl SharedBuffer {
    #[cfg(test)]
    pub fn create(len: usize) -> io::Result<Self> {
        Self::map_readwrite(create_section(len)?, len)
    }

    /// Browser side. Keep a read-only view and send a duplicate of fd().
    pub fn create_for_peer(len: usize) -> io::Result<Self> {
        Self::map(create_section(len)?, len, false)
    }

    /// Renderer side. The browser is the sole source of section handles.
    pub fn map_readwrite(section: OwnedHandle, len: usize) -> io::Result<Self> {
        Self::map(section, len, true)
    }

    fn map(section: OwnedHandle, len: usize, writable: bool) -> io::Result<Self> {
        check_len(len)?;
        let access = if writable { FILE_MAP_WRITE } else { FILE_MAP_READ };
        // SAFETY: map exactly the requested byte range. Windows rejects a
        // range beyond the section and chooses a page-aligned address.
        let view = unsafe { MapViewOfFile(section.as_raw_handle(), access, 0, 0, len) };
        let ptr = NonNull::new(view.Value.cast::<u32>()).ok_or_else(io::Error::last_os_error)?;
        Ok(Self { section, ptr, len, writable, slot: OnceLock::new() })
    }

    pub fn fd(&self) -> BorrowedHandle<'_> {
        self.section.as_handle()
    }

    pub fn len(&self) -> usize {
        self.len
    }

    /// The peer may overwrite words while we copy. These externally mutable
    /// pixels carry no synchronization or control data. Metadata and bounds
    /// come from the separate IPC message and browser's own grant.
    pub fn snapshot(&self, bytes: usize, budget: &SnapshotBudget) -> Option<Snapshot> {
        if self.writable || bytes > self.len || check_len(bytes).is_err() {
            return None;
        }
        if self.slot.get().is_none() {
            self.slot.set(budget.reserve(self.len)?).ok()?;
        }
        let slot = self.slot.get()?;
        if !Arc::ptr_eq(&slot.used, &budget.used) {
            return None;
        }
        let mut pixels = slot.pixels.lock().ok()?.take()?;
        pixels.clear();
        for i in 0..bytes / 4 {
            // SAFETY: the read-only view stays mapped and aligned, the
            // paging-file section starts zeroed, and every bit pattern is a
            // valid pixel. No Rust reference to external memory is created.
            let pixel = unsafe { self.ptr.as_ptr().add(i).read_volatile() };
            pixels.push(pixel);
        }
        Some(Snapshot { pixels, slot: slot.clone() })
    }

    pub fn as_mut_bytes(&mut self) -> &mut [u8] {
        assert!(self.writable, "read-only shared buffer");
        // SAFETY: this is the renderer's exclusive writable view for len bytes.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr().cast::<u8>(), self.len) }
    }

    pub fn as_mut_slice_u32(&mut self) -> &mut [u32] {
        assert!(self.writable, "read-only shared buffer");
        // SAFETY: page-aligned writable view, checked multiple of four bytes.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len / 4) }
    }
}

impl Drop for SharedBuffer {
    fn drop(&mut self) {
        // SAFETY: this is the original view base, unmapped exactly once.
        unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.ptr.as_ptr().cast() }) };
    }
}

pub struct Snapshot {
    pixels: Vec<u32>,
    slot: Arc<Slot>,
}

impl Snapshot {
    pub fn len(&self) -> usize {
        self.pixels.len() * 4
    }

    pub fn as_slice_u32(&self) -> &[u32] {
        &self.pixels
    }

    pub fn as_bytes(&self) -> &[u8] {
        // SAFETY: private initialized u32 values contain no padding.
        unsafe { std::slice::from_raw_parts(self.pixels.as_ptr().cast::<u8>(), self.len()) }
    }
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        if let Ok(mut slot) = self.slot.pixels.lock() {
            *slot = Some(std::mem::take(&mut self.pixels));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::{GetHandleInformation, HANDLE_FLAG_INHERIT};
    use windows_sys::Win32::System::Memory::FILE_MAP_EXECUTE;

    #[test]
    fn one_stable_snapshot_per_grant() {
        let budget = SnapshotBudget::new(4096);
        let browser = SharedBuffer::create_for_peer(4096).unwrap();
        let duplicate = browser.fd().try_clone_to_owned().unwrap();
        let mut peer = SharedBuffer::map_readwrite(duplicate, browser.len()).unwrap();
        assert!(peer.as_mut_slice_u32().iter().all(|&pixel| pixel == 0));
        peer.as_mut_slice_u32()[1023] = 0xff00ff00;
        let first = browser.snapshot(4096, &budget).unwrap();
        peer.as_mut_bytes().fill(42);
        assert!(browser.snapshot(4, &budget).is_none());
        assert_eq!(first.as_slice_u32()[1023], 0xff00ff00);
        drop(first);
        let next = browser.snapshot(12, &budget).unwrap();
        drop(browser);
        assert_eq!(next.as_bytes(), &[42; 12]);
    }

    #[test]
    fn grants_and_live_images_retain_budget() {
        let budget = SnapshotBudget::new(4096);
        let browser = SharedBuffer::create_for_peer(4096).unwrap();
        let other = SharedBuffer::create_for_peer(4).unwrap();
        let image = browser.snapshot(4, &budget).unwrap();
        assert!(other.snapshot(4, &budget).is_none());
        drop(image);
        assert!(other.snapshot(4, &budget).is_none());
        let next = browser.snapshot(8, &budget).unwrap();
        drop(browser);
        assert!(other.snapshot(4, &budget).is_none());
        drop(next);
        assert!(other.snapshot(4, &budget).is_some());
        drop(other);
        assert_eq!(budget.used.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn bounds_checked_before_allocation_and_copy() {
        let browser = SharedBuffer::create_for_peer(4096).unwrap();
        let budget = SnapshotBudget::new(4096);
        for bytes in [0, 3, MAX_MAP_LEN + 4, usize::MAX] {
            assert!(SharedBuffer::create_for_peer(bytes).is_err());
            assert!(browser.snapshot(bytes, &budget).is_none());
        }
        assert!(browser.snapshot(4100, &budget).is_none());
        let duplicate = browser.fd().try_clone_to_owned().unwrap();
        assert!(SharedBuffer::map_readwrite(duplicate, 1024 * 1024).is_err());
        assert_eq!(budget.used.load(Ordering::Relaxed), 0);
        assert!(browser.snapshot(4096, &budget).is_some());
    }

    #[test]
    fn unrelated_handle_cannot_be_mapped_as_pixels() {
        use windows_sys::Win32::System::Threading::CreateEventW;
        // SAFETY: unnamed event with default security and no inheritance.
        let raw = unsafe { CreateEventW(null(), 0, 0, null()) };
        assert!(!raw.is_null());
        // SAFETY: fresh event handle, closed even on mapping failure.
        let event = unsafe { OwnedHandle::from_raw_handle(raw) };
        assert!(SharedBuffer::map_readwrite(event, 4096).is_err());
    }

    #[test]
    fn section_is_non_inheritable_and_non_executable() {
        let browser = SharedBuffer::create_for_peer(4096).unwrap();
        let raw = browser.fd().as_raw_handle();
        let mut flags = 0;
        // SAFETY: the section is live and flags is writable.
        assert_ne!(unsafe { GetHandleInformation(raw, &mut flags) }, 0);
        assert_eq!(flags & HANDLE_FLAG_INHERIT, 0);
        // SAFETY: request a view but never execute any of its contents.
        let view = unsafe { MapViewOfFile(raw, FILE_MAP_READ | FILE_MAP_EXECUTE, 0, 0, 4096) };
        if !view.Value.is_null() {
            // SAFETY: clean up the unexpected mapping.
            unsafe { UnmapViewOfFile(view) };
            panic!("executable pixel view");
        }
    }

    #[test]
    #[should_panic(expected = "read-only shared buffer")]
    fn browser_cannot_write() {
        SharedBuffer::create_for_peer(4).unwrap().as_mut_bytes()[0] = 1;
    }
}
