//! The browser's half of system fonts for sandboxed renderers (see
//! docs/multiprocess.md, "Warm-up"). The browser scans the font directories
//! once, keeps the catalog (every face with the index of its file) and sends
//! it to each renderer right after `Hello` as `ToRenderer::FontCatalog`
//! without any path. A renderer asks for a file's descriptor with
//! `ToBrowser::FontOpen { file }`; the index is checked against the catalog
//! here, so a renderer can only obtain the font files the browser listed,
//! read-only, and never names a path.

use std::collections::HashMap;
use super::OwnedFd;
use std::path::PathBuf;
use std::sync::OnceLock;

use super::protocol::{FontFace, ToRenderer};
use super::wire::to_bytes;

/// Largest font file handed out (the same bound the renderer reads).
const MAX_FONT_FILE: u64 = 512 * 1024 * 1024;
/// Most faces sent to a renderer.
const MAX_FACES: usize = 1 << 17;

struct Catalog {
    /// File `i` of the catalog.
    paths: Vec<PathBuf>,
    /// The `FontCatalog` message, encoded once for every renderer.
    message: Vec<u8>,
}

fn catalog() -> &'static Catalog {
    static CATALOG: OnceLock<Catalog> = OnceLock::new();
    CATALOG.get_or_init(|| {
        let scan = rabbithole_engine::gfx::font_ext::sysfonts::scan_system_fonts();
        let mut paths: Vec<PathBuf> = Vec::new();
        let mut by_path: HashMap<PathBuf, u32> = HashMap::new();
        let mut faces = Vec::with_capacity(scan.len().min(MAX_FACES));
        for f in scan.into_iter().take(MAX_FACES) {
            let file = match by_path.get(&f.path) {
                Some(&i) => i,
                None => {
                    let i = paths.len() as u32;
                    by_path.insert(f.path.clone(), i);
                    paths.push(f.path.clone());
                    i
                }
            };
            faces.push(FontFace { file, index: f.index, family: f.family, full_name: f.full_name, weight: f.weight, italic: f.italic });
        }
        let message = to_bytes(&ToRenderer::FontCatalog { faces });
        Catalog { paths, message }
    })
}

/// The encoded `FontCatalog` message (scans on the first call).
pub(super) fn catalog_message() -> Vec<u8> {
    catalog().message.clone()
}

/// Files in the catalog.
#[cfg(all(test, unix))]
pub(super) fn file_count() -> usize {
    catalog().paths.len()
}

/// The path of catalog file `file`, for tests that check what a sandbox refuses.
#[cfg(all(test, unix))]
pub(super) fn path_of(file: u32) -> Option<PathBuf> {
    catalog().paths.get(file as usize).cloned()
}

/// Open catalog file `file` read-only (the standard library opens with
/// `O_CLOEXEC`). None: not in the catalog, not a regular file, too large, or
/// gone since the scan.
pub(super) fn open(file: u32) -> Option<OwnedFd> {
    let path = catalog().paths.get(file as usize)?;
    let f = std::fs::File::open(path).ok()?;
    let meta = f.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_FONT_FILE {
        return None;
    }
    Some(OwnedFd::from(f))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;

    #[test]
    fn only_catalog_files_open_and_read_only() {
        assert!(open(u32::MAX).is_none());
        assert!(open(file_count() as u32).is_none());
        if file_count() > 0 {
            let fd = open(0).expect("the first catalog file opens");
            // SAFETY: valid fd.
            let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
            assert_eq!(flags & libc::O_ACCMODE, libc::O_RDONLY);
            // SAFETY: valid fd.
            let fdflags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFD) };
            assert_ne!(fdflags & libc::FD_CLOEXEC, 0);
        }
    }

    /// Prints numbers only: the cost of the browser's one scan, the size of
    /// the catalog message and what a renderer pays to decode it, against the
    /// scan every renderer did before. Run with `--nocapture`.
    #[test]
    fn timing_catalog() {
        let t0 = std::time::Instant::now();
        let scan = rabbithole_engine::gfx::font_ext::sysfonts::scan_system_fonts();
        let scan_time = t0.elapsed();
        let t0 = std::time::Instant::now();
        let message = catalog_message();
        let build = t0.elapsed();
        let t0 = std::time::Instant::now();
        let decoded: ToRenderer = super::super::wire::from_bytes(&message).unwrap();
        let decode = t0.elapsed();
        let faces = match decoded {
            ToRenderer::FontCatalog { faces } => faces.len(),
            _ => 0,
        };
        println!("TIMING font scan (headers of every file): {scan_time:?} for {} faces in {} files; catalog message {} bytes built in {build:?}, decoded in {decode:?} ({faces} faces)", scan.len(), file_count(), message.len());
    }
}
