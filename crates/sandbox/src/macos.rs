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
///
/// H.264 decodes through VideoToolbox, which needs more ([`VIDEOTOOLBOX`]);
/// `RH_SANDBOX_VIDEOTOOLBOX=0` leaves those rules out (H.264 is then reported
/// unsupported in the renderer, no crash).
const PROFILE: &str = "\
(version 1)
(deny default)
(allow process-info* (target self))
(allow sysctl-read)
(allow signal (target self))
(allow ipc-posix-shm (ipc-posix-name-prefix \"/rh.\"))
(allow dynamic-code-generation)
";

/// What a VideoToolbox H.264 decode session needs (found by testing on an
/// Apple M5, macOS 27.2: each line is necessary, and with all four the session
/// is created and decodes; any one missing makes the session fail or, for the
/// last two, can crash the renderer):
/// - the one Mach service of the video decoder;
/// - read access to `/System/Library` on the operating system volume (frameworks,
///   decoder plug-ins and resources; read-only, immutable, no user data);
/// - metadata (`stat`) of any path: CoreMedia stats paths all over (including
///   the executable's own); contents of files outside `/System/Library` stay unreadable;
/// - the hardware decoder's user client and `IOSurface` (decoded pictures are
///   IOSurfaces). These are kernel driver entry points: the price of H.264.
const VIDEOTOOLBOX: &str = "\
(allow mach-lookup (global-name \"com.apple.coremedia.videodecoder\"))
(allow file-read* (subpath \"/System/Library\"))
(allow file-read-metadata)
(allow iokit-open (iokit-user-client-class \"AppleAVDUserClient\") (iokit-user-client-class \"IOSurfaceRootUserClient\"))
";

pub fn enter() -> Result<Status, String> {
    let mut text = PROFILE.to_string();
    if std::env::var("RH_SANDBOX_VIDEOTOOLBOX").as_deref() != Ok("0") {
        text.push_str(VIDEOTOOLBOX);
    }
    let profile = CString::new(text).map_err(|e| e.to_string())?;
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
