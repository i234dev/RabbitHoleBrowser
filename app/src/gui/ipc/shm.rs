//! Shared memory buffers for frame pixels and video pictures. See
//! docs/multiprocess.md ("Frames and shared memory").
//!
//! The BROWSER creates and sizes every buffer it reads
//! ([`SharedBuffer::create_for_peer`]), keeps its own read-only mapping and
//! sends the descriptor to the renderer, which maps it read-write
//! ([`SharedBuffer::map_readwrite`]). A renderer therefore never chooses the
//! size of an object the browser reads, and a renderer that keeps writing to a
//! buffer it was told to release only changes its own tab's image.
//!
//! The browser must never fault on its mapping: reading past the end of a
//! shared object after its owner shrank it raises SIGBUS, which would kill the
//! whole browser. The renderer holds a read-write descriptor of the object, so
//! it could try to `ftruncate` it:
//! - Linux: `memfd_create`, sealed (`F_SEAL_SHRINK | F_SEAL_GROW | F_SEAL_SEAL`)
//!   by the browser before the descriptor is sent; `ftruncate` fails with EPERM.
//! - macOS: `shm_open` with a random name, unlinked at once. macOS lets a
//!   POSIX shm object be sized exactly once: every later `ftruncate` (smaller,
//!   larger or equal) fails with EINVAL (measured on macOS 27, see the test
//!   `the_peer_cannot_resize_a_granted_buffer`). The browser sizes it before
//!   sending, so the renderer cannot resize it.
//!
//! [`SharedBuffer::create`] (renderer-style: creator maps read-write, and the
//! creator could still resize the object on macOS) remains for tests and for
//! the old direction; production code does not use it.
//!
//! The memory is shared with a process that is not trusted, so its contents
//! can change at any time while we read them. The `u32` slice accessors hand
//! out a plain slice for convenience (pixels: any bit pattern is valid, and a
//! torn frame is only a visual glitch); nothing may rely on the values being
//! stable or use them for bounds checks, indexing or any decision that has to
//! stay consistent.

// Not wired into the browser yet.
#![allow(dead_code)]

use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::ptr::NonNull;

/// Largest mapping accepted from the other side (512 MiB).
pub const MAX_MAP_LEN: usize = 512 * 1024 * 1024;

pub struct SharedBuffer {
    fd: OwnedFd,
    ptr: NonNull<u8>,
    len: usize,
    writable: bool,
}

// SAFETY: the mapping is owned by this value and unmapped on drop. Moving the
// value to another thread or sharing `&SharedBuffer` only exposes read access
// (`as_slice_u32`) or, through `&mut self`, exclusive write access within this
// process. Concurrent modification by *another process* is possible by design;
// see the module docs for why that is acceptable for pixel data.
unsafe impl Send for SharedBuffer {}
unsafe impl Sync for SharedBuffer {}

impl std::fmt::Debug for SharedBuffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedBuffer").field("len", &self.len).field("writable", &self.writable).finish()
    }
}

fn check_len(len: usize) -> io::Result<()> {
    if len == 0 || len % 4 != 0 || len > MAX_MAP_LEN {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "bad shared buffer length"));
    }
    Ok(())
}

impl SharedBuffer {
    /// Creates an anonymous shared buffer of `len` bytes (a non-zero multiple
    /// of 4, at most [`MAX_MAP_LEN`]), zero filled, mapped read-write.
    pub fn create(len: usize) -> io::Result<SharedBuffer> {
        check_len(len)?;
        let fd = create_object()?;
        // SAFETY: valid fd.
        if unsafe { libc::ftruncate(fd.as_raw_fd(), len as libc::off_t) } != 0 {
            return Err(io::Error::last_os_error());
        }
        seal(&fd)?;
        let ptr = map(fd.as_raw_fd(), len, true)?;
        Ok(SharedBuffer { fd, ptr, len, writable: true })
    }

    /// Creates a buffer for the browser to read and the peer to write: sized
    /// and sealed here (see the module docs), mapped READ-ONLY by us. Send
    /// [`SharedBuffer::fd`] to the peer, which maps it with
    /// [`SharedBuffer::map_readwrite`].
    pub fn create_for_peer(len: usize) -> io::Result<SharedBuffer> {
        check_len(len)?;
        let fd = create_object()?;
        // SAFETY: valid fd.
        if unsafe { libc::ftruncate(fd.as_raw_fd(), len as libc::off_t) } != 0 {
            return Err(io::Error::last_os_error());
        }
        seal(&fd)?;
        let ptr = map(fd.as_raw_fd(), len, false)?;
        Ok(SharedBuffer { fd, ptr, len, writable: false })
    }

    /// Maps a descriptor granted by the browser read-write. Fails if the
    /// object is smaller than `len`.
    pub fn map_readwrite(fd: OwnedFd, len: usize) -> io::Result<SharedBuffer> {
        check_len(len)?;
        // SAFETY: zeroed stat is a valid out-parameter.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: valid fd and pointer.
        if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if st.st_size < 0 || (st.st_size as u64) < len as u64 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "shared buffer smaller than announced"));
        }
        let ptr = map(fd.as_raw_fd(), len, true)?;
        Ok(SharedBuffer { fd, ptr, len, writable: true })
    }

    /// Maps a descriptor received from the peer read-only. Fails if the
    /// object is smaller than `len` (or, on Linux, not sealed against
    /// shrinking).
    pub fn map_readonly(fd: OwnedFd, len: usize) -> io::Result<SharedBuffer> {
        check_len(len)?;
        // SAFETY: zeroed stat is a valid out-parameter.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: valid fd and pointer.
        if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // memfd objects are regular files; macOS POSIX shm objects have a
        // different type, so the type check is Linux-only (the size check
        // below still rejects sockets, pipes and empty objects).
        #[cfg(target_os = "linux")]
        if (st.st_mode as u32 & libc::S_IFMT as u32) != libc::S_IFREG as u32 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "shared buffer is not a regular object"));
        }
        if st.st_size < 0 || (st.st_size as u64) < len as u64 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "shared buffer smaller than announced"));
        }
        #[cfg(target_os = "linux")]
        {
            // SAFETY: valid fd.
            let seals = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GET_SEALS) };
            if seals < 0 || seals & libc::F_SEAL_SHRINK == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "shared buffer is not sealed against shrinking",
                ));
            }
        }
        let ptr = map(fd.as_raw_fd(), len, false)?;
        Ok(SharedBuffer { fd, ptr, len, writable: false })
    }

    /// Creates a buffer for us to write and the peer to read. The peer maps it
    /// with [`SharedBuffer::map_readonly`]; it cannot be shrunk under it.
    pub fn create_for_reader(len: usize) -> io::Result<SharedBuffer> {
        Self::create(len)
    }

    /// Copies the first `to.len()` bytes out; false if there are fewer.
    pub fn copy_out(&self, to: &mut [u8]) -> bool {
        if to.len() > self.len {
            return false;
        }
        // SAFETY: the source range is inside the mapping, `to` is private.
        unsafe { std::ptr::copy_nonoverlapping(self.ptr.as_ptr(), to.as_mut_ptr(), to.len()) };
        true
    }

    /// The descriptor to send to the peer.
    pub fn fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn is_writable(&self) -> bool {
        self.writable
    }

    /// Read access as pixels. See the module docs: the peer may be writing.
    pub fn as_slice_u32(&self) -> &[u32] {
        // SAFETY: the mapping is page aligned (so u32 aligned), `len` bytes
        // long (a multiple of 4) and lives as long as `self`.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr() as *const u32, self.len / 4) }
    }

    /// Read access as bytes (decoded video pictures). Same caveat as
    /// [`SharedBuffer::as_slice_u32`].
    pub fn as_bytes(&self) -> &[u8] {
        // SAFETY: the mapping is `len` bytes long and lives as long as `self`.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr() as *const u8, self.len) }
    }

    /// Copy the words `out` holds from byte `offset` of the mapping into
    /// private memory. False (nothing copied) unless the whole range lies
    /// inside the mapping at a word boundary. The peer may be writing: the
    /// copy can tear, never fault, and nothing read here decides bounds.
    pub fn snapshot_range(&self, offset: usize, out: &mut [u32]) -> bool {
        let Some(end) = out.len().checked_mul(4).and_then(|n| offset.checked_add(n)) else { return false };
        if offset % 4 != 0 || end > self.len {
            return false;
        }
        // SAFETY: the source range is inside the mapping (checked above), the
        // destination is `out`, and the two cannot overlap.
        unsafe { std::ptr::copy_nonoverlapping(self.ptr.as_ptr().add(offset), out.as_mut_ptr().cast::<u8>(), out.len() * 4) };
        true
    }

    /// Write access as bytes. Panics on a read-only mapping.
    pub fn as_mut_bytes(&mut self) -> &mut [u8] {
        assert!(self.writable, "read-only shared buffer");
        // SAFETY: as above; `&mut self` makes this process's access exclusive;
        // the mapping is PROT_WRITE because `writable` is true.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }

    /// Write access as pixels. Panics on a read-only mapping.
    pub fn as_mut_slice_u32(&mut self) -> &mut [u32] {
        assert!(self.writable, "read-only shared buffer");
        // SAFETY: as above; `&mut self` makes this process's access exclusive;
        // the mapping is PROT_WRITE because `writable` is true.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr() as *mut u32, self.len / 4) }
    }
}

impl Drop for SharedBuffer {
    fn drop(&mut self) {
        // SAFETY: ptr/len describe a mapping created by `map` and not yet unmapped.
        unsafe {
            libc::munmap(self.ptr.as_ptr() as *mut libc::c_void, self.len);
        }
    }
}

/// Seals a freshly sized object against resizing (Linux; macOS has no seals
/// but refuses a second `ftruncate`, see the module docs).
fn seal(fd: &OwnedFd) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: valid fd; sealing a memfd we created.
        let seals = libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_SEAL;
        if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_ADD_SEALS, seals) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = fd;
    Ok(())
}

fn map(fd: RawFd, len: usize, write: bool) -> io::Result<NonNull<u8>> {
    let prot = if write { libc::PROT_READ | libc::PROT_WRITE } else { libc::PROT_READ };
    // SAFETY: fd is valid; the kernel picks the address.
    let p = unsafe { libc::mmap(std::ptr::null_mut(), len, prot, libc::MAP_SHARED, fd, 0) };
    if p == libc::MAP_FAILED {
        return Err(io::Error::last_os_error());
    }
    NonNull::new(p as *mut u8).ok_or_else(|| io::Error::new(io::ErrorKind::Other, "mmap returned null"))
}

#[cfg(target_os = "linux")]
fn create_object() -> io::Result<OwnedFd> {
    // SAFETY: NUL-terminated name.
    let fd = unsafe { libc::memfd_create(b"rh-frame\0".as_ptr() as *const libc::c_char, libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fd is a fresh descriptor we own.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

#[cfg(target_os = "macos")]
fn create_object() -> io::Result<OwnedFd> {
    use std::sync::atomic::{AtomicU32, Ordering};
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    // macOS limits shm names to 31 characters including the leading slash.
    for _ in 0..16 {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let name = format!(
            "/rh.{:x}.{:x}.{:x}\0",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed),
            nanos
        );
        debug_assert!(name.len() <= 32);
        // SAFETY: NUL-terminated name.
        let fd = unsafe {
            libc::shm_open(
                name.as_ptr() as *const libc::c_char,
                libc::O_CREAT | libc::O_EXCL | libc::O_RDWR,
                0o600 as libc::c_int,
            )
        };
        if fd < 0 {
            let e = io::Error::last_os_error();
            if e.raw_os_error() == Some(libc::EEXIST) {
                continue;
            }
            return Err(e);
        }
        // SAFETY: fd is a fresh descriptor we own; the name is ours.
        unsafe {
            libc::shm_unlink(name.as_ptr() as *const libc::c_char);
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            return Ok(OwnedFd::from_raw_fd(fd));
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "no free shared memory name"))
}

#[cfg(test)]
mod tests {
    use super::super::transport::Channel;
    use super::*;
    use std::time::Instant;

    #[test]
    fn create_write_read() {
        let mut b = SharedBuffer::create(4096 * 3).unwrap();
        assert_eq!(b.len(), 12288);
        assert!(b.as_slice_u32().iter().all(|&x| x == 0));
        b.as_mut_slice_u32()[5] = 0xdeadbeef;
        assert_eq!(b.as_slice_u32()[5], 0xdeadbeef);
        assert!(SharedBuffer::create(0).is_err());
        assert!(SharedBuffer::create(7).is_err());
        assert!(SharedBuffer::create(MAX_MAP_LEN + 4).is_err());
    }

    #[test]
    fn fd_passing_and_readonly_map() {
        let (a, b) = Channel::pair().unwrap();
        let len = 1 << 20;
        let mut buf = SharedBuffer::create(len).unwrap();
        for (i, px) in buf.as_mut_slice_u32().iter_mut().enumerate() {
            *px = (i as u32).wrapping_mul(2654435761);
        }
        a.send(1, &(len as u64).to_le_bytes(), &[buf.fd()]).unwrap();
        let mut m = b.recv().unwrap().unwrap();
        assert_eq!(m.fds.len(), 1);
        let ro = SharedBuffer::map_readonly(m.fds.pop().unwrap(), len).unwrap();
        assert!(!ro.is_writable());
        for (i, px) in ro.as_slice_u32().iter().enumerate() {
            assert_eq!(*px, (i as u32).wrapping_mul(2654435761));
        }
        // The writer still sees through to the reader.
        buf.as_mut_slice_u32()[0] = 42;
        assert_eq!(ro.as_slice_u32()[0], 42);
    }

    /// The defense of the browser-creates design: a peer holding the
    /// read-write descriptor of a granted buffer cannot resize it (EPERM from
    /// the seals on Linux, EINVAL from macOS's size-once rule), so the
    /// browser's mapping never faults.
    #[test]
    fn the_peer_cannot_resize_a_granted_buffer() {
        let len = 4 * 4096;
        let browser = SharedBuffer::create_for_peer(len).unwrap();
        assert!(!browser.is_writable());
        let peer_fd = browser.fd().try_clone_to_owned().unwrap();
        let mut peer = SharedBuffer::map_readwrite(peer_fd, len).unwrap();
        peer.as_mut_slice_u32()[len / 4 - 1] = 0xabcd;
        for size in [0, 1, 4096, len - 4, len + 4096] {
            // SAFETY: valid fd.
            let r = unsafe { libc::ftruncate(peer.fd().as_raw_fd(), size as libc::off_t) };
            let err = io::Error::last_os_error();
            assert_ne!(r, 0, "ftruncate to {size} must fail");
            #[cfg(target_os = "macos")]
            assert_eq!(err.raw_os_error(), Some(libc::EINVAL));
            #[cfg(target_os = "linux")]
            assert_eq!(err.raw_os_error(), Some(libc::EPERM));
        }
        // SAFETY: zeroed stat is a valid out-parameter.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: valid fd and pointer.
        assert_eq!(unsafe { libc::fstat(browser.fd().as_raw_fd(), &mut st) }, 0);
        assert_eq!(st.st_size as usize, len);
        // The browser's last page is still readable and sees the peer's write.
        assert_eq!(browser.as_slice_u32()[len / 4 - 1], 0xabcd);
        assert!(SharedBuffer::create_for_peer(0).is_err());
        assert!(SharedBuffer::create_for_peer(MAX_MAP_LEN + 4).is_err());
    }

    #[test]
    fn map_readwrite_rejects_short_object() {
        // (macOS rounds the object up to a page of 16 KiB, so ask for far more.)
        let browser = SharedBuffer::create_for_peer(4096).unwrap();
        let fd = browser.fd().try_clone_to_owned().unwrap();
        assert!(SharedBuffer::map_readwrite(fd, 1 << 20).is_err());
    }

    #[test]
    fn map_readonly_rejects_short_object() {
        let buf = SharedBuffer::create(4096).unwrap();
        let dup = buf.fd().try_clone_to_owned().unwrap();
        assert!(SharedBuffer::map_readonly(dup, 1 << 20).is_err());
        let dup = buf.fd().try_clone_to_owned().unwrap();
        assert!(SharedBuffer::map_readonly(dup, MAX_MAP_LEN + 4).is_err());
        let dup = buf.fd().try_clone_to_owned().unwrap();
        let r = SharedBuffer::map_readonly(dup, 4096);
        assert!(r.is_ok(), "{:?}", r.err());
    }

    #[test]
    fn map_readonly_rejects_non_regular_object() {
        let (s, _t) = std::os::unix::net::UnixStream::pair().unwrap();
        assert!(SharedBuffer::map_readonly(OwnedFd::from(s), 4096).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn map_readonly_rejects_unsealed_object() {
        // SAFETY: plain memfd without sealing, then wrapped in an OwnedFd.
        let raw = unsafe { libc::memfd_create(b"rh-test\0".as_ptr() as *const libc::c_char, libc::MFD_CLOEXEC) };
        assert!(raw >= 0);
        // SAFETY: fresh descriptor.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        assert_eq!(unsafe { libc::ftruncate(fd.as_raw_fd(), 4096) }, 0);
        assert!(SharedBuffer::map_readonly(fd, 4096).is_err());
    }

    /// Prints numbers only: 100 x 8 MB through the socket versus a reused
    /// shared buffer plus a small message. Run with `--nocapture`.
    #[test]
    fn timing_socket_vs_shm() {
        const N: usize = 100;
        const LEN: usize = 8_000_000;
        let src: Vec<u8> = (0..LEN).map(|i| i as u8).collect();

        let (a, b) = Channel::pair().unwrap();
        let t0 = Instant::now();
        let h = std::thread::spawn(move || {
            let mut sum = 0u64;
            for _ in 0..N {
                let m = b.recv().unwrap().unwrap();
                sum += m.payload[LEN - 1] as u64;
            }
            sum
        });
        for _ in 0..N {
            a.send(1, &src, &[]).unwrap();
        }
        h.join().unwrap();
        let sock = t0.elapsed();

        let (a, b) = Channel::pair().unwrap();
        let mut buf = SharedBuffer::create(LEN).unwrap();
        a.send(0, &[], &[buf.fd()]).unwrap();
        let mut m = b.recv().unwrap().unwrap();
        let ro = SharedBuffer::map_readonly(m.fds.pop().unwrap(), LEN).unwrap();
        let t0 = Instant::now();
        let h = std::thread::spawn(move || {
            let mut sum = 0u64;
            for _ in 0..N {
                let m = b.recv().unwrap().unwrap();
                sum += ro.as_slice_u32()[LEN / 4 - 1] as u64 + m.payload[0] as u64;
                b.send(2, &[0], &[]).unwrap(); // release
            }
            sum
        });
        // SAFETY-free byte view of the writer's buffer for a memcpy-style paint.
        let paint: Vec<u32> = (0..LEN / 4).map(|i| i as u32).collect();
        for _ in 0..N {
            buf.as_mut_slice_u32().copy_from_slice(&paint);
            a.send(1, &[1, 2, 3, 4], &[]).unwrap();
            a.recv().unwrap().unwrap();
        }
        h.join().unwrap();
        let shm = t0.elapsed();
        let mb = (N * LEN) as f64 / 1e6;
        println!(
            "TIMING socket: {:?} ({:.0} MB/s); shm (write each frame + small msg + release round trip): {:?} ({:.0} MB/s); {} x {} bytes",
            sock,
            mb / sock.as_secs_f64(),
            shm,
            mb / shm.as_secs_f64(),
            N,
            LEN
        );
    }
}
