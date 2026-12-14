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

/// Obtain cryptographic randomness from the operating system. On error
/// callers must discard the whole buffer, including any partially filled
/// prefix. The sandboxed desktop backends do not open files.
pub fn random_bytes(buf: &mut [u8]) -> io::Result<()> {
    if buf.is_empty() {
        return Ok(());
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Security::Cryptography::ProcessPrng;
        // SAFETY: ProcessPrng writes exactly the requested byte count to
        // the exclusively borrowed slice. Its length parameter is SIZE_T.
        if unsafe { ProcessPrng(buf.as_mut_ptr(), buf.len()) } == 0 {
            return Err(io::Error::other("Windows random generation failed"));
        }
        Ok(())
    }
    #[cfg(any(target_os = "macos", all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64"))))]
    {
        platform::random_bytes(buf)
    }
    #[cfg(not(any(windows, target_os = "macos", all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))))]
    {
        getrandom::fill(buf).map_err(|_| io::Error::other("OS random generation failed"))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn os_random_fills_the_requested_slice_and_leaves_guards_intact() {
        super::random_bytes(&mut []).unwrap();
        let mut bytes = vec![0x5a; 65_538];
        super::random_bytes(&mut bytes[1..65_537]).unwrap();
        assert_eq!((bytes[0], bytes[65_537]), (0x5a, 0x5a));
        let snapshot = bytes.clone();
        super::random_bytes(&mut bytes[1..65_537]).unwrap();
        for range in [1..33, 65_505..65_537] {
            assert_ne!(bytes[range.clone()], snapshot[range]);
        }
    }
}
