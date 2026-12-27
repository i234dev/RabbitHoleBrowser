//! GPU presentation is on by default on Android and opt-in on desktop.
//! The software rasterizer paints the tiles. The GPU composes them with
//! overlays, embedded frames and the browser UI. For unsupported scenes
//! the CPU composes the window and the GPU presents it as a texture.
//!
//! Layers:
//! - `policy`: flag (setting / `RH_GPU` / `debug.rabbithole.gpu`), forced
//!   failures, retry counter. Pure.
//! - `backend` + `gl`: the drawing interface and its `glow` implementation;
//!   no window system code.
//! - `compositor`: frames as texture uploads by key plus quads with
//!   transform, opacity and clip. Tiles and layers use this API.
//! - `plan` + `window`: the dirty rectangle of the window canvas and the
//!   frame that shows it.
//! - `egl` + `engine` (Android): the context and surface, and the present
//!   thread's switch between GPU and CPU presenting with the fallback.
//! - `host` + `desktop`: presentation on desktop platforms.
#![allow(dead_code)]

pub mod backend;
pub mod blur;
mod blur_check;
pub mod compositor;
pub mod gl;
pub mod plan;
pub mod policy;
pub mod window;

// The scene plan, texture cache and their executor (pure, host-testable).
pub mod array_backend;
pub mod exec;
pub mod patch;
pub mod soft;
pub mod ui;
pub mod scene;
pub mod sprites;
pub mod tile_cache;
#[cfg(test)]
mod oracle;

#[cfg(not(target_os = "android"))]
pub mod host;
#[cfg(not(target_os = "android"))]
pub mod desktop;
#[cfg(target_os = "android")]
mod egl;
#[cfg(target_os = "android")]
pub mod engine;

pub use policy::{enabled, set_setting};

/// Log a GPU presenter event (logcat tag `RabbitHole` through the Android
/// logger, stderr elsewhere).
pub fn log(msg: &str) {
    #[cfg(target_os = "android")]
    log::info!("rh_gpu {msg}");
    #[cfg(not(target_os = "android"))]
    eprintln!("rh_gpu {msg}");
}
