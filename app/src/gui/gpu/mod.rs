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
mod video;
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
pub(super) fn android_property(name: &str) -> Option<String> {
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

/// What the debug hook forces to fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailKind {
    /// Presenter creation fails.
    Init,
    /// The buffer swap fails.
    Swap,
    /// The context is lost at present (context released).
    Ctx,
}

/// Parse `RH_GPU_FAIL` / `debug.rabbithole.gpu_fail`.
pub fn parse_fail(value: &str) -> Option<FailKind> {
    match value.trim() {
        "init" => Some(FailKind::Init),
        "swap" => Some(FailKind::Swap),
        "ctx" => Some(FailKind::Ctx),
        _ => None,
    }
}

/// The failure to force right now, read at every call (so it can be set
/// while the app runs): env `RH_GPU_FAIL`, on Android the property
/// `debug.rabbithole.gpu_fail`, values `init`, `swap`, `ctx`.
pub fn fail_kind() -> Option<FailKind> {
    let env = std::env::var("RH_GPU_FAIL").ok();
    env.as_deref().and_then(parse_fail).or_else(|| android_property("debug.rabbithole.gpu_fail").as_deref().and_then(parse_fail))
}

/// How many times the GPU may be started again after it failed (at the
/// next `resumed`); then the session stays on software.
pub const MAX_RETRIES: u32 = 2;

/// Counts GPU failures of a session.
#[derive(Debug, Default, Clone)]
pub struct Retry {
    failures: u32,
}

impl Retry {
    /// May the GPU be started (first time, or one of the retries)?
    pub fn allowed(&self) -> bool {
        self.failures <= MAX_RETRIES
    }
    pub fn failed(&mut self) {
        self.failures += 1;
    }
}

/// Something that tells a tab's content whether the UI composites on the
/// GPU (`ToContent::Compositor`; it reaches renderer processes through the
/// IPC codec like any message).
pub trait CompositorSink {
    fn set_compositor(&self, on: bool);
}

/// The presenter went away (failed or lost): count it and tell every
/// content thread to paint in software again.
pub fn presenter_failed<S: CompositorSink>(retry: &mut Retry, sinks: impl IntoIterator<Item = S>) {
    retry.failed();
    for s in sinks {
        s.set_compositor(false);
    }
    if !retry.allowed() {
        log("giving up on the GPU for this session");
    }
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
        if fail_kind() == Some(FailKind::Init) {
            return Err("forced init failure".to_string());
        }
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
