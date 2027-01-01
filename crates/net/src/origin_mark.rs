//! The mark that tells the operating system that a file was downloaded, so
//! that it applies its own checks when the user opens the file. Windows keeps
//! it in the `Zone.Identifier` stream of the file, macOS in the
//! `com.apple.quarantine` attribute. Linux and Android have no such mark.
//!
//! The mark says only "from the Internet": no address of the page or of the
//! file, so it is the same for a private window.

use crate::url::Url;
use std::path::Path;

/// Mark the file at `path`, whose contents come from `source`. Everything but
/// a copy of a local file counts as the Internet: the local network too, and
/// the `data:` and `blob:` URLs a page makes. A file system that cannot keep
/// the mark changes nothing for the download.
pub fn mark(path: &Path, source: &Url) {
    if source.scheme != "file" {
        let _ = store(path);
    }
}

/// Zone 3 is the Internet zone.
#[cfg(windows)]
const ZONE: &str = "[ZoneTransfer]\r\nZoneId=3\r\n";

#[cfg(windows)]
fn store(path: &Path) -> std::io::Result<()> {
    use std::io::Write;
    let mut stream = path.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    // Opening the stream of a missing file would create the file.
    std::fs::metadata(path)?;
    std::fs::File::create(stream)?.write_all(ZONE.as_bytes())
}

/// What browsers store: the flags of a file downloaded and not yet approved by
/// the user, the time in hexadecimal seconds, the program, and the identifier
/// of a record in the system's list of downloads, which is not made here.
#[cfg(any(target_os = "macos", test))]
fn quarantine(seconds: u64) -> String {
    format!("0081;{seconds:08x};RabbitHole;")
}

#[cfg(target_os = "macos")]
fn store(path: &Path) -> std::io::Result<()> {
    use std::ffi::{c_char, c_int, c_void, CString};
    use std::os::unix::ffi::OsStrExt;
    extern "C" {
        fn setxattr(path: *const c_char, name: *const c_char, value: *const c_void, size: usize, position: u32, options: c_int) -> c_int;
    }
    let path = CString::new(path.as_os_str().as_bytes())?;
    let value = quarantine(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |t| t.as_secs()));
    // SAFETY: terminated strings and a value of the stated size.
    if unsafe { setxattr(path.as_ptr(), c"com.apple.quarantine".as_ptr(), value.as_ptr().cast(), value.len(), 0, 0) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(any(windows, target_os = "macos")))]
fn store(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_quarantine_text_has_flags_time_and_program() {
        assert_eq!(quarantine(0x6a00_0000), "0081;6a000000;RabbitHole;");
        assert_eq!(quarantine(1), "0081;00000001;RabbitHole;");
    }

    /// A missing file stands for a place that cannot keep the mark.
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn a_mark_that_cannot_be_stored_is_left_out_quietly() {
        let path = std::env::temp_dir().join(format!("rabbithole-no-mark-{}", std::process::id()));
        assert!(store(&path).is_err());
        mark(&path, &Url::parse("https://example.com/a").unwrap());
        assert!(!path.exists());
    }
}
