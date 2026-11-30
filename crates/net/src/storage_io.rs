//! Durable replacement of a profile storage snapshot.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// Write a sibling temporary file and replace the old snapshot only after
/// the writer and file sync both succeed.
pub fn atomic_write(path: &Path, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    static NEXT_TEMPORARY: AtomicU64 = AtomicU64::new(0);

    let name = path.file_name().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing storage file name"))?;
    let parent = path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let (temporary, mut file) = loop {
        let sequence = NEXT_TEMPORARY.fetch_add(1, Ordering::Relaxed);
        let mut temporary = OsString::from(".");
        temporary.push(name);
        temporary.push(format!(".{}.{}.tmp", std::process::id(), sequence));
        let temporary = parent.join(temporary);
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&temporary) {
            Ok(file) => break (temporary, file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    };

    let saved = write(&mut file).and_then(|_| file.sync_all());
    drop(file);
    match saved.and_then(|_| fs::rename(&temporary, path)) {
        Ok(()) => {
            // Replacement has already committed. A directory that cannot
            // be synced must not turn a visible commit into a write error.
            #[cfg(unix)]
            let _ = File::open(parent).and_then(|directory| directory.sync_all());
            Ok(())
        }
        Err(error) => {
            let _ = fs::remove_file(temporary);
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn interrupted_snapshot_does_not_replace_the_previous_state() {
        let path = std::env::temp_dir().join(format!("rh-atomic-storage-{}", std::process::id()));
        let snapshot = path.join("profile.dat");
        atomic_write(&snapshot, |file| file.write_all(b"previous")).unwrap();
        let error = atomic_write(&snapshot, |file| {
            file.write_all(b"partial")?;
            Err(io::Error::other("interrupted writer"))
        }).unwrap_err();
        assert_eq!(error.to_string(), "interrupted writer");
        assert_eq!(fs::read(&snapshot).unwrap(), b"previous");
        assert_eq!(fs::read_dir(&path).unwrap().count(), 1);
        atomic_write(&snapshot, |file| file.write_all(b"complete")).unwrap();
        assert_eq!(fs::read(&snapshot).unwrap(), b"complete");
        fs::remove_file(snapshot).unwrap();
        fs::remove_dir(path).unwrap();
    }
}
