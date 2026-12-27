//! The desktop GPU presenter (macOS, Linux), behind `RH_GPU=1`: the window's
//! GL surface (glutin on the winit window) replaces the softbuffer present.
//! It draws like the Android presenter: the canvas as the window texture
//! (only the damaged rows go up), the page from tiles when the UI left it
//! out of the canvas (`SceneJob`), and one buffer swap.
//!
//! It runs on the UI thread, which is also where the GL context is current.
//! The failure handling is the Android one ([`policy::Retry`]): a GPU error
//! is logged, the GL state and surface are dropped (so softbuffer can use the
//! window again), the caller presents that frame with the CPU, and the next
//! frame tries the GPU again, up to [`policy::MAX_RETRIES`] retries.
//!
//! Not exercised on a display in the tests (they have none); the drawing
//! itself is covered by `gl_harness` on an offscreen context.

use std::num::NonZeroU32;

use glutin::config::ConfigTemplateBuilder;
use glutin::context::{NotCurrentGlContext, PossiblyCurrentContext};
use glutin::display::{Display, GlDisplay};
use glutin::prelude::GlSurface;
use glutin::surface::{Surface, SurfaceAttributesBuilder, SwapInterval, WindowSurface};
use winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use winit::window::Window;

use super::array_backend::ArrayBackend;
use super::compositor::{Compositor, WINDOW_TEXTURE};
use super::exec::execute;
use super::gl::GlBackend;
use super::host;
use super::plan::{plan_bytes, window_upload};
use super::policy::{self, FailKind, InStep, Retry};
use super::tile_cache::TileCache;
use super::ui::{cache_config, SceneJob};
use super::window::{window_frame, WindowCanvas};
use super::log;
use crate::gui::present_damage::Damage;
use crate::gui::scrollstats::{self, C as Stat};

/// One painted frame for the window.
pub struct FrameInput<'a> {
    /// `size.0 * size.1` pixels, `0x00RRGGBB`.
    pub canvas: &'a [u32],
    /// The window's (and the canvas's) size in physical px.
    pub size: (usize, usize),
    pub bg: u32,
    /// What differs from the frame shown before it (`None`: everything).
    pub dirty: Damage,
    /// The page the GPU draws itself (the canvas holds only the chrome).
    pub scene: Option<&'a SceneJob>,
}

struct SceneGl {
    array: ArrayBackend,
    cache: TileCache,
}

struct Gpu {
    // Dropped in this order: GL users, the surface, the context, the display.
    scene: Option<SceneGl>,
    comp: Compositor<GlBackend>,
    surface: Surface<WindowSurface>,
    context: PossiblyCurrentContext,
    _display: Display,
    size: (u32, u32),
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

impl Gpu {
    fn new(window: &Window) -> Result<Gpu, String> {
        let size = window.inner_size();
        let (w, h) = (NonZeroU32::new(size.width).ok_or("empty window")?, NonZeroU32::new(size.height).ok_or("empty window")?);
        let raw_display = window.display_handle().map_err(err)?.as_raw();
        let raw_window = window.window_handle().map_err(err)?.as_raw();
        // SAFETY: the handles belong to `window`, which the caller keeps alive for as long as this presenter lives.
        let display = unsafe { Display::new(raw_display, host::preference(Some(raw_window))) }.map_err(err)?;
        let config = host::pick_config(&display, ConfigTemplateBuilder::new().compatible_with_native_window(raw_window).build())?;
        let not_current = host::create_context(&display, &config, Some(raw_window))?;
        let attrs = SurfaceAttributesBuilder::<WindowSurface>::new().build(raw_window, w, h);
        // SAFETY: as above.
        let surface = unsafe { display.create_window_surface(&config, &attrs) }.map_err(err)?;
        let context = not_current.make_current(&surface).map_err(err)?;
        let interval = if std::env::var("RH_GPU_VSYNC").as_deref() == Ok("0") { SwapInterval::DontWait } else { SwapInterval::Wait(NonZeroU32::MIN) };
        if let Err(e) = surface.set_swap_interval(&context, interval) {
            log(&format!("could not set the swap interval: {e}"));
        }
        let backend = GlBackend::new(host::load(&display))?;
        log(&format!("desktop presenter ready: {}", backend.description));
        Ok(Gpu { scene: None, comp: Compositor::new(backend), surface, context, _display: display, size: (size.width, size.height) })
    }

    fn scene_pass(&mut self, job: &SceneJob, full: (u32, u32)) -> Result<(), String> {
        if self.scene.is_none() {
            let cfg = cache_config();
            let mut array = ArrayBackend::new(&self.comp.backend, cfg.capacity_slots as u32)?;
            super::blur::try_out(&mut array, &mut self.comp.backend);
            log(&format!("tile array ready: {} slices", cfg.capacity_slots));
            self.scene = Some(SceneGl { array, cache: TileCache::new(cfg) });
        }
        let window = self.comp.texture_id(WINDOW_TEXTURE).map(|id| self.comp.backend.raw_texture(id));
        let sc = self.scene.as_mut().expect("created above");
        let mut pass = sc.array.frame(&self.comp.backend, full, (0, 0), window);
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
        Ok(())
    }
}

#[derive(Default)]
pub struct Desktop {
    gpu: Option<Gpu>,
    retry: Retry,
    step: InStep,
}

impl Desktop {
    /// May the GPU present be tried now (the flag, and failures left)?
    pub fn wanted(&self) -> bool {
        super::enabled() && self.retry.allowed()
    }

    /// Does the GPU own the window surface right now (softbuffer must not touch it)?
    pub fn engaged(&self) -> bool {
        self.gpu.is_some()
    }

    /// Present `inp` with the GPU. False: nothing was shown, and the GPU state
    /// is gone; the caller presents this frame with the CPU path.
    pub fn present(&mut self, window: &Window, inp: &FrameInput) -> bool {
        if !self.wanted() {
            if self.gpu.is_some() {
                self.stop();
            }
            return false;
        }
        match self.frame(window, inp) {
            Ok(()) => {
                self.step.gpu_shown();
                true
            }
            Err(e) => {
                self.failed(&e);
                false
            }
        }
    }

    /// The window is going away: drop the GPU state without counting a failure.
    pub fn release(&mut self) {
        if self.gpu.is_some() {
            self.stop();
        }
    }

    fn stop(&mut self) {
        self.gpu = None;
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

    fn frame(&mut self, window: &Window, inp: &FrameInput) -> Result<(), String> {
        let hook = policy::fail_kind();
        if self.gpu.is_none() {
            if hook == Some(FailKind::Init) {
                return Err("forced init failure".to_string());
            }
            self.gpu = Some(Gpu::new(window)?);
            self.step.lost();
        }
        let gpu = self.gpu.as_mut().expect("created above");
        let full = (inp.size.0 as u32, inp.size.1 as u32);
        let (Some(w), Some(h)) = (NonZeroU32::new(full.0), NonZeroU32::new(full.1)) else { return Err("empty window".into()) };
        if gpu.size != full {
            gpu.surface.resize(&gpu.context, w, h);
            gpu.size = full;
            // A resized surface has undefined contents.
            self.step.lost();
        }
        if hook == Some(FailKind::Ctx) {
            return Err("forced context loss".to_string());
        }
        let have = gpu.comp.has_texture(WINDOW_TEXTURE, full) && self.step.texture;
        let plan = window_upload(self.step.gpu_damage(inp.dirty), inp.size, have);
        let canvas = WindowCanvas { pixels: inp.canvas, size: inp.size, full: inp.size, origin: (0, 0), bg: inp.bg };
        let mut frame = window_frame(&canvas, plan);
        if inp.scene.is_some() {
            // The scene draws the chrome strips and the page itself.
            frame.draws.clear();
        }
        let st = scrollstats::start();
        let stats = gpu.comp.render(&frame)?;
        if let Some(job) = inp.scene {
            gpu.scene_pass(job, full)?;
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
        let swapped = gpu.surface.swap_buffers(&gpu.context);
        scrollstats::end(Stat::UiPostUs, st);
        swapped.map_err(err)?;
        scrollstats::count(Stat::UiPresented);
        Ok(())
    }
}
