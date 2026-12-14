//! Scratch directories shared by the desktop integration tests.
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

pub(super) struct Scratch(pub(super) PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(super) fn scratch_dir(kind: &str) -> Scratch {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let root = std::env::temp_dir();
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    // Wall-clock timestamps can be identical in parallel tests, especially
    // on Windows. A previous run may also have left a directory with our PID.
    for _ in 0..128 {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = root.join(format!("rh-{kind}-{}-{id}", std::process::id()));
        match builder.create(&path) {
            // Only own the cleanup guard after an exclusive create succeeds.
            Ok(()) => return Scratch(path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => panic!("cannot create test directory: {e}"),
        }
    }
    panic!("cannot reserve a fresh test directory");
}
