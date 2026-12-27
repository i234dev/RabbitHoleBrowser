//! The present thread's presenter: draws a frame with the GPU, or with the
//! CPU path when the GPU is off or has failed. Lives on the present thread
//! (the GL context is current there and nowhere else).
//!
//! Failure handling: a GPU error (context creation, shader, swap, lost
//! context) is logged, the GPU state is dropped (which destroys the
//! surface, so the CPU can lock the window again), and the frame is
//! presented by the CPU. The next frame tries the GPU again, up to
//! [`policy::MAX_RETRIES`] retries; after that the session stays on the CPU.

use std::ffi::c_void;
use std::time::{Duration, Instant};

use super::compositor::{Compositor, WINDOW_TEXTURE};
use super::egl::Egl;
use super::array_backend::ArrayBackend;
use super::exec::execute;
use super::gl::GlBackend;
use super::tile_cache::TileCache;
use super::ui::{cache_config, SceneJob};
use super::plan::{plan_bytes, window_upload};
use super::policy::{self, FailKind, InStep, Retry};
use super::window::{window_frame, WindowCanvas};
use super::log;
use crate::gui::android_present::{end_cpu, thread_cpu};
use crate::gui::present_damage::Damage;
use crate::gui::scrollstats::{self, C as Stat};

/// One painted frame for the window.
pub struct FrameInput<'a> {
    /// The live `ANativeWindow`.
    pub window: *mut c_void,
    pub canvas: &'a [u32],
    pub size: (usize, usize),
    pub full: (usize, usize),
    pub origin: (usize, usize),
    pub bg: u32,
    /// What differs from the frame shown before it (`None`: everything).
    pub dirty: Damage,
    /// The page the GPU draws itself (the canvas holds only the chrome).
    pub scene: Option<&'a SceneJob>,
}

/// The texture array and the cache of resident tiles.
struct SceneGl {
    array: ArrayBackend,
    cache: TileCache,
    last_scene: Instant,
}

struct Gpu {
    // Declared first: dropped before the context goes.
    scene: Option<SceneGl>,
    comp: Compositor<GlBackend>,
    egl: Egl,
}

impl Gpu {
    fn new(window: *mut c_void) -> Result<Gpu, String> {
        let mut egl = Egl::new()?;
        egl.bind_window(window)?;
        // SAFETY: the loader returns addresses of GL functions of the context made current above, on this thread.
        let gl = unsafe { glow::Context::from_loader_function_cstr(|name| egl.proc_address(name)) };
        let backend = GlBackend::new(gl)?;
        log(&format!("presenter ready: {}", backend.description));
        Ok(Gpu { scene: None, comp: Compositor::new(backend), egl })
    }
}

impl Gpu {
    /// Draw the page of `job` over the window texture just uploaded.
    fn scene_pass(&mut self, job: &SceneJob, inp: &FrameInput) -> Result<(), String> {
        let current = self.scene.as_ref().map_or(0, |s| s.cache.config().capacity_slots);
        let cfg = cache_config().for_scene(job.plan.needed.pinned(), current);
        if let Some(sc) = self.scene.as_mut() {
            sc.array.resize(&self.comp.backend, &mut sc.cache, cfg.capacity_slots)?;
            sc.last_scene = Instant::now();
        } else {
            let mut array = ArrayBackend::new(&self.comp.backend, cfg.capacity_slots as u32)?;
            super::blur::try_out(&mut array, &mut self.comp.backend);
            log(&format!("tile array ready: {} slices", cfg.capacity_slots));
            self.scene = Some(SceneGl { array, cache: TileCache::new(cfg), last_scene: Instant::now() });
        }
        let window = self.comp.texture_id(WINDOW_TEXTURE).map(|id| self.comp.backend.raw_texture(id));
        let sc = self.scene.as_mut().expect("created above");
        let mut pass = sc.array.frame(&self.comp.backend, (inp.full.0 as u32, inp.full.1 as u32), (inp.origin.0 as i32, inp.origin.1 as i32), window);
        let st = execute(&mut sc.cache, &job.plan, job.epoch, &mut pass).map_err(|e| format!("tile cache: {e:?}"))?;
        if let Some(e) = pass.take_error() {
            // (This frame went out without its filtered boxes; the next plans leave them to the CPU.)
            super::blur::failed(&e);
        }
        scrollstats::add(Stat::UiGpuUploads, st.uploads as u64);
        scrollstats::add(Stat::UiGpuUpBytes, st.upload_bytes as u64);
        scrollstats::add(Stat::UiGpuPartUp, st.part_uploads as u64);
        scrollstats::add(Stat::UiGpuPartBytes, st.part_bytes as u64);
        scrollstats::add(Stat::UiGpuDraws, st.draws as u64);
        scrollstats::add(Stat::UiGpuBinds, st.binds as u64);
        scrollstats::count(Stat::UiGpuFrames);
        {
            use super::ui::counters::*;
            use std::sync::atomic::Ordering::Relaxed;
            GPU_FRAMES.fetch_add(1, Relaxed);
            UPLOADS.fetch_add(st.uploads as u64, Relaxed);
            UPLOAD_BYTES.fetch_add(st.upload_bytes as u64, Relaxed);
            DRAWS.fetch_add(st.draws as u64, Relaxed);
            BINDS.fetch_add(st.binds as u64, Relaxed);
        }
        Ok(())
    }
}

pub struct Engine {
    gpu: Option<Gpu>,
    retry: Retry,
    step: InStep,
    /// Window size of the last GPU frame.
    last_full: Option<(usize, usize)>,
    /// The window the CPU path has locked. A window the CPU has locked stays
    /// connected to it (there is no way to disconnect from here), and EGL
    /// cannot make a surface for it (`EGL_BAD_ALLOC`). The GPU is tried again
    /// when the window is replaced (the app comes back from the background).
    cpu_window: *mut c_void,
}

impl Default for Engine {
    fn default() -> Engine {
        Engine { gpu: None, retry: Retry::default(), step: InStep::default(), last_full: None, cpu_window: std::ptr::null_mut() }
    }
}

impl Engine {
    /// Present `inp`. `want_gpu` is the flag at the time the frame was
    /// queued. `cpu` presents with the CPU path and the damage it may use.
    /// False when nothing was posted.
    pub fn present(&mut self, inp: &FrameInput, want_gpu: bool, cpu: impl FnOnce(Damage, &[u32]) -> bool) -> bool {
        let start_cpu = thread_cpu();
        let t_present = Instant::now();
        let mut posted = false;
        if want_gpu && self.retry.allowed() && inp.window != self.cpu_window {
            match self.gpu_frame(inp) {
                Ok(()) => {
                    self.step.gpu_shown();
                    posted = true;
                }
                Err(e) => self.failed(&e),
            }
        } else if self.gpu.is_some() {
            // Switched off: free the GPU and give the window back.
            self.stop();
        }
        if !posted {
            self.cpu_window = inp.window;
            // The UI left the page out of the canvas for the GPU: the CPU
            // draws it from the same plan.
            let composed = inp.scene.and_then(|s| super::soft::compose(&s.plan, inp.canvas, inp.size.0, inp.size.1));
            posted = match (&composed, inp.scene) {
                (Some(c), _) => cpu(self.step.cpu_damage(None), c),
                (None, Some(_)) => false,
                (None, None) => cpu(self.step.cpu_damage(inp.dirty), inp.canvas),
            };
            if posted {
                self.step.cpu_shown();
            } else {
                self.step.lost();
            }
        }
        end_cpu(Stat::UiPresCpuUs, start_cpu);
        if posted {
            use std::sync::atomic::Ordering::Relaxed;
            super::ui::counters::PRESENT_US.fetch_add(t_present.elapsed().as_micros() as u64, Relaxed);
            super::ui::counters::PRESENTED.fetch_add(1, Relaxed);
        }
        posted
    }

    /// The native window is going away (or the app is paused): drop the GPU
    /// state without counting a failure.
    pub fn release(&mut self) {
        if self.gpu.is_some() {
            self.stop();
        }
        self.step.lost();
        self.cpu_window = std::ptr::null_mut();
    }

    fn stop(&mut self) {
        self.gpu = None;
        self.last_full = None;
        self.step.lost();
    }

    fn failed(&mut self, why: &str) {
        self.stop();
        scrollstats::count(Stat::UiGpuFallbacks);
        let last = self.retry.failed();
        log(&format!("failure {} of {}: {why}", self.retry.failures(), policy::MAX_RETRIES + 1));
        if last {
            log("giving up on the GPU for this session (CPU present)");
        }
    }

    fn gpu_frame(&mut self, inp: &FrameInput) -> Result<(), String> {
        let hook = policy::fail_kind();
        if self.gpu.is_none() {
            if hook == Some(FailKind::Init) {
                return Err("forced init failure".to_string());
            }
            self.gpu = Some(Gpu::new(inp.window)?);
            self.step.lost();
        }
        let gpu = self.gpu.as_mut().expect("created above");
        // A resized window (rotation) gets a new surface: the buffer geometry
        // is changed under the EGL surface by the window's own resize.
        if self.last_full.is_some_and(|f| f != inp.full) {
            gpu.egl.release_surface();
        }
        self.last_full = Some(inp.full);
        if gpu.egl.bind_window(inp.window)? {
            // A new surface: what the window showed before is unknown.
            self.step.lost();
        }
        if hook == Some(FailKind::Ctx) {
            return Err("forced context loss".to_string());
        }
        let size = (inp.size.0 as u32, inp.size.1 as u32);
        let have = gpu.comp.has_texture(WINDOW_TEXTURE, size) && self.step.texture;
        let plan = window_upload(self.step.gpu_damage(inp.dirty), inp.size, have);
        let canvas = WindowCanvas { pixels: inp.canvas, size: inp.size, full: inp.full, origin: inp.origin, bg: inp.bg };
        let mut frame = window_frame(&canvas, plan);
        if inp.scene.is_some() {
            // The scene draws the chrome strips and the page itself.
            frame.draws.clear();
        }
        let st = scrollstats::start();
        let stats = gpu.comp.render(&frame)?;
        if let Some(job) = inp.scene {
            gpu.scene_pass(job, inp)?;
        } else if let Some(sc) = gpu.scene.as_mut() {
            // A canvas-only page needs the window texture but no tiles.
            // Keep the shaders and a single slice across long gaps, while
            // tolerating brief overlays without flushing the scroll cache.
            if sc.cache.config().capacity_slots > 1 && sc.last_scene.elapsed() >= Duration::from_secs(3) {
                sc.array.resize(&gpu.comp.backend, &mut sc.cache, 1)?;
                log("released idle tile storage");
            }
        }
        scrollstats::end(Stat::UiCopyUs, st);
        debug_assert_eq!(stats.uploaded_bytes, plan_bytes(plan, inp.size));
        if stats.incomplete {
            return Err("window texture was created from a partial upload".to_string());
        }
        gpu.comp.backend_check()?;
        scrollstats::add(Stat::UiWinBytes, stats.uploaded_bytes as u64);
        if hook == Some(FailKind::Swap) {
            return Err("forced swap failure".to_string());
        }
        let st = scrollstats::start();
        let cpu = thread_cpu();
        let swapped = gpu.egl.swap();
        end_cpu(Stat::UiPostCpuUs, cpu);
        scrollstats::end(Stat::UiPostUs, st);
        swapped.map_err(|e| e.to_string())?;
        scrollstats::count(Stat::UiPresented);
        Ok(())
    }
}
