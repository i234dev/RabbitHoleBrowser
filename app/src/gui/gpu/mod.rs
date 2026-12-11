//! GPU compositing (experimental, `RH_GPU_COMPOSITE=1`). See
//! `docs/gpu-compositing.md`.
//!
//! The software rasterizer still produces the page canvas and the layers.
//! This module uploads them as textures and composites scroll offsets,
//! fixed and sticky layers, layer transforms and opacity, and the chrome
//! on the GPU. With the flag off nothing here is initialised.

mod backend;
mod compositor;
mod config;
mod context;
mod gl;
mod overlay;
pub mod plan;
pub mod selftest;

#[cfg(test)]
mod tests;

use std::sync::OnceLock;

use rabbithole_engine::gfx::Canvas;
use winit::window::Window;

pub use backend::Backend;
pub use config::config;
pub use compositor::{Compositor, Scene};
pub use gl::GlBackend;
pub use overlay::recover_alpha;

/// The user asked for the GPU compositor: `RH_GPU_COMPOSITE=1`, and on
/// Android also the system property `debug.rabbithole.gpu_composite`
/// (`adb shell setprop`). Read once.
pub fn requested() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let env = std::env::var("RH_GPU_COMPOSITE").ok();
        plan::flag_enabled(env.as_deref(), android_property("debug.rabbithole.gpu_composite").as_deref())
    })
}

/// Extra diagnostics of the compositor path: `RH_GPU_TRACE=1`, on Android
/// the property `debug.rabbithole.gpu_trace`. Read once.
pub fn trace_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let env = std::env::var("RH_GPU_TRACE").ok();
        plan::flag_enabled(env.as_deref(), android_property("debug.rabbithole.gpu_trace").as_deref())
    })
}

/// Log `msg` when tracing is on, at most once a second per `key`.
pub fn trace(key: &'static str, msg: impl FnOnce() -> String) {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    static LAST: Mutex<Vec<(&'static str, Instant)>> = Mutex::new(Vec::new());
    if !trace_enabled() {
        return;
    }
    let Ok(mut last) = LAST.lock() else { return };
    let now = Instant::now();
    match last.iter_mut().find(|(k, _)| *k == key) {
        Some((_, t)) if now.duration_since(*t) < Duration::from_secs(1) => return,
        Some((_, t)) => *t = now,
        None => last.push((key, now)),
    }
    log(&format!("trace {key}: {}", msg()));
}

#[cfg(target_os = "android")]
fn android_property(name: &str) -> Option<String> {
    use std::ffi::{c_char, c_int, CStr, CString};
    extern "C" {
        fn __system_property_get(name: *const c_char, value: *mut c_char) -> c_int;
    }
    let mut buf = [0 as c_char; 92];
    let name = CString::new(name).ok()?;
    let n = unsafe { __system_property_get(name.as_ptr(), buf.as_mut_ptr()) };
    if n <= 0 {
        return None;
    }
    Some(unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy().into_owned())
}

#[cfg(not(target_os = "android"))]
fn android_property(_name: &str) -> Option<String> {
    None
}

/// Log a GPU presenter event once per call site (stderr, logcat through
/// the Android logger's stderr redirection).
pub fn log(msg: &str) {
    eprintln!("rh_gpu {msg}");
    #[cfg(target_os = "android")]
    log::info!("rh_gpu {msg}");
}

/// The window's GPU presenter.
pub struct Presenter {
    pub comp: Compositor<GlBackend>,
    /// Scratch canvas the overlays are painted onto over white.
    pub white: Canvas,
    /// Size of the surface, to resize it when the window does.
    surface_size: (u32, u32),
    pub description: String,
}

impl Presenter {
    /// Create the GL context and surface for `window` (`size` physical px).
    pub fn new(window: &Window, size: (u32, u32)) -> Result<Presenter, String> {
        let backend = context::create_for_window(window, size)?;
        let description = backend.description.clone();
        Ok(Presenter { comp: Compositor::new(backend), white: Canvas::new(1, 1), surface_size: size, description })
    }

    /// Keep the surface the size of the window.
    pub fn resize(&mut self, size: (u32, u32)) {
        if self.surface_size != size {
            self.surface_size = size;
            self.comp.backend.resize_surface(size.0, size.1);
        }
    }
}

/// A presenter without a window, for the harness and the tests.
pub fn offscreen(size: (u32, u32)) -> Result<Compositor<GlBackend>, String> {
    context::create_offscreen(size).map(Compositor::new)
}
