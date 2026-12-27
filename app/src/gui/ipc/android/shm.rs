//! Android API 26+: the browser sizes and maps an ASharedMemory object
//! before sending its fd. No mapping provided by the renderer is accepted.
//! Only private snapshots, never a borrow of untrusted memory, reach the UI.

use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

#[link(name = "android")]
extern "C" {
    fn ASharedMemory_create(name: *const libc::c_char, size: usize) -> libc::c_int;
    fn ASharedMemory_getSize(fd: libc::c_int) -> usize;
    fn ASharedMemory_setProt(fd: libc::c_int, prot: libc::c_int) -> libc::c_int;
}

const RW: i32 = libc::PROT_READ | libc::PROT_WRITE;

fn check_size(bytes: usize) -> io::Result<()> {
    if bytes == 0 || bytes % 4 != 0 || bytes > 48 << 20 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid image size"));
    }
    Ok(())
}

#[derive(Debug)]
pub struct SharedBuffer {
    fd: OwnedFd,
    addr: NonNull<u32>,
    bytes: usize,
    writable: bool,
    slot: OnceLock<Arc<Slot>>,
}

// SAFETY: the owner keeps the mapping alive. Mutable access requires &mut
// and is confined to the renderer. The browser only copies raw words out.
unsafe impl Send for SharedBuffer {}
unsafe impl Sync for SharedBuffer {}

impl SharedBuffer {
    pub fn create_for_peer(bytes: usize) -> io::Result<Self> {
        check_size(bytes)?;
        // SAFETY: constant C string and a checked nonzero size.
        let raw = unsafe { ASharedMemory_create(c"rh-pixels".as_ptr(), bytes) };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: ownership of a newly created descriptor.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        // SAFETY: the browser still has the only handle. Exclude executable mappings.
        if unsafe { ASharedMemory_setProt(raw, RW) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let buf = Self::map(fd, bytes, false)?;
        buf.require_fixed_size()?;
        Ok(buf)
    }

    /// Creates a buffer for us to write and the peer only to read
    /// ([`SharedBuffer::map_readonly`]).
    pub fn create_for_reader(bytes: usize) -> io::Result<Self> {
        check_size(bytes)?;
        // SAFETY: constant C string and a checked nonzero size.
        let raw = unsafe { ASharedMemory_create(c"rh-pixels".as_ptr(), bytes) };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: ownership of a newly created descriptor.
        let buf = Self::map(unsafe { OwnedFd::from_raw_fd(raw) }, bytes, true)?;
        buf.require_fixed_size()?;
        // Our mapping stays writable; every later one can only read.
        // SAFETY: buf owns raw.
        if unsafe { ASharedMemory_setProt(raw, libc::PROT_READ) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(buf)
    }

    /// Maps a descriptor made by the peer with `create_for_reader`. One that
    /// could be shrunk while we read it is refused.
    pub fn map_readonly(fd: OwnedFd, bytes: usize) -> io::Result<Self> {
        let buf = Self::map(fd, bytes, false)?;
        buf.require_fixed_size()?;
        Ok(buf)
    }

    /// An ashmem driver's size is fixed after the first mapping. On a memfd
    /// backend require kernel size seals.
    fn require_fixed_size(&self) -> io::Result<()> {
        let raw = self.fd.as_raw_fd();
        // SAFETY: self owns raw and stat is a valid out parameter.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(raw, &mut st) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let stable = match st.st_mode & libc::S_IFMT {
            libc::S_IFCHR => true,
            libc::S_IFREG => {
                let required = libc::F_SEAL_SHRINK | libc::F_SEAL_GROW;
                // SAFETY: F_GET_SEALS takes no extra argument.
                let seals = unsafe { libc::fcntl(raw, libc::F_GET_SEALS) };
                seals >= 0 && seals & required == required
            }
            _ => false,
        };
        if !stable {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "resizable shared memory"));
        }
        Ok(())
    }

    pub fn is_writable(&self) -> bool {
        self.writable
    }

    /// Copies the first `to.len()` bytes out; false if there are fewer.
    pub fn copy_out(&self, to: &mut [u8]) -> bool {
        if to.len() > self.bytes {
            return false;
        }
        // SAFETY: the source range is inside the mapping, `to` is private.
        unsafe { std::ptr::copy_nonoverlapping(self.addr.as_ptr().cast::<u8>(), to.as_mut_ptr(), to.len()) };
        true
    }

    pub fn map_readwrite(fd: OwnedFd, bytes: usize) -> io::Result<Self> {
        Self::map(fd, bytes, true)
    }

    fn map(fd: OwnedFd, bytes: usize, writable: bool) -> io::Result<Self> {
        check_size(bytes)?;
        // SAFETY: the live descriptor must refer to the granted image.
        if unsafe { ASharedMemory_getSize(fd.as_raw_fd()) } != bytes {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "image grant size mismatch"));
        }
        let prot = if writable { RW } else { libc::PROT_READ };
        // SAFETY: map exactly the length verified above, at a kernel-selected address.
        let p = unsafe { libc::mmap(std::ptr::null_mut(), bytes, prot, libc::MAP_SHARED, fd.as_raw_fd(), 0) };
        if p == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let Some(addr) = NonNull::new(p.cast()) else {
            // SAFETY: release an unusable mapping at zero.
            unsafe { libc::munmap(p, bytes) };
            return Err(io::Error::other("null mapping"));
        };
        Ok(Self { fd, addr, bytes, writable, slot: OnceLock::new() })
    }

    pub fn len(&self) -> usize {
        self.bytes
    }
    pub fn fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }

    pub fn as_mut_slice_u32(&mut self) -> &mut [u32] {
        assert!(self.writable);
        // SAFETY: Only the renderer writes. The page-aligned mapping holds whole words.
        unsafe { std::slice::from_raw_parts_mut(self.addr.as_ptr(), self.bytes / 4) }
    }

    pub fn as_mut_bytes(&mut self) -> &mut [u8] {
        assert!(self.writable);
        // SAFETY: same exclusive writable mapping.
        unsafe { std::slice::from_raw_parts_mut(self.addr.as_ptr().cast(), self.bytes) }
    }

    /// Copy the words `out` holds from byte `offset` of the mapping into
    /// private memory (one tile of a tile grant). False (nothing copied)
    /// unless the whole range lies inside the browser's read-only mapping
    /// at a word boundary. The renderer may be writing: the copy can tear
    /// but cannot fault (the object cannot shrink) and nothing read here
    /// decides bounds.
    pub fn snapshot_range(&self, offset: usize, out: &mut [u32]) -> bool {
        if self.writable {
            return false;
        }
        let Some(end) = out.len().checked_mul(4).and_then(|n| offset.checked_add(n)) else { return false };
        if offset % 4 != 0 || end > self.bytes {
            return false;
        }
        // SAFETY: the source range is inside the mapping (checked above), the
        // destination is `out`, and the two cannot overlap.
        unsafe { std::ptr::copy_nonoverlapping(self.addr.as_ptr().cast::<u8>().add(offset), out.as_mut_ptr().cast::<u8>(), out.len() * 4) };
        true
    }

    pub fn snapshot(&self, bytes: usize, budget: &SnapshotBudget) -> Option<Snapshot> {
        if self.writable || bytes > self.bytes || check_size(bytes).is_err() {
            return None;
        }
        if self.slot.get().is_none() {
            self.slot.set(budget.reserve(self.bytes)?).ok()?;
        }
        let slot = self.slot.get()?;
        if !Arc::ptr_eq(&slot.used, &budget.used) {
            return None;
        }
        let mut pixels = slot.pixels.lock().ok()?.take()?;
        // SAFETY: both ranges are valid for bytes, disjoint, and the source
        // cannot shrink. The external producer may tear pixels but cannot
        // affect bounds or change the browser's copy after this call.
        unsafe {
            libc::memcpy(pixels.as_mut_ptr().cast(), self.addr.as_ptr().cast(), bytes);
            pixels.set_len(bytes / 4);
        }
        Some(Snapshot { slot: slot.clone(), pixels })
    }
}

impl Drop for SharedBuffer {
    fn drop(&mut self) {
        // SAFETY: the original range, once, after its last use.
        unsafe { libc::munmap(self.addr.as_ptr().cast(), self.bytes) };
    }
}

pub struct SnapshotBudget {
    used: Arc<AtomicUsize>,
    limit: usize,
}

impl SnapshotBudget {
    pub fn new(limit: usize) -> Self {
        Self { used: Arc::new(AtomicUsize::new(0)), limit }
    }

    /// The byte counter and its limit, for other holders of browser-side
    /// copies of renderer pixels (tiles) to count against the same total.
    pub fn shared(&self) -> (Arc<AtomicUsize>, usize) {
        (self.used.clone(), self.limit)
    }

    fn reserve(&self, bytes: usize) -> Option<Arc<Slot>> {
        self.used
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(bytes).filter(|sum| *sum <= self.limit))
            .ok()?;
        let mut slot = Slot { used: self.used.clone(), bytes, pixels: Mutex::new(Some(Vec::new())) };
        slot.pixels.get_mut().ok()?.as_mut()?.try_reserve_exact(bytes / 4).ok()?;
        Some(Arc::new(slot))
    }
}

// One reusable private image per grant. A second presentation before the
// first lease is returned fails, even if the buffer id is still valid.
#[derive(Debug)]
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

pub struct Snapshot {
    pixels: Vec<u32>,
    slot: Arc<Slot>,
}

impl Snapshot {
    pub fn as_slice_u32(&self) -> &[u32] {
        &self.pixels
    }
    pub fn as_bytes(&self) -> &[u8] {
        // SAFETY: initialized private words contain no padding.
        unsafe { std::slice::from_raw_parts(self.pixels.as_ptr().cast(), self.pixels.len() * 4) }
    }
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        if let Ok(mut free) = self.slot.pixels.lock() {
            *free = Some(std::mem::take(&mut self.pixels));
        }
    }
}
