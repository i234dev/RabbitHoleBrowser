//! Process sandbox for RabbitHole renderer processes.
//!
//! A renderer warms up (fonts, time zone data, random seed, IPC channel and
//! shared memory), then calls [`enter_renderer_sandbox`]. The sandbox is
//! irreversible and covers the whole process.
//!
//! - Linux (x86-64, aarch64): `no_new_privs`, Landlock with an empty ruleset
//!   (best effort), and a seccomp-bpf allowlist installed on every thread.
//! - macOS: a Seatbelt profile through `sandbox_init`.
//! - Other targets: [`Status::Unsupported`].
//!
//! `RH_SANDBOX=0` disables it; `RH_SANDBOX_STRICT=1` makes the Linux filter
//! kill the process on any syscall outside the allowlist instead of
//! returning `EPERM`.

use std::io;

mod bpf;
#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
mod linux;
#[cfg(target_os = "macos")]
mod macos;

#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
use linux as platform;
#[cfg(target_os = "macos")]
use macos as platform;

/// What [`enter_renderer_sandbox`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// The sandbox is active; the names of the layers that took effect.
    Applied { layers: Vec<&'static str> },
    /// Not applied, with the reason (an environment switch).
    Disabled(&'static str),
    /// This platform has no sandbox implementation.
    Unsupported,
}

/// Lock the whole process down. Call once, after warm-up and before handling
/// untrusted content. An `Err` means a mandatory layer could not be applied
/// and the caller should not continue unsandboxed.
pub fn enter_renderer_sandbox() -> Result<Status, String> {
    if std::env::var("RH_SANDBOX").map(|v| v == "0").unwrap_or(false) {
        return Ok(Status::Disabled("RH_SANDBOX=0"));
    }
    #[cfg(any(target_os = "macos", all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64"))))]
    {
        platform::enter()
    }
    #[cfg(not(any(target_os = "macos", all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))))]
    {
        Ok(Status::Unsupported)
    }
}

/// Fill `buf` with random bytes without touching the filesystem
/// (`getrandom(2)` on Linux, `getentropy(3)` on macOS), so it still works
/// inside the sandbox.
pub fn random_bytes(buf: &mut [u8]) -> io::Result<()> {
    #[cfg(any(target_os = "macos", all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64"))))]
    {
        platform::random_bytes(buf)
    }
    #[cfg(not(any(target_os = "macos", all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))))]
    {
        let _ = buf;
        Err(io::Error::new(io::ErrorKind::Unsupported, "random_bytes is not implemented on this target"))
    }
}
