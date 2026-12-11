//! GL contexts through `glutin`: one for a window (EGL on Android and
//! Linux, CGL on macOS, WGL or EGL on Windows) and a surfaceless one for
//! the headless harness and the tests.

use std::num::NonZeroU32;

use glutin::config::{Config, ConfigTemplateBuilder, GlConfig};
use glutin::context::{ContextApi, ContextAttributesBuilder, NotCurrentContext, NotCurrentGlContext, PossiblyCurrentContext, PossiblyCurrentGlContext, Version};
use glutin::display::{Display, DisplayApiPreference, GlDisplay};
use glutin::surface::{GlSurface, Surface, SurfaceAttributesBuilder, SwapInterval, WindowSurface};
use winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use winit::window::Window;

use super::gl::{GlBackend, NoSurface, SurfaceOps};

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn preference(_window: Option<RawWindowHandle>) -> DisplayApiPreference {
    #[cfg(target_os = "macos")]
    return DisplayApiPreference::Cgl;
    #[cfg(windows)]
    return DisplayApiPreference::WglThenEgl(_window);
    #[cfg(not(any(target_os = "macos", windows)))]
    return DisplayApiPreference::Egl;
}

/// Pick the config with the fewest samples (no multisampling needed).
fn pick_config(display: &Display, template: glutin::config::ConfigTemplate) -> Result<Config, String> {
    let configs = unsafe { display.find_configs(template) }.map_err(err)?;
    configs.reduce(|a, b| if b.num_samples() < a.num_samples() { b } else { a }).ok_or_else(|| "no GL configuration".to_string())
}

fn apis() -> Vec<ContextApi> {
    let es = ContextApi::Gles(Some(Version::new(3, 0)));
    if cfg!(target_os = "android") {
        vec![es]
    } else {
        vec![ContextApi::OpenGl(Some(Version::new(3, 3))), es]
    }
}

fn create_context(display: &Display, config: &Config, window: Option<RawWindowHandle>) -> Result<NotCurrentContext, String> {
    let mut last = String::from("no context API");
    for api in apis() {
        let attrs = ContextAttributesBuilder::new().with_context_api(api).build(window);
        match unsafe { display.create_context(config, &attrs) } {
            Ok(c) => return Ok(c),
            Err(e) => last = err(e),
        }
    }
    Err(last)
}

fn load(display: &Display) -> glow::Context {
    unsafe { glow::Context::from_loader_function_cstr(|s| display.get_proc_address(s)) }
}

struct WindowGl {
    context: PossiblyCurrentContext,
    /// None once released.
    surface: Option<Surface<WindowSurface>>,
}

impl SurfaceOps for WindowGl {
    fn resize(&mut self, width: u32, height: u32) {
        if let (Some(w), Some(h), Some(s)) = (NonZeroU32::new(width), NonZeroU32::new(height), &self.surface) {
            s.resize(&self.context, w, h);
        }
    }

    fn swap(&mut self) -> Result<(), String> {
        let s = self.surface.as_ref().ok_or("no surface")?;
        s.swap_buffers(&self.context).map_err(err)
    }

    fn make_current(&mut self) -> Result<(), String> {
        let s = self.surface.as_ref().ok_or("no surface")?;
        self.context.make_current(s).map_err(err)
    }

    fn release(&mut self) {
        // The context is destroyed (by its drop) only once it is no longer
        // current, and the EGL surface before the native window goes.
        let _ = self.context.make_not_current_in_place();
        self.surface = None;
    }
}

/// A GL backend drawing into `window` (`size` physical px), vsync on.
pub fn create_for_window(window: &Window, size: (u32, u32)) -> Result<GlBackend, String> {
    let raw_display = window.display_handle().map_err(err)?.as_raw();
    let raw_window = window.window_handle().map_err(err)?.as_raw();
    let (w, h) = (NonZeroU32::new(size.0).ok_or("empty window")?, NonZeroU32::new(size.1).ok_or("empty window")?);
    let display = unsafe { Display::new(raw_display, preference(Some(raw_window))) }.map_err(err)?;
    let template = ConfigTemplateBuilder::new().compatible_with_native_window(raw_window).build();
    let config = pick_config(&display, template)?;
    let not_current = create_context(&display, &config, Some(raw_window))?;
    let attrs = SurfaceAttributesBuilder::<WindowSurface>::new().build(raw_window, w, h);
    let surface = unsafe { display.create_window_surface(&config, &attrs) }.map_err(err)?;
    let context = not_current.make_current(&surface).map_err(err)?;
    if let Err(e) = surface.set_swap_interval(&context, SwapInterval::Wait(NonZeroU32::MIN)) {
        eprintln!("rh_gpu could not enable vsync: {e}");
    }
    let gl = load(&display);
    GlBackend::new(gl, Box::new(WindowGl { context, surface: Some(surface) }), None)
}

fn headless_display() -> RawDisplayHandle {
    use winit::raw_window_handle as rwh;
    #[cfg(target_os = "macos")]
    return RawDisplayHandle::AppKit(rwh::AppKitDisplayHandle::new());
    #[cfg(target_os = "android")]
    return RawDisplayHandle::Android(rwh::AndroidDisplayHandle::new());
    #[cfg(windows)]
    return RawDisplayHandle::Windows(rwh::WindowsDisplayHandle::new());
    #[cfg(not(any(target_os = "macos", target_os = "android", windows)))]
    return RawDisplayHandle::Xlib(rwh::XlibDisplayHandle::new(None, 0));
}

/// Make the context current without a surface (the render target is an
/// offscreen framebuffer).
fn make_surfaceless(context: NotCurrentContext) -> Result<Box<dyn std::any::Any>, String> {
    #[allow(unreachable_patterns)]
    match context {
        #[cfg(target_os = "macos")]
        NotCurrentContext::Cgl(c) => c.make_current_surfaceless().map(|c| Box::new(c) as Box<dyn std::any::Any>).map_err(err),
        #[cfg(not(target_os = "macos"))]
        NotCurrentContext::Egl(c) => c.make_current_surfaceless().map(|c| Box::new(c) as Box<dyn std::any::Any>).map_err(err),
        _ => Err("surfaceless contexts are not supported here".to_string()),
    }
}

/// A GL backend rendering into an offscreen `size` framebuffer, without a
/// window (headless harness, tests). Fails if no context can be made.
pub fn create_offscreen(size: (u32, u32)) -> Result<GlBackend, String> {
    let display = unsafe { Display::new(headless_display(), preference(None)) }.map_err(err)?;
    let config = pick_config(&display, ConfigTemplateBuilder::new().build())?;
    let not_current = create_context(&display, &config, None)?;
    let keep = make_surfaceless(not_current)?;
    let gl = load(&display);
    GlBackend::new(gl, Box::new(NoSurface(keep)), Some(size))
}
