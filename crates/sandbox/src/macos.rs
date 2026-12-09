//! macOS renderer sandbox: a Seatbelt profile applied with `sandbox_init`.

use crate::Status;
use std::ffi::{c_char, c_int, CStr, CString};
use std::io;

extern "C" {
    // libsandbox (part of libSystem). Deprecated in the SDK headers but still
    // the interface the platform sandboxes are built on.
    fn sandbox_init(profile: *const c_char, flags: u64, errorbuf: *mut *mut c_char) -> c_int;
    fn sandbox_free_error(errorbuf: *mut c_char);
}

/// The renderer profile, applied after warm-up. Deny everything, then allow
/// only what a running renderer needs (found by testing):
/// - no file-read*, file-write*, network*, process-exec, process-fork,
///   mach-lookup, so no new file, socket, process or service can be reached;
///   descriptors opened earlier (IPC socket, shared memory) keep working;
/// - process-info on itself and sysctl reads (thread count, page size, CPU
///   count, time zone-free system info);
/// - signals to itself (abort, panic);
/// - POSIX shared memory limited to our frame buffer names (`/rh.` prefix,
///   see app/src/gui/ipc/shm.rs: created and unlinked right away);
/// - dynamic-code-generation for the JIT (`MAP_JIT` mappings).
const PROFILE: &str = "\
(version 1)
(deny default)
(allow process-info* (target self))
(allow sysctl-read)
(allow signal (target self))
(allow ipc-posix-shm (ipc-posix-name-prefix \"/rh.\"))
(allow dynamic-code-generation)
";

pub fn enter() -> Result<Status, String> {
    let profile = CString::new(PROFILE).map_err(|e| e.to_string())?;
    let mut err: *mut c_char = std::ptr::null_mut();
    // SAFETY: profile is NUL terminated; err receives an allocated message on failure.
    let r = unsafe { sandbox_init(profile.as_ptr(), 0, &mut err) };
    if r != 0 {
        let msg = if err.is_null() {
            "unknown error".to_string()
        } else {
            // SAFETY: err is a NUL-terminated string allocated by libsandbox.
            let m = unsafe { CStr::from_ptr(err) }.to_string_lossy().into_owned();
            // SAFETY: err came from sandbox_init and is freed once.
            unsafe { sandbox_free_error(err) };
            m
        };
        return Err(format!("sandbox_init: {msg}"));
    }
    Ok(Status::Applied { layers: vec!["seatbelt"] })
}

pub fn random_bytes(buf: &mut [u8]) -> io::Result<()> {
    // getentropy takes at most 256 bytes per call and needs no file access.
    for chunk in buf.chunks_mut(256) {
        // SAFETY: the pointer and length describe a valid mutable slice.
        if unsafe { libc::getentropy(chunk.as_mut_ptr() as *mut libc::c_void, chunk.len()) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}
