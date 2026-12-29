//! Browser-issued file grants. Keep the selected object open for the entire
//! grant. A renderer supplies a URL, never a new root or a native path.

use std::fs::File;
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rabbithole_engine::net::url::percent_decode_to_bytes;
use rabbithole_engine::net::{mime_for_extension, FetchError, Response, Url};

use super::super::policy::{MAX_FILE, MAX_URL};

type Result<T> = std::result::Result<T, FetchError>;

fn denied() -> FetchError {
    FetchError::Other("local file access denied".into())
}

fn io_error(_: std::io::Error) -> FetchError {
    FetchError::Io("local file unavailable".into())
}

pub(super) struct Grant {
    path: PathBuf,
    // Both file reads and directory iteration have a shared cursor.
    root: Mutex<File>,
    directory: bool,
}

impl Grant {
    /// Called only on an explicit browser selection, never on a renderer link.
    pub(super) fn open(url: &Url) -> Result<Self> {
        let path = local_path(url).ok_or_else(denied)?;
        let file = platform::open(None, &path)?;
        let directory = file.metadata().map_err(io_error)?.is_dir();
        if !directory && url.path.ends_with('/') {
            return Err(denied());
        }
        Ok(Self { path, root: Mutex::new(file), directory })
    }

    fn relative(&self, url: &Url) -> Option<PathBuf> {
        let path = local_path(url)?;
        let relative = path.strip_prefix(&self.path).ok()?;
        if !self.directory && (!relative.as_os_str().is_empty() || url.path.ends_with('/')) {
            return None;
        }
        Some(relative.to_owned())
    }

    /// Lexical admission only. A matching descendant can still be a link,
    /// special file, or different mount, which must be checked at open time.
    pub(super) fn allows(&self, url: &Url) -> bool {
        self.relative(url).is_some()
    }

    pub(super) fn read(&self, url: &Url, max: u64) -> Result<Response> {
        let relative = self.relative(url).ok_or_else(denied)?;
        let mut root = self.root.lock().map_err(|_| denied())?;
        let mut child;
        let (file, path) = if relative.as_os_str().is_empty() {
            (&mut *root, &self.path)
        } else {
            child = platform::open(Some(&root), &relative)?;
            drop(root);
            (&mut child, &relative)
        };
        let max = max.min(MAX_FILE);
        let meta = file.metadata().map_err(io_error)?;
        let (body, content_type, charset) = if meta.is_dir() {
            let mut listing = Listing::new(url, max as usize, !relative.as_os_str().is_empty())?;
            platform::list(file, &mut listing)?;
            (listing.finish(), "text/html", Some("utf-8".into()))
        } else {
            if !meta.is_file() || url.path.ends_with('/') {
                return Err(denied());
            }
            if meta.len() > max {
                return Err(FetchError::TooLarge);
            }
            file.rewind().map_err(io_error)?;
            let ext = path.extension().and_then(|s| s.to_str()).unwrap_or_default();
            (read_bounded(file, max)?, mime_for_extension(ext), None)
        };
        Ok(Response {
            from: None,
            url: url.clone(),
            opaque: false,
            status: 200,
            content_type: content_type.into(),
            charset,
            body,
            headers: Vec::new(),
            status_text: None,
        })
    }
}

// A concurrent writer can grow the file after the metadata check. Read at
// most one extra byte to distinguish an exact fit from a truncated response.
fn read_bounded(reader: impl Read, max: u64) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    reader.take(max + 1).read_to_end(&mut body).map_err(io_error)?;
    if body.len() as u64 > max {
        return Err(FetchError::TooLarge);
    }
    Ok(body)
}

/// Pure syntax check. In particular, never turn a remote authority into a
/// drive path by dropping the host, or allow encoded separators to add levels.
pub(super) fn allowed_url(url: &Url) -> bool {
    local_path(url).is_some()
}

fn local_path(url: &Url) -> Option<PathBuf> {
    if url.scheme != "file"
        || !url.has_host
        || !url.host.is_empty()
        || !url.username.is_empty()
        || !url.password.is_empty()
        || url.port.is_some()
        || url.opaque_path
        || url.path.len() + url.query.as_ref().map_or(0, String::len)
            + url.fragment.as_ref().map_or(0, String::len) + 5 > MAX_URL
        || url.path.contains(['?', '#'])
        || url.path.as_bytes().windows(3).any(|s| s.eq_ignore_ascii_case(b"%2f"))
    {
        return None;
    }
    let decoded = String::from_utf8(percent_decode_to_bytes(url.path.as_bytes())).ok()?;
    let tail = decoded.strip_prefix('/')?;
    #[cfg(windows)]
    let tail = {
        let drive = tail.as_bytes().first()?;
        if !drive.is_ascii_alphabetic() {
            return None;
        }
        tail[1..].strip_prefix(":/")?
    };
    // Bound the number of handle-relative opens on Windows as well as
    // the total number of bytes accepted from the renderer.
    if tail.starts_with('/') || tail.contains("//") || tail.matches('/').count() >= 256 {
        return None;
    }
    if !tail.is_empty() && !tail.trim_end_matches('/').split('/').all(valid_name) {
        return None;
    }
    #[cfg(windows)]
    return Some(PathBuf::from(&decoded[1..]));
    #[cfg(unix)]
    Some(PathBuf::from(decoded))
}

fn valid_name(name: &str) -> bool {
    if name.is_empty() || matches!(name, "." | "..")
        || name.contains(['/', '\\', ':']) || name.chars().any(char::is_control)
    {
        return false;
    }
    #[cfg(windows)]
    {
        if name.ends_with(['.', ' ']) || name.contains(['<', '>', '"', '|', '?', '*']) {
            return false;
        }
        let stem = name.split('.').next().unwrap_or_default().trim_end_matches(' ').to_ascii_uppercase();
        if matches!(stem.as_str(), "AUX" | "CON" | "CONIN$" | "CONOUT$" | "NUL" | "PRN" | "CLOCK$") {
            return false;
        }
        if let Some(n) = stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT")) {
            if matches!(n, "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³") {
                return false;
            }
        }
    }
    true
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn encode_name(name: &str) -> String {
    use std::fmt::Write;
    let mut encoded = String::new();
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(byte as char);
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

const FOOTER: &str = "</ul></body></html>";

struct Listing {
    html: String,
    remaining: usize,
    entries: usize,
}

impl Listing {
    fn new(url: &Url, max: usize, parent: bool) -> Result<Self> {
        if max < url.path.len() + FOOTER.len() {
            return Err(FetchError::TooLarge);
        }
        let base = escape(url.path.trim_end_matches('/'));
        let heading = escape(&String::from_utf8_lossy(&percent_decode_to_bytes(url.path.as_bytes())));
        let mut html = format!(
            "<!doctype html><html><head><meta charset=utf-8><base href=\"{base}/\"><title>Index of {heading}</title></head><body><h1>Index of {heading}</h1><ul>"
        );
        if parent {
            html.push_str("<li><a href=\"../\">../</a></li>");
        }
        let remaining = max.checked_sub(html.len() + FOOTER.len()).ok_or(FetchError::TooLarge)?;
        Ok(Self { html, remaining, entries: max.min(16_384) })
    }

    // Count even entries that are filtered out, bounding directory work
    // independently of the size of the generated HTML.
    fn scanned(&mut self) -> Result<()> {
        self.entries = self.entries.checked_sub(1).ok_or(FetchError::TooLarge)?;
        Ok(())
    }

    fn add(&mut self, name: &str, directory: bool) -> Result<()> {
        if !valid_name(name) {
            return Ok(());
        }
        let suffix = if directory { "/" } else { "" };
        let entry = format!("<li><a href=\"{}{suffix}\">{}{suffix}</a></li>", encode_name(name), escape(name));
        self.remaining = self.remaining.checked_sub(entry.len()).ok_or(FetchError::TooLarge)?;
        self.html.push_str(&entry);
        Ok(())
    }

    fn finish(mut self) -> Vec<u8> {
        self.html.push_str(FOOTER);
        self.html.into_bytes()
    }
}

// Android has no local file grants: the app's files are not the user's
// and isolated services read nothing from disk.
#[cfg(target_os = "android")]
mod platform {
    use super::*;

    pub(super) fn open(_root: Option<&File>, _path: &Path) -> Result<File> {
        Err(denied())
    }

    pub(super) fn list(_file: &File, _listing: &mut Listing) -> Result<()> {
        Err(denied())
    }
}

#[cfg(all(unix, not(target_os = "android")))]
mod platform {
    use super::*;
    use std::ffi::{CStr, CString};
    use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;

    pub(super) fn open(root: Option<&File>, path: &Path) -> Result<File> {
        let fd = root.map_or(libc::AT_FDCWD, AsRawFd::as_raw_fd);
        // macOS exposes the system temporary directories via these aliases.
        // Expand only those fixed prefixes for an explicit browser selection.
        #[cfg(target_os = "macos")]
        let path = if root.is_none() && (path.starts_with("/var") || path.starts_with("/tmp")) {
            Path::new("/private").join(path.strip_prefix("/").map_err(|_| denied())?)
        } else {
            path.to_owned()
        };
        let name = CString::new(path.as_os_str().as_bytes()).map_err(|_| denied())?;
        let flags = libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NONBLOCK | libc::O_NOCTTY;
        #[cfg(target_os = "linux")]
        let raw = {
            // Resolve the complete relative path atomically beneath the
            // retained directory. No weaker fallback on an older kernel.
            // SAFETY: open_how consists of integer fields with zero defaults.
            let mut how: libc::open_how = unsafe { std::mem::zeroed() };
            how.flags = (flags | libc::O_NOFOLLOW) as u64;
            how.resolve = libc::RESOLVE_NO_SYMLINKS | libc::RESOLVE_NO_MAGICLINKS;
            if root.is_some() {
                how.resolve |= libc::RESOLVE_BENEATH | libc::RESOLVE_NO_XDEV;
            }
            // SAFETY: name is NUL terminated, fd is borrowed and the kernel
            // receives the exact size of the initialized open_how.
            unsafe {
                libc::syscall(libc::SYS_openat2, fd, name.as_ptr(), &how, std::mem::size_of_val(&how)) as i32
            }
        };
        #[cfg(target_os = "macos")]
        // SAFETY: fd is borrowed and name is NUL terminated. Every relative
        // component was validated and O_NOFOLLOW_ANY covers intermediate links.
        let raw = unsafe { libc::openat(fd, name.as_ptr(), flags | libc::O_NOFOLLOW_ANY) };
        if raw < 0 {
            return Err(denied());
        }
        // SAFETY: a successful open above transferred this descriptor to us.
        let file = unsafe { File::from_raw_fd(raw) };
        let meta = file.metadata().map_err(io_error)?;
        if !meta.is_dir() && !(meta.is_file() && meta.nlink() == 1) {
            return Err(denied());
        }
        if let Some(parent) = root {
            if parent.metadata().map_err(io_error)?.dev() != meta.dev() {
                return Err(denied());
            }
        }
        // SAFETY: file is live and stat is writable for the entire call.
        let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstatfs(raw, &mut stat) } != 0 {
            return Err(denied());
        }
        #[cfg(target_os = "macos")]
        let local = stat.f_flags & libc::MNT_LOCAL as u32 != 0;
        // Only local data filesystems. In particular no procfs, device
        // filesystems, unclassified FUSE servers or network shares.
        #[cfg(target_os = "linux")]
        let local = matches!(stat.f_type as u32,
            0xef53 | 0x9123683e | 0x58465342 | 0xf2f52010 | // ext, btrfs, XFS, F2FS
            0x01021994 | 0x794c7630 | 0x2fc12fc1 | // tmpfs, overlay, ZFS
            0x4d44 | 0x2011bab0 | 0x5346544e | 0x9660 | 0x15013346 // FAT, exFAT, NTFS, ISO, UDF
        );
        if !local {
            return Err(denied());
        }
        Ok(file)
    }

    struct Stream(*mut libc::DIR);

    impl Drop for Stream {
        fn drop(&mut self) {
            // SAFETY: this stream uniquely owns the duplicate descriptor.
            unsafe { libc::closedir(self.0) };
        }
    }

    pub(super) fn list(file: &File, listing: &mut Listing) -> Result<()> {
        let fd = file.try_clone().map_err(io_error)?.into_raw_fd();
        // SAFETY: fdopendir takes ownership on success only.
        let dir = unsafe { libc::fdopendir(fd) };
        if dir.is_null() {
            unsafe { libc::close(fd) };
            return Err(denied());
        }
        let stream = Stream(dir);
        // dup shares the original cursor. Root listings hold Grant::root.
        unsafe { libc::rewinddir(stream.0) };
        loop {
            // SAFETY: errno is thread-local. readdir returns a borrowed record
            // valid until the next iteration or closedir, with a C string name.
            let (kind, name) = unsafe {
                #[cfg(target_os = "linux")]
                let errno = libc::__errno_location();
                #[cfg(target_os = "macos")]
                let errno = libc::__error();
                *errno = 0;
                let entry = libc::readdir(stream.0);
                if entry.is_null() {
                    return if *errno == 0 { Ok(()) } else { Err(denied()) };
                }
                ((*entry).d_type, CStr::from_ptr(std::ptr::addr_of!((*entry).d_name).cast()))
            };
            listing.scanned()?;
            if matches!(kind, libc::DT_REG | libc::DT_DIR) {
                if let Ok(name) = name.to_str() {
                    listing.add(name, kind == libc::DT_DIR)?;
                }
            }
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::fs::OpenOptions;
    use std::mem::{offset_of, size_of, size_of_val};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::ptr::{null, null_mut};
    use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
    use windows_sys::Wdk::Storage::FileSystem::{
        NtCreateFile, FILE_OPEN, FILE_OPEN_NO_RECALL,
        FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT,
    };
    use windows_sys::Win32::Foundation::{
        GetLastError, ERROR_NO_MORE_FILES, OBJ_CASE_INSENSITIVE, OBJ_DONT_REPARSE, UNICODE_STRING,
    };
    use windows_sys::Win32::Storage::FileSystem::*;
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
    use windows_sys::Win32::System::WindowsProgramming::{
        DRIVE_CDROM, DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOVABLE,
    };

    const EXCLUDED: u32 = FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DEVICE
        | FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
    const TRAVERSE: u32 = FILE_READ_ATTRIBUTES | FILE_TRAVERSE | SYNCHRONIZE;

    fn checked(file: File, require_directory: bool) -> Result<File> {
        let handle = file.as_raw_handle();
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the File owns handle throughout both synchronous queries.
        if unsafe { GetFileType(handle) } != FILE_TYPE_DISK
            || unsafe { GetFileInformationByHandle(handle, &mut info) } == 0
            || info.dwFileAttributes & EXCLUDED != 0
            || (require_directory && info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0)
            || (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0 && info.nNumberOfLinks != 1)
        {
            return Err(denied());
        }
        Ok(file)
    }

    fn drive_root(drive: &Path, selected: bool) -> Result<File> {
        let wide: Vec<u16> = drive.as_os_str().encode_wide()
            .map(|c| if c == b'/' as u16 { b'\\' as u16 } else { c }).chain([0]).collect();
        // SAFETY: local_path accepted only a drive letter and this is the
        // NUL-terminated drive root, before any user-selected components.
        let kind = unsafe { GetDriveTypeW(wide.as_ptr()) };
        if !matches!(kind, DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_CDROM | DRIVE_RAMDISK) {
            return Err(denied());
        }
        let file = checked(OpenOptions::new()
            .read(true)
            .access_mode(if selected { FILE_GENERIC_READ } else { TRAVERSE })
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL)
            .open(drive).map_err(io_error)?, true)?;
        // A mapped share cannot supply a local volume GUID. Check the actual
        // handle as well as the drive letter, and reject substituted subpaths.
        let mut name = [0u16; 64];
        // SAFETY: the output length is in WCHARs and the handle is live.
        let n = unsafe { GetFinalPathNameByHandleW(file.as_raw_handle(), name.as_mut_ptr(),
            name.len() as u32, VOLUME_NAME_GUID | FILE_NAME_OPENED) } as usize;
        // A GUID path has a fixed-size root. A suffix alone could also
        // match a substituted directory whose last component ends in '}'.
        const ROOT_LEN: usize = r"\\?\Volume{00000000-0000-0000-0000-000000000000}\".len();
        if n != ROOT_LEN || !name[..n].ends_with(&[b'}' as u16, b'\\' as u16]) {
            return Err(denied());
        }
        Ok(file)
    }

    pub(super) fn open(root: Option<&File>, path: &Path) -> Result<File> {
        let (mut current, relative) = match root {
            Some(root) => (root.try_clone().map_err(io_error)?, path),
            None => {
                let drive = path.ancestors().last().ok_or_else(denied)?;
                let relative = path.strip_prefix(drive).map_err(|_| denied())?;
                (drive_root(drive, relative.as_os_str().is_empty())?, relative)
            }
        };
        // Open a single name relative to a validated directory each time.
        // Never allow an intermediate junction, symlink or mount point to
        // redirect the lookup; no absolute path is rebuilt from the handles.
        // Keep intermediate directories open without delete sharing until
        // the final handle is obtained, preventing a concurrent move out.
        let mut ancestors = Vec::new();
        let mut parts = relative.components().peekable();
        while let Some(part) = parts.next() {
            let std::path::Component::Normal(part) = part else { return Err(denied()) };
            let mut wide: Vec<u16> = part.encode_wide().collect();
            let bytes = u16::try_from(wide.len() * 2).map_err(|_| denied())?;
            let name = UNICODE_STRING { Length: bytes, MaximumLength: bytes, Buffer: wide.as_mut_ptr() };
            let attrs = OBJECT_ATTRIBUTES {
                Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
                RootDirectory: current.as_raw_handle(),
                ObjectName: &name,
                Attributes: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
                ..Default::default()
            };
            let intermediate = parts.peek().is_some();
            let share = FILE_SHARE_READ | FILE_SHARE_WRITE | if intermediate { 0 } else { FILE_SHARE_DELETE };
            let mut handle = null_mut();
            let mut io = IO_STATUS_BLOCK::default();
            // FILE_DIRECTORY_FILE and FILE_OPEN_NO_RECALL together cause
            // STATUS_INVALID_PARAMETER. Keep NO_RECALL and require a
            // directory on the returned handle before using it as a parent.
            // SAFETY: the counted name, parent, attributes and output storage
            // remain live for this synchronous, open-existing-only call.
            let status = unsafe {
                NtCreateFile(
                    &mut handle, if intermediate { TRAVERSE } else { FILE_GENERIC_READ },
                    &attrs, &mut io, null(), 0, share,
                    FILE_OPEN, FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT | FILE_OPEN_NO_RECALL,
                    null(), 0,
                )
            };
            if status != 0 || handle.is_null() {
                return Err(denied());
            }
            ancestors.push(current);
            // SAFETY: NtCreateFile returned a new, owned handle.
            current = checked(unsafe { File::from_raw_handle(handle) }, intermediate)?;
        }
        Ok(current)
    }

    pub(super) fn list(file: &File, listing: &mut Listing) -> Result<()> {
        let mut class = FileFullDirectoryRestartInfo;
        loop {
            let mut block = [0u64; 1024];
            // SAFETY: the buffer is 8-byte aligned, fully initialized and
            // writable for the byte count passed. File owns the live handle.
            if unsafe { GetFileInformationByHandleEx(file.as_raw_handle(), class,
                block.as_mut_ptr().cast(), size_of_val(&block) as u32) } == 0
            {
                return if unsafe { GetLastError() } == ERROR_NO_MORE_FILES {
                    Ok(())
                } else {
                    Err(denied())
                };
            }
            class = FileFullDirectoryInfo;
            // SAFETY: view only initialized bytes for the lifetime of block.
            let bytes = unsafe { std::slice::from_raw_parts(block.as_ptr().cast::<u8>(), size_of_val(&block)) };
            records(bytes, listing)?;
        }
    }

    fn records(mut bytes: &[u8], listing: &mut Listing) -> Result<()> {
        const NAME: usize = offset_of!(FILE_FULL_DIR_INFO, FileName);
        loop {
            listing.scanned()?;
            let field = |at: usize| -> Result<u32> {
                let value = bytes.get(at..at + 4).ok_or_else(denied)?;
                Ok(u32::from_ne_bytes(value.try_into().map_err(|_| denied())?))
            };
            let next = field(offset_of!(FILE_FULL_DIR_INFO, NextEntryOffset))? as usize;
            let attrs = field(offset_of!(FILE_FULL_DIR_INFO, FileAttributes))?;
            let len = field(offset_of!(FILE_FULL_DIR_INFO, FileNameLength))? as usize;
            let end = NAME.checked_add(len).ok_or_else(denied)?;
            if len == 0 || len % 2 != 0 || (next != 0 && next < end) {
                return Err(denied());
            }
            let name = bytes.get(NAME..end).ok_or_else(denied)?;
            if attrs & EXCLUDED == 0 {
                let wide: Vec<_> = name.chunks_exact(2).map(|p| u16::from_ne_bytes([p[0], p[1]])).collect();
                if let Ok(name) = String::from_utf16(&wide) {
                    listing.add(&name, attrs & FILE_ATTRIBUTE_DIRECTORY != 0)?;
                }
            }
            if next == 0 {
                return Ok(());
            }
            bytes = bytes.get(next..).ok_or_else(denied)?;
        }
    }

    #[cfg(test)]
    #[test]
    fn rejects_truncated_and_overlapping_directory_records_and_skips_reparse_points() {
        const NAME: usize = offset_of!(FILE_FULL_DIR_INFO, FileName);
        const LEN: usize = offset_of!(FILE_FULL_DIR_INFO, FileNameLength);
        const ATTR: usize = offset_of!(FILE_FULL_DIR_INFO, FileAttributes);
        let mut listing = Listing::new(&Url::default(), 4096, false).unwrap();
        let mut bytes = [0u8; NAME + 2];
        bytes[LEN..LEN + 4].copy_from_slice(&2u32.to_ne_bytes());
        bytes[NAME..].copy_from_slice(&(b'x' as u16).to_ne_bytes());
        bytes[ATTR..ATTR + 4].copy_from_slice(&FILE_ATTRIBUTE_REPARSE_POINT.to_ne_bytes());
        records(&bytes, &mut listing).unwrap();
        assert!(!listing.html.contains(">x</a>"));
        assert!(records(&bytes[..NAME], &mut listing).is_err());
        bytes[..4].copy_from_slice(&8u32.to_ne_bytes());
        assert!(records(&bytes, &mut listing).is_err());
        bytes[..4].fill(0);
        bytes[LEN..LEN + 4].copy_from_slice(&u32::MAX.to_ne_bytes());
        assert!(records(&bytes, &mut listing).is_err());
        bytes[LEN..LEN + 4].copy_from_slice(&1u32.to_ne_bytes());
        assert!(records(&bytes, &mut listing).is_err());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Temp(PathBuf);

    impl Temp {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let name = format!("rh-file-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
            let path = std::env::temp_dir().join(name);
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn url(path: &Path) -> Url {
        let path = path.to_str().unwrap().replace('\\', "/").replace('%', "%25")
            .replace('#', "%23").replace('?', "%3F");
        #[cfg(windows)]
        let path = format!("/{path}");
        Url::parse_absolute(&format!("file://{path}")).unwrap()
    }

    #[test]
    fn rejects_nonlocal_and_ambiguous_urls_without_io() {
        let base = Url::parse_absolute(if cfg!(windows) { "file:///C:/test" } else { "file:///test" }).unwrap();
        assert!(allowed_url(&base));
        for candidate in [
            Url { scheme: "https".into(), ..base.clone() },
            Url { host: "remote.invalid".into(), ..base.clone() },
            Url { username: "u".into(), ..base.clone() },
            Url { password: "p".into(), ..base.clone() },
            Url { port: Some(80), ..base.clone() },
            Url { opaque_path: true, ..base.clone() },
            Url { has_host: false, ..base.clone() },
            Url { fragment: Some("a".repeat(MAX_URL)), ..base.clone() },
        ] {
            assert!(!allowed_url(&candidate));
        }
        for path in ["//remote/share", "/%5C%5Cremote/share", "//?/C:/test", "//./pipe/test", "relative"] {
            assert!(!allowed_url(&Url { path: path.into(), ..base.clone() }));
        }
        for suffix in ["/..", "/%2E.", "/./a", "//a", "/a%2fb", "/a%5Cb", "/a\\b",
            "/a%00b", "/a%FF", "/a%0Ab", "/a:stream", "/a%3Astream"] {
            assert!(!allowed_url(&Url { path: format!("{}{suffix}", base.path), ..base.clone() }));
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_rejects_devices_and_streams_before_open() {
        let mut candidate = Url::parse_absolute("file:///C:/test").unwrap();
        for path in ["/relative", "/C:relative", "/C://share", "/C:/nul.txt", "/C:/COM1",
            "/C:/lpt².dat", "/C:/aux .ext", "/C:/CONOUT$", "/C:/abc.", "/C:/abc%20",
            "/C:/a::$DATA", "/C:/a/*", "/C:/sub/D:/file"] {
            candidate.path = path.into();
            assert!(!allowed_url(&candidate));
        }
    }

    #[test]
    fn selected_file_stays_bound_to_the_open_object() {
        let temp = Temp::new();
        let file = temp.0.join("chosen.html");
        let other = temp.0.join("other.html");
        fs::write(&file, b"data").unwrap();
        fs::write(&other, b"other").unwrap();
        let mut selected = url(&file);
        let grant = Grant::open(&selected).unwrap();
        for outside in [url(&temp.0), url(&other), url(&file.join("child"))] {
            assert!(!grant.allows(&outside));
            assert!(grant.read(&outside, MAX_FILE).is_err());
        }
        assert!(matches!(grant.read(&selected, 3), Err(FetchError::TooLarge)));
        assert_eq!(grant.read(&selected, 4).unwrap().body, b"data");
        fs::rename(&file, temp.0.join("moved")).unwrap();
        fs::write(&file, b"replacement").unwrap();
        selected.query = Some("q".into());
        selected.fragment = Some("section".into());
        assert!(grant.allows(&selected));
        let res = grant.read(&selected, MAX_FILE).unwrap();
        assert_eq!(res.url, selected);
        assert_eq!(res.content_type, "text/html");
        assert_eq!(res.body, b"data");
    }

    #[test]
    fn selected_directory_limits_descendants_and_escapes_listing() {
        let temp = Temp::new();
        let root = temp.0.join("root");
        let nested = root.join("nested");
        fs::create_dir_all(&nested).unwrap();
        let child = root.join("a&%23 #.txt");
        let empty = nested.join("empty");
        fs::write(&child, b"content").unwrap();
        fs::write(&empty, b"").unwrap();
        let grant = Grant::open(&url(&root)).unwrap();
        for outside in [url(&temp.0), url(&temp.0.join("root-other")), url(&root.join("../other"))] {
            assert!(!grant.allows(&outside));
            assert!(grant.read(&outside, MAX_FILE).is_err());
        }
        assert!(grant.allows(&url(&child)));
        assert!(grant.read(&url(&child.join("nested")), MAX_FILE).is_err());
        assert!(Grant::open(&url(&child.join("nested"))).is_err());
        assert_eq!(grant.read(&url(&child), 7).unwrap().body, b"content");
        assert!(matches!(grant.read(&url(&child), 6), Err(FetchError::TooLarge)));
        assert!(grant.read(&url(&empty), 0).unwrap().body.is_empty());
        let res = grant.read(&url(&root), MAX_FILE).unwrap();
        assert_eq!(res.charset.as_deref(), Some("utf-8"));
        let html = String::from_utf8(res.body).unwrap();
        assert!(!html.contains("href=\"../\""));
        assert!(html.contains("href=\"nested/\""));
        assert!(html.contains("href=\"a%26%2523%20%23.txt\""));
        assert!(html.contains(">a&amp;%23 #.txt</a>"));
        let max = html.len() as u64;
        assert!(matches!(grant.read(&url(&root), max - 1), Err(FetchError::TooLarge)));
        assert_eq!(grant.read(&url(&root), max).unwrap().body.len() as u64, max);
        let sub = grant.read(&url(&nested), MAX_FILE).unwrap();
        assert!(String::from_utf8(sub.body).unwrap().contains("href=\"../\""));
    }

    #[test]
    fn directory_denies_hard_links_to_siblings() {
        let temp = Temp::new();
        let root = temp.0.join("root");
        fs::create_dir(&root).unwrap();
        let outside = temp.0.join("outside");
        fs::write(&outside, b"sibling").unwrap();
        let grant = Grant::open(&url(&root)).unwrap();
        let alias = root.join("alias");
        fs::hard_link(&outside, &alias).unwrap();
        assert!(grant.allows(&url(&alias)));
        assert!(grant.read(&url(&alias), MAX_FILE).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn selected_directory_rejects_ntfs_junctions_and_their_children() {
        use std::os::windows::fs::MetadataExt;
        use std::process::Command;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

        // Unlink the junction before Temp cleans up the tree, even on panic.
        struct Junction<'a>(&'a Path);
        impl Drop for Junction<'_> {
            fn drop(&mut self) {
                let _ = fs::remove_dir(self.0);
            }
        }

        let temp = Temp::new();
        let root = temp.0.join("root");
        let sibling = temp.0.join("sibling");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&sibling).unwrap();
        fs::write(root.join("local.txt"), b"local").unwrap();
        fs::write(sibling.join("marker.txt"), b"sibling").unwrap();
        let link = root.join("junction");
        let junction = Junction(&link);
        // /J works without the symlink privilege. Keep the temporary path
        // out of the command line and disable cmd's AutoRun commands.
        let output = Command::new("cmd.exe").current_dir(&root)
            .args(["/D", "/E:ON", "/C", "mklink", "/J", "junction", r"..\sibling"])
            .output().expect("start cmd.exe to create the test junction");
        assert!(output.status.success(), "mklink /J failed ({})", output.status);
        assert_ne!(fs::symlink_metadata(&link).unwrap().file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT, 0);
        let marker = link.join("marker.txt");
        assert_eq!(fs::read(&marker).unwrap(), b"sibling");

        let grant = Grant::open(&url(&root)).unwrap();
        assert_eq!(grant.read(&url(&root.join("local.txt")), MAX_FILE).unwrap().body, b"local");
        for requested in [url(&link), url(&marker)] {
            assert!(grant.allows(&requested));
            assert!(grant.read(&requested, MAX_FILE).is_err());
            assert!(Grant::open(&requested).is_err());
        }
        let html = String::from_utf8(grant.read(&url(&root), MAX_FILE).unwrap().body).unwrap();
        assert!(html.contains("href=\"local.txt\""));
        assert!(!html.contains("href=\"junction"));
        drop(grant);
        drop(junction);
        assert!(!link.try_exists().unwrap());
        assert_eq!(fs::read(sibling.join("marker.txt")).unwrap(), b"sibling");
    }

    #[test]
    fn denies_linked_files_and_intermediate_directories() {
        let temp = Temp::new();
        let root = temp.0.join("root");
        fs::create_dir(&root).unwrap();
        let outside = temp.0.join("outside");
        fs::write(&outside, b"sibling").unwrap();
        let grant = Grant::open(&url(&root)).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(&outside, root.join("alias")).unwrap();
            symlink(&temp.0, root.join("escape")).unwrap();
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::{symlink_dir, symlink_file};
            use windows_sys::Win32::Foundation::ERROR_PRIVILEGE_NOT_HELD;
            // Windows without Developer Mode may require a privilege to
            // create symlinks. Record filtering is tested unconditionally.
            if let Err(e) = symlink_file(&outside, root.join("alias")) {
                if e.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD as i32) {
                    return;
                }
                panic!("could not create test link: {e}");
            }
            symlink_dir(&temp.0, root.join("escape")).unwrap();
        }
        for name in ["alias", "escape", "escape/outside"] {
            let requested = url(&root.join(name));
            assert!(grant.allows(&requested));
            assert!(grant.read(&requested, MAX_FILE).is_err());
            assert!(Grant::open(&requested).is_err());
        }
        let html = String::from_utf8(grant.read(&url(&root), MAX_FILE).unwrap().body).unwrap();
        assert!(!html.contains("href=\"alias\""));
    }

    #[test]
    fn streaming_and_scan_limits_do_not_depend_on_metadata() {
        let mut bytes = &b"growing"[..];
        assert!(matches!(read_bounded(&mut bytes, 2), Err(FetchError::TooLarge)));
        assert_eq!(bytes, b"wing");
        let mut listing = Listing::new(&Url::default(), MAX_FILE as usize, false).unwrap();
        for _ in 0..16_384 {
            listing.scanned().unwrap();
        }
        assert!(matches!(listing.scanned(), Err(FetchError::TooLarge)));
    }
}
