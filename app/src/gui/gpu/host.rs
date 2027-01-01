//! Desktop GL contexts through `glutin` (CGL on macOS, EGL or GLX on Linux):
//! a surfaceless one for the correctness harness and the bench, and one for
//! a window for the desktop presenter. Android has its own (`egl.rs`).

use glutin::config::{Config, ConfigTemplateBuilder, GlConfig};
use glutin::context::{ContextApi, ContextAttributesBuilder, NotCurrentContext, Version};
use glutin::display::{Display, DisplayApiPreference, GlDisplay};

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub(super) fn preference(_window: Option<winit::raw_window_handle::RawWindowHandle>) -> DisplayApiPreference {
    #[cfg(target_os = "macos")]
    return DisplayApiPreference::Cgl;
    #[cfg(windows)]
    // No EGL: Windows has none of its own, and only its libraries are loaded.
    return DisplayApiPreference::Wgl(_window);
    #[cfg(not(any(target_os = "macos", windows)))]
    return DisplayApiPreference::Egl;
}

/// Pick the configuration with the fewest samples (no multisampling needed).
pub(super) fn pick_config(display: &Display, template: glutin::config::ConfigTemplate) -> Result<Config, String> {
    let configs = unsafe { display.find_configs(template) }.map_err(err)?;
    configs.reduce(|a, b| if b.num_samples() < a.num_samples() { b } else { a }).ok_or_else(|| "no GL configuration".to_string())
}

/// The context APIs to try, best first: desktop GL core (4.1 is what macOS
/// offers), then OpenGL ES 3.
pub(super) fn context_apis() -> [ContextApi; 3] {
    [ContextApi::OpenGl(Some(Version::new(4, 1))), ContextApi::OpenGl(Some(Version::new(3, 3))), ContextApi::Gles(Some(Version::new(3, 0)))]
}

pub(super) fn create_context(display: &Display, config: &Config, window: Option<winit::raw_window_handle::RawWindowHandle>) -> Result<NotCurrentContext, String> {
    let mut last = String::from("no context API");
    for api in context_apis() {
        let attrs = ContextAttributesBuilder::new().with_context_api(api).build(window);
        match unsafe { display.create_context(config, &attrs) } {
            Ok(c) => return Ok(c),
            Err(e) => last = err(e),
        }
    }
    Err(last)
}

pub(super) fn load(display: &Display) -> glow::Context {
    // SAFETY: the loader returns the addresses of the functions of the context that is current on this thread.
    unsafe { glow::Context::from_loader_function_cstr(|s| display.get_proc_address(s)) }
}

/// A context that is current on the creating thread, without a surface.
/// Dropping it destroys the context.
pub struct Offscreen {
    pub gl: Option<glow::Context>,
    _context: Box<dyn std::any::Any>,
    _display: Option<Display>,
}

impl Offscreen {
    /// Take the `glow` context (once).
    pub fn take_gl(&mut self) -> glow::Context {
        self.gl.take().expect("taken once")
    }
}

/// A raw CGL context, current on the creating thread. Plain CGL (not the
/// AppKit based `NSOpenGLContext` that glutin makes) has no main-thread
/// requirement, which the test harness (tests run on spawned threads) needs.
#[cfg(target_os = "macos")]
struct CglContext(cgl::CGLContextObj);

#[cfg(target_os = "macos")]
impl Drop for CglContext {
    fn drop(&mut self) {
        // SAFETY: the context was made by `CGLCreateContext` and is destroyed once.
        unsafe {
            cgl::CGLSetCurrentContext(std::ptr::null_mut());
            cgl::CGLDestroyContext(self.0);
        }
    }
}

#[cfg(target_os = "macos")]
fn cgl_offscreen() -> Result<Offscreen, String> {
    use cgl::*;
    // OpenGL profile versions: 0x4100 is 4.1 core, 0x3200 is 3.2 core.
    // Attribute sets, best first: a hardware renderer; any renderer (a
    // session without a window server may have only the software one);
    // the generic software renderer (kCGLRendererGenericFloatID).
    let mut last = String::new();
    for set in 0..3 {
        for profile in [0x4100, 0x3200] {
            let mut attrs = vec![kCGLPFAOpenGLProfile, profile, kCGLPFAColorSize, 24];
            match set {
                0 => attrs.push(kCGLPFAAccelerated),
                1 => {}
                _ => attrs.extend([kCGLPFARendererID, 0x0002_0400]),
            }
            attrs.push(0);
            let mut pf: CGLPixelFormatObj = std::ptr::null_mut();
            let mut n: GLint = 0;
            // SAFETY: plain CGL calls with a zero terminated attribute list and valid out pointers; the context is owned by `CglContext`.
            unsafe {
                let e = CGLChoosePixelFormat(attrs.as_ptr(), &mut pf, &mut n);
                if e != 0 || pf.is_null() {
                    last = format!("pixel format error {e} (set {set}, profile 0x{profile:x})");
                    continue;
                }
                let mut ctx: CGLContextObj = std::ptr::null_mut();
                let e = CGLCreateContext(pf, std::ptr::null_mut(), &mut ctx);
                CGLReleasePixelFormat(pf);
                if e != 0 || ctx.is_null() {
                    last = format!("context error {e} (set {set}, profile 0x{profile:x})");
                    continue;
                }
                let ctx = CglContext(ctx);
                if CGLSetCurrentContext(ctx.0) != 0 {
                    last = "could not make the context current".to_string();
                    continue;
                }
                let loader = |name: &std::ffi::CStr| libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) as *const std::ffi::c_void;
                return Ok(Offscreen { gl: Some(glow::Context::from_loader_function_cstr(loader)), _context: Box::new(ctx), _display: None });
            }
        }
    }
    Err(format!("no CGL context: {last}"))
}

/// Surfaceless EGL (Mesa: `EGL_PLATFORM_SURFACELESS_MESA`, llvmpipe when there
/// is no GPU), loaded with `dlopen` so that nothing depends on a display or
/// on an X server. `RH_GPU_HOST_API=es` asks for OpenGL ES 3.0 (the
/// `#version 300 es` shaders of Android) instead of desktop GL 3.3 core.
#[cfg(all(unix, not(target_os = "macos")))]
struct EglContext {
    display: *mut std::ffi::c_void,
    context: *mut std::ffi::c_void,
    destroy: unsafe extern "C" fn(*mut std::ffi::c_void, *mut std::ffi::c_void) -> u32,
    make_current: unsafe extern "C" fn(*mut std::ffi::c_void, *mut std::ffi::c_void, *mut std::ffi::c_void, *mut std::ffi::c_void) -> u32,
}

#[cfg(all(unix, not(target_os = "macos")))]
impl Drop for EglContext {
    fn drop(&mut self) {
        // SAFETY: the context was created on this display and is destroyed once.
        unsafe {
            (self.make_current)(self.display, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
            (self.destroy)(self.display, self.context);
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn egl_offscreen() -> Result<Offscreen, String> {
    use std::ffi::{c_void, CStr};
    type Ptr = *mut c_void;
    // SAFETY: dlopen/dlsym of the system EGL; every function is called with the signature the EGL specification gives it.
    unsafe {
        let lib = libc::dlopen(c"libEGL.so.1".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
        if lib.is_null() {
            return Err("libEGL.so.1 not found".into());
        }
        let sym = |name: &CStr| -> Result<*mut c_void, String> {
            let p = libc::dlsym(lib, name.as_ptr());
            if p.is_null() { Err(format!("{} missing", name.to_string_lossy())) } else { Ok(p) }
        };
        let get_platform_display: unsafe extern "C" fn(u32, Ptr, *const isize) -> Ptr = std::mem::transmute(sym(c"eglGetPlatformDisplay")?);
        let initialize: unsafe extern "C" fn(Ptr, *mut i32, *mut i32) -> u32 = std::mem::transmute(sym(c"eglInitialize")?);
        let bind_api: unsafe extern "C" fn(u32) -> u32 = std::mem::transmute(sym(c"eglBindAPI")?);
        let choose_config: unsafe extern "C" fn(Ptr, *const i32, *mut Ptr, i32, *mut i32) -> u32 = std::mem::transmute(sym(c"eglChooseConfig")?);
        let create_context: unsafe extern "C" fn(Ptr, Ptr, Ptr, *const i32) -> Ptr = std::mem::transmute(sym(c"eglCreateContext")?);
        let make_current: unsafe extern "C" fn(Ptr, Ptr, Ptr, Ptr) -> u32 = std::mem::transmute(sym(c"eglMakeCurrent")?);
        let destroy: unsafe extern "C" fn(Ptr, Ptr) -> u32 = std::mem::transmute(sym(c"eglDestroyContext")?);
        let get_proc: unsafe extern "C" fn(*const std::ffi::c_char) -> *const c_void = std::mem::transmute(sym(c"eglGetProcAddress")?);
        // EGL_PLATFORM_SURFACELESS_MESA
        let display = get_platform_display(0x31DD, std::ptr::null_mut(), std::ptr::null());
        if display.is_null() {
            return Err("no surfaceless EGL display".into());
        }
        let (mut major, mut minor) = (0, 0);
        if initialize(display, &mut major, &mut minor) == 0 {
            return Err("eglInitialize failed".into());
        }
        let es = std::env::var("RH_GPU_HOST_API").as_deref() == Ok("es");
        // EGL_OPENGL_ES_API / EGL_OPENGL_API; renderable bits EGL_OPENGL_ES3_BIT / EGL_OPENGL_BIT.
        if bind_api(if es { 0x30A0 } else { 0x30A2 }) == 0 {
            return Err("eglBindAPI failed".into());
        }
        let config_attrs = [0x3040, if es { 0x40 } else { 0x08 }, 0x3033, 0x0001, 0x3038]; // RENDERABLE_TYPE, SURFACE_TYPE = PBUFFER_BIT, NONE
        let (mut config, mut n): (Ptr, i32) = (std::ptr::null_mut(), 0);
        if choose_config(display, config_attrs.as_ptr(), &mut config, 1, &mut n) == 0 || n == 0 {
            return Err("no EGL configuration".into());
        }
        let ctx_attrs: [i32; 9] = if es {
            [0x3098, 3, 0x30FB, 0, 0x3038, 0, 0, 0, 0] // CONTEXT_MAJOR_VERSION, CONTEXT_MINOR_VERSION, NONE
        } else {
            [0x3098, 3, 0x30FB, 3, 0x30FD, 1, 0x3038, 0, 0] // + CONTEXT_OPENGL_PROFILE_MASK = CORE_PROFILE_BIT
        };
        let context = create_context(display, config, std::ptr::null_mut(), ctx_attrs.as_ptr());
        if context.is_null() {
            return Err("eglCreateContext failed".into());
        }
        let ctx = EglContext { display, context, destroy, make_current };
        if make_current(display, std::ptr::null_mut(), std::ptr::null_mut(), context) == 0 {
            return Err("surfaceless eglMakeCurrent failed".into());
        }
        let gl = glow::Context::from_loader_function_cstr(|name| get_proc(name.as_ptr()));
        Ok(Offscreen { gl: Some(gl), _context: Box::new(ctx), _display: None })
    }
}

/// Make a surfaceless context current on this thread. Fails (a message) where
/// no GL is available: callers skip their GL work then.
pub fn offscreen() -> Result<Offscreen, String> {
    #[cfg(target_os = "macos")]
    return cgl_offscreen();
    #[cfg(all(unix, not(target_os = "macos")))]
    return egl_offscreen();
    #[cfg(not(unix))]
    return Err("no offscreen context on this platform".to_string());
}
