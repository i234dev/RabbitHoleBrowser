//! SFNT bytes of a face: a heap buffer (web and bundled fonts) or, on unix, a
//! read-only private file mapping of a system font file. Mapped pages are
//! clean and file-backed: the kernel reclaims them under pressure and
//! shares them between processes, unlike a heap copy of the file.

use std::sync::Arc;

#[cfg(unix)]
pub(crate) struct Mapping {
    ptr: *const u8,
    len: usize,
}

// SAFETY: the mapping is read-only and never mutated or remapped.
#[cfg(unix)]
unsafe impl Send for Mapping {}
#[cfg(unix)]
unsafe impl Sync for Mapping {}

#[cfg(unix)]
impl Mapping {
    /// Map the first `len` bytes of `file` read-only (PROT_READ, MAP_PRIVATE).
    pub(crate) fn new(file: &std::fs::File, len: usize) -> Option<Mapping> {
        use std::os::unix::io::AsRawFd;
        if len == 0 {
            return None;
        }
        // SAFETY: a fresh private read-only mapping of an open descriptor.
        let p = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_PRIVATE, file.as_raw_fd(), 0) };
        if p == libc::MAP_FAILED {
            return None;
        }
        Some(Mapping { ptr: p as *const u8, len })
    }
}

#[cfg(unix)]
impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: unmaps exactly what `new` mapped.
        unsafe { libc::munmap(self.ptr as *mut libc::c_void, self.len) };
    }
}

#[derive(Clone)]
enum Data {
    Heap(Arc<Vec<u8>>),
    #[cfg(unix)]
    Mapped(Arc<Mapping>),
}

/// The bytes of a font file (or of one extracted face) and the index of the
/// face to parse in them (non-zero only for a face of a mapped collection).
#[derive(Clone)]
pub(crate) struct FaceBytes {
    data: Data,
    pub index: u32,
}

impl FaceBytes {
    pub(crate) fn heap(data: Arc<Vec<u8>>) -> FaceBytes {
        FaceBytes { data: Data::Heap(data), index: 0 }
    }

    #[cfg(unix)]
    pub(crate) fn mapped(map: Arc<Mapping>, index: u32) -> FaceBytes {
        FaceBytes { data: Data::Mapped(map), index }
    }

    pub(crate) fn as_slice(&self) -> &[u8] {
        match &self.data {
            Data::Heap(v) => v.as_slice(),
            #[cfg(unix)]
            // SAFETY: valid for `len` bytes until the mapping is dropped.
            Data::Mapped(m) => unsafe { std::slice::from_raw_parts(m.ptr, m.len) },
        }
    }

    /// `(is mapped, identity of the underlying buffer, length)`.
    pub(crate) fn identity(&self) -> (bool, usize, usize) {
        match &self.data {
            Data::Heap(v) => (false, Arc::as_ptr(v) as usize, v.len()),
            #[cfg(unix)]
            Data::Mapped(m) => (true, m.ptr as usize, m.len),
        }
    }
}

impl std::ops::Deref for FaceBytes {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        self.as_slice()
    }
}
