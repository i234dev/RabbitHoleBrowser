//! A raw EGL binding for an offscreen OpenGL ES 3 context: no window, and a
//! 1x1 pbuffer only where the driver cannot make a context current without a
//! surface. Android links `libEGL` (part of the NDK sysroot); Linux loads it at
//! run time, so a build never depends on a GL stack. Elsewhere there is none.

use std::ffi::{c_char, c_void, CStr};

type Display = *mut c_void;
type Config = *mut c_void;
type Handle = *mut c_void;
type Surface = *mut c_void;

const NONE: *mut c_void = std::ptr::null_mut();

const EGL_TRUE: u32 = 1;
const EGL_NONE: i32 = 0x3038;
const EGL_EXTENSIONS: i32 = 0x3055;
const EGL_SURFACE_TYPE: i32 = 0x3033;
const EGL_PBUFFER_BIT: i32 = 0x1;
const EGL_RENDERABLE_TYPE: i32 = 0x3040;
const EGL_OPENGL_ES3_BIT: i32 = 0x40;
const EGL_OPENGL_ES2_BIT: i32 = 0x4;
const EGL_RED_SIZE: i32 = 0x3024;
const EGL_GREEN_SIZE: i32 = 0x3023;
const EGL_BLUE_SIZE: i32 = 0x3022;
const EGL_ALPHA_SIZE: i32 = 0x3021;
const EGL_WIDTH: i32 = 0x3057;
const EGL_HEIGHT: i32 = 0x3056;
const EGL_CONTEXT_CLIENT_VERSION: i32 = 0x3098;
const EGL_OPENGL_ES_API: u32 = 0x30A0;
const EGL_CONTEXT_ROBUST_ACCESS_EXT: i32 = 0x30BF;
const EGL_CONTEXT_RESET_STRATEGY_EXT: i32 = 0x3138;
const EGL_LOSE_CONTEXT_ON_RESET_EXT: i32 = 0x31BF;

/// The entry points used, however they were found.
#[derive(Clone, Copy)]
struct Api {
    get_display: unsafe extern "C" fn(*mut c_void) -> Display,
    initialize: unsafe extern "C" fn(Display, *mut i32, *mut i32) -> u32,
    query_string: unsafe extern "C" fn(Display, i32) -> *const c_char,
    choose_config: unsafe extern "C" fn(Display, *const i32, *mut Config, i32, *mut i32) -> u32,
    bind_api: unsafe extern "C" fn(u32) -> u32,
    create_context: unsafe extern "C" fn(Display, Config, Handle, *const i32) -> Handle,
    create_pbuffer: unsafe extern "C" fn(Display, Config, *const i32) -> Surface,
    make_current: unsafe extern "C" fn(Display, Surface, Surface, Handle) -> u32,
    current_context: unsafe extern "C" fn() -> Handle,
    destroy_surface: unsafe extern "C" fn(Display, Surface) -> u32,
    destroy_context: unsafe extern "C" fn(Display, Handle) -> u32,
    get_error: unsafe extern "C" fn() -> i32,
    get_proc_address: unsafe extern "C" fn(*const c_char) -> *const c_void,
}

#[cfg(any(target_os = "android", target_os = "linux"))]
mod dl {
    use std::ffi::{c_char, c_int, c_void, CStr};
    extern "C" {
        fn dlopen(file: *const c_char, mode: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    }
    const RTLD_NOW: c_int = 2;
    pub fn open(name: &CStr) -> Option<*mut c_void> {
        // SAFETY: a NUL terminated name; the library stays loaded for the
        // life of the process.
        let h = unsafe { dlopen(name.as_ptr(), RTLD_NOW) };
        (!h.is_null()).then_some(h)
    }
    pub fn symbol(handle: *mut c_void, name: &CStr) -> *const c_void {
        // SAFETY: a handle dlopen returned and a NUL terminated name.
        unsafe { dlsym(handle, name.as_ptr()) }
    }
}

#[cfg(target_os = "android")]
fn load() -> Result<Api, String> {
    #[link(name = "EGL")]
    extern "C" {
        fn eglGetDisplay(native: *mut c_void) -> Display;
        fn eglInitialize(d: Display, major: *mut i32, minor: *mut i32) -> u32;
        fn eglQueryString(d: Display, name: i32) -> *const c_char;
        fn eglChooseConfig(d: Display, attribs: *const i32, configs: *mut Config, size: i32, num: *mut i32) -> u32;
        fn eglBindAPI(api: u32) -> u32;
        fn eglCreateContext(d: Display, cfg: Config, share: Handle, attribs: *const i32) -> Handle;
        fn eglCreatePbufferSurface(d: Display, cfg: Config, attribs: *const i32) -> Surface;
        fn eglMakeCurrent(d: Display, draw: Surface, read: Surface, ctx: Handle) -> u32;
        fn eglGetCurrentContext() -> Handle;
        fn eglDestroySurface(d: Display, s: Surface) -> u32;
        fn eglDestroyContext(d: Display, c: Handle) -> u32;
        fn eglGetError() -> i32;
        fn eglGetProcAddress(name: *const c_char) -> *const c_void;
    }
    Ok(Api {
        get_display: eglGetDisplay,
        initialize: eglInitialize,
        query_string: eglQueryString,
        choose_config: eglChooseConfig,
        bind_api: eglBindAPI,
        create_context: eglCreateContext,
        create_pbuffer: eglCreatePbufferSurface,
        make_current: eglMakeCurrent,
        current_context: eglGetCurrentContext,
        destroy_surface: eglDestroySurface,
        destroy_context: eglDestroyContext,
        get_error: eglGetError,
        get_proc_address: eglGetProcAddress,
    })
}

#[cfg(target_os = "linux")]
fn load() -> Result<Api, String> {
    let lib = dl::open(c"libEGL.so.1").ok_or("not available: no libEGL.so.1")?;
    macro_rules! get {
        ($name:literal) => {{
            let p = dl::symbol(lib, $name);
            if p.is_null() {
                return Err(format!("not available: libEGL lacks {:?}", $name));
            }
            // SAFETY: the symbol of that name in libEGL has the signature the
            // field it fills declares (EGL 1.4).
            unsafe { std::mem::transmute::<*const c_void, _>(p) }
        }};
    }
    Ok(Api {
        get_display: get!(c"eglGetDisplay"),
        initialize: get!(c"eglInitialize"),
        query_string: get!(c"eglQueryString"),
        choose_config: get!(c"eglChooseConfig"),
        bind_api: get!(c"eglBindAPI"),
        create_context: get!(c"eglCreateContext"),
        create_pbuffer: get!(c"eglCreatePbufferSurface"),
        make_current: get!(c"eglMakeCurrent"),
        current_context: get!(c"eglGetCurrentContext"),
        destroy_surface: get!(c"eglDestroySurface"),
        destroy_context: get!(c"eglDestroyContext"),
        get_error: get!(c"eglGetError"),
        get_proc_address: get!(c"eglGetProcAddress"),
    })
}

#[cfg(not(any(target_os = "android", target_os = "linux")))]
fn load() -> Result<Api, String> {
    Err("not available on this system".into())
}

/// One display connection, one context, and the pbuffer if one was needed. The
/// display is never terminated: the process shares it with the presenter.
pub(crate) struct Egl {
    api: Api,
    display: Display,
    context: Handle,
    surface: Surface,
    #[cfg_attr(not(any(target_os = "android", target_os = "linux")), allow(dead_code))]
    gles: *mut c_void,
    /// The context was created robust, losing itself on a reset.
    pub robust: bool,
    pub surfaceless: bool,
}

fn has(list: &str, name: &str) -> bool {
    list.split_ascii_whitespace().any(|e| e == name)
}

impl Egl {
    /// A new ES 3 context, current on the calling thread.
    pub fn new() -> Result<Egl, String> {
        let api = load()?;
        #[cfg(any(target_os = "android", target_os = "linux"))]
        let gles = {
            let names: [&CStr; 2] = [c"libGLESv2.so.2", c"libGLESv2.so"];
            names.iter().find_map(|n| dl::open(n)).unwrap_or(NONE)
        };
        #[cfg(not(any(target_os = "android", target_os = "linux")))]
        let gles = NONE;
        // SAFETY: plain EGL calls with valid out pointers and NONE-terminated
        // attribute lists.
        unsafe {
            let error = |what: &str| format!("{what} failed (0x{:x})", (api.get_error)());
            let display = (api.get_display)(NONE);
            if display.is_null() {
                return Err(error("eglGetDisplay"));
            }
            let (mut major, mut minor) = (0, 0);
            if (api.initialize)(display, &mut major, &mut minor) != EGL_TRUE {
                return Err(error("eglInitialize"));
            }
            if (api.bind_api)(EGL_OPENGL_ES_API) != EGL_TRUE {
                return Err(error("eglBindAPI"));
            }
            let extensions = (api.query_string)(display, EGL_EXTENSIONS);
            let extensions = if extensions.is_null() { String::new() } else { CStr::from_ptr(extensions).to_string_lossy().into_owned() };
            let surfaceless = has(&extensions, "EGL_KHR_surfaceless_context");
            let surface_bit = if surfaceless { 0 } else { EGL_PBUFFER_BIT };
            let mut config: Config = NONE;
            let found = [EGL_OPENGL_ES3_BIT, EGL_OPENGL_ES2_BIT].into_iter().any(|renderable| {
                let attribs = [EGL_SURFACE_TYPE, surface_bit, EGL_RENDERABLE_TYPE, renderable, EGL_RED_SIZE, 8, EGL_GREEN_SIZE, 8, EGL_BLUE_SIZE, 8, EGL_ALPHA_SIZE, 8, EGL_NONE];
                let mut n = 0;
                (api.choose_config)(display, attribs.as_ptr(), &mut config, 1, &mut n) == EGL_TRUE && n > 0
            });
            if !found {
                return Err("no EGL configuration for OpenGL ES 3".into());
            }
            let mut context = NONE;
            let mut robust = false;
            if has(&extensions, "EGL_EXT_create_context_robustness") {
                let attribs = [EGL_CONTEXT_CLIENT_VERSION, 3, EGL_CONTEXT_ROBUST_ACCESS_EXT, 1, EGL_CONTEXT_RESET_STRATEGY_EXT, EGL_LOSE_CONTEXT_ON_RESET_EXT, EGL_NONE];
                context = (api.create_context)(display, config, NONE, attribs.as_ptr());
                robust = !context.is_null();
                if !robust {
                    (api.get_error)();
                }
            }
            if context.is_null() {
                let attribs = [EGL_CONTEXT_CLIENT_VERSION, 3, EGL_NONE];
                context = (api.create_context)(display, config, NONE, attribs.as_ptr());
            }
            if context.is_null() {
                return Err(error("eglCreateContext (ES 3)"));
            }
            let mut egl = Egl { api, display, context, surface: NONE, gles, robust, surfaceless };
            if !surfaceless {
                let attribs = [EGL_WIDTH, 1, EGL_HEIGHT, 1, EGL_NONE];
                egl.surface = (api.create_pbuffer)(display, config, attribs.as_ptr());
                if egl.surface.is_null() {
                    return Err(error("eglCreatePbufferSurface"));
                }
            }
            if !egl.make_current() {
                return Err(error("eglMakeCurrent"));
            }
            Ok(egl)
        }
    }

    /// Makes the context current here, if it is not. Several devices may live
    /// on one thread.
    pub fn make_current(&self) -> bool {
        // SAFETY: handles this value owns.
        unsafe {
            (self.api.current_context)() == self.context || (self.api.make_current)(self.display, self.surface, self.surface, self.context) == EGL_TRUE
        }
    }

    /// Address of a GL or extension function, null when there is none.
    pub fn proc_address(&self, name: &CStr) -> *const c_void {
        // Core functions first from the library: not every driver serves them
        // through eglGetProcAddress.
        #[cfg(any(target_os = "android", target_os = "linux"))]
        if !self.gles.is_null() {
            let p = dl::symbol(self.gles, name);
            if !p.is_null() {
                return p;
            }
        }
        // SAFETY: a NUL terminated name.
        unsafe { (self.api.get_proc_address)(name.as_ptr()) }
    }
}

impl Drop for Egl {
    fn drop(&mut self) {
        // SAFETY: handles this value owns. Destroying the context frees every
        // GL object made in it; a context current on another thread goes when
        // that thread lets it go.
        unsafe {
            if (self.api.current_context)() == self.context {
                (self.api.make_current)(self.display, NONE, NONE, NONE);
            }
            (self.api.destroy_context)(self.display, self.context);
            if !self.surface.is_null() {
                (self.api.destroy_surface)(self.display, self.surface);
            }
        }
    }
}
