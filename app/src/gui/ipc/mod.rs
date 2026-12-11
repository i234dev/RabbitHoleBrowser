//! Out-of-process renderers (default on Linux and macOS): the
//! content-thread protocol (`ToContent` / `FromContent`) carried between the
//! browser process and renderer processes. See docs/multiprocess.md.
//!
//! - [`wire`]: the binary codec contract (`Encode` / `Decode`) and primitives.
//! - [`codec`]: `Encode` / `Decode` for the message types.
//! - [`policy`]: the browser's per-site rules for what a renderer may ask for.
//!
//! Everything decoded here may come from a compromised renderer: decoding
//! checks every length and never panics on bad input.

pub mod wire;
pub mod codec;
pub mod protocol;
pub mod sites;

// Out-of-process renderers (Unix with socketpairs and descriptor passing):
// the transport and shared memory primitives, the browser side (`host`) and
// the renderer process (`renderer`).
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod transport;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod shm;
#[cfg(target_os = "macos")]
mod pixel_chunks;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod child;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod policy;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod media;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod fonts;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod host;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod renderer;

/// Configured renderer mode shown in the GUI, session report and start-up log.
pub fn mode_description() -> String {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    return host::mode_description();
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    "Off (this platform uses content threads)".into()
}
