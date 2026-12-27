//! Out-of-process renderers (default on Linux, macOS and Windows): the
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
#[cfg(any(test, target_os = "linux", target_os = "macos", target_os = "android", windows))]
pub(crate) mod embedding;
#[cfg(any(test, target_os = "android"))]
#[path = "android/recovery.rs"]
pub(crate) mod recovery;
#[cfg(any(test, target_os = "android"))]
#[path = "android/avc.rs"]
pub(crate) mod avc;
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(crate) mod orb_parser;

// Out-of-process renderers (socketpairs on Unix, named pipes on Windows):
// the transport and shared memory primitives, the browser side (`host`) and
// the renderer process (`renderer`).
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
#[cfg_attr(windows, path = "windows/transport.rs")]
pub mod transport;
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
#[cfg_attr(windows, path = "windows/shm.rs")]
#[cfg_attr(target_os = "android", path = "android/shm.rs")]
pub mod shm;
#[cfg(target_os = "macos")]
mod pixel_chunks;
#[cfg(any(target_os = "linux", target_os = "android", target_os = "macos", windows))]
mod tile_pool;
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
#[cfg_attr(windows, path = "windows/child.rs")]
#[cfg_attr(target_os = "android", path = "android/child.rs")]
pub mod child;
// WebGL drawn by a process with the GPU. Only Android starts one, and only
// when told to; the rest is built where its tests run.
#[cfg(any(target_os = "android", all(test, unix)))]
pub(crate) mod gpu;
#[cfg(any(target_os = "android", all(test, unix)))]
pub(crate) mod gpu_link;
#[cfg(target_os = "android")]
#[path = "android/gpu_process.rs"]
pub(crate) mod gpu_process;
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
pub mod policy;
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
mod media;
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
mod fonts;
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
pub mod host;
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
pub mod renderer;

/// Configured renderer mode shown in the GUI, session report and start-up log.
pub fn mode_description() -> String {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    return host::mode_description();
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android", windows)))]
    "Off (this platform uses content threads)".into()
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android"))]
use std::os::fd::OwnedFd;
#[cfg(windows)]
use std::os::windows::io::OwnedHandle as OwnedFd;
