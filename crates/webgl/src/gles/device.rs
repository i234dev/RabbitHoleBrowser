//! [`Device`] on OpenGL ES 3.0: one EGL context, our own framebuffer object as
//! the drawing buffer, and every call checked against the thread and the
//! device's limits. A driver error of any kind loses the context.
use std::collections::VecDeque;
use std::ops::Range;
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use glow::HasContext;

use super::egl::Egl;
use super::objects::{self, Attachments, Class, Objects};
use super::probe::Probe;
use super::state::{self, Raster, Target};
use crate::device::{Device, DeviceResult, DrawCall, Image, Lost, Pixels, Resource};
use crate::format::Kind;
use crate::framebuffer::Attach;
use crate::glsl::types::{Base, Scalar};
use crate::texture::Sampling;
use crate::{gl, program, Context, MAX_DRAW_VERTICES, MAX_PIXELS, MAX_VERTEX_ATTRIBS};

const MAX_INSTANCES: u32 = 1 << 20;
const COLOR: u32 = 0x1800;
const CONTEXT_LOST: u32 = 0x0507;
const SCISSOR_TEST: u32 = 0x0C11;

/// Draws target only the locations present in the linked fragment stage.
/// Clears and blits use the framebuffer selection alone.
fn draw_attachment(index: usize, enabled: bool, outputs: Option<&[Option<Scalar>; 4]>) -> u32 {
    if enabled && outputs.is_none_or(|kinds| kinds[index].is_some()) {
        gl::COLOR_ATTACHMENT0 + index as u32
    } else {
        gl::NONE
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Longest wait for the GPU before the context counts as hung. Well under
    /// the service's watchdog: this loses one context, that every one.
    pub fence_timeout: Duration,
    /// Use a device that cannot serve every advertised limit (tools only).
    pub allow_shortfalls: bool,
}
impl Default for Options {
    fn default() -> Self {
        Options { fence_timeout: Duration::from_secs(2), allow_shortfalls: false }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct DrawingKey {
    width: u32,
    height: u32,
    depth: bool,
    stencil: bool,
}

struct Drawing {
    key: DrawingKey,
    fbo: glow::Framebuffer,
    color: glow::Texture,
    planes: Option<glow::Renderbuffer>,
}

struct InFlight {
    buffer: glow::Buffer,
    fence: glow::Fence,
    width: u32,
    height: u32,
    opaque: bool,
    since: Instant,
}

pub(crate) struct GlesDevice {
    // Dropped in this order: `egl` last destroys the context and every object.
    gl: glow::Context,
    egl: Egl,
    thread: ThreadId,
    lost: Option<Lost>,
    timeout: Duration,
    probe: Probe,
    reset_status: Option<unsafe extern "C" fn() -> u32>,
    vertex_array: glow::VertexArray,
    objects: Objects,
    drawing: Option<Drawing>,
    raster: Option<Raster>,
    query: Option<glow::Query>,
    /// The first query starts an interval. Keep ordinary draws free of
    /// occlusion queries on tile-based GPUs until a page asks for them.
    samples: Option<u64>,
    in_flight: VecDeque<InFlight>,
    /// The driver's log of the last shader or program it refused.
    pub log: String,
}

// SAFETY: the EGL and GL handles inside belong to one thread. `Device` asks
// for Send + Sync because a Context is; every entry point (all `&mut self`, so
// none is reached through a shared reference) first compares the thread with
// the one that made the device and does nothing on another. Drop only unbinds
// and destroys the context, which EGL allows from any thread.
unsafe impl Send for GlesDevice {}
// SAFETY: nothing is reachable through `&GlesDevice` but plain data.
unsafe impl Sync for GlesDevice {}

impl std::fmt::Debug for GlesDevice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GlesDevice").field("lost", &self.lost).finish_non_exhaustive()
    }
}

/// Rows the other way up.
pub(crate) fn flip_rows(pixels: &mut [u8], stride: usize) {
    if stride == 0 {
        return;
    }
    let rows = pixels.len() / stride;
    for y in 0..rows / 2 {
        let (top, bottom) = pixels.split_at_mut((rows - 1 - y) * stride);
        top[y * stride..][..stride].swap_with_slice(&mut bottom[..stride]);
    }
}

/// The part of x, y, width, height inside a `width` by `height` image, as
/// (x, y, width, height); None when nothing is.
pub(crate) fn inside(rect: [i32; 4], width: u32, height: u32) -> Option<[i32; 4]> {
    let (x, y) = (rect[0] as i64, rect[1] as i64);
    let (x0, y0) = (x.max(0), y.max(0));
    let x1 = (x + rect[2].max(0) as i64).min(width.min(i32::MAX as u32) as i64);
    let y1 = (y + rect[3].max(0) as i64).min(height.min(i32::MAX as u32) as i64);
    (x1 > x0 && y1 > y0).then(|| [x0 as i32, y0 as i32, (x1 - x0) as i32, (y1 - y0) as i32])
}

impl GlesDevice {
    pub fn new(options: Options) -> Result<GlesDevice, String> {
        let egl = Egl::new()?;
        // SAFETY: the context is current on this thread and the loader gives
        // its functions.
        unsafe {
            let version_string = egl.proc_address(c"glGetString");
            if version_string.is_null() {
                return Err("not available: no OpenGL ES library".into());
            }
            let g = glow::Context::from_loader_function_cstr(|name| egl.proc_address(name));
            let version = g.get_parameter_string(glow::VERSION);
            if g.version().major < 3 {
                return Err(format!("OpenGL ES 3.0 needed, got {version}"));
            }
            let reset = [c"glGetGraphicsResetStatus", c"glGetGraphicsResetStatusKHR", c"glGetGraphicsResetStatusEXT"]
                .iter()
                .map(|n| egl.proc_address(n))
                .find(|p| !p.is_null());
            // SAFETY: GLenum glGetGraphicsResetStatus(void) under any of its names.
            let reset_status = reset.filter(|_| egl.robust).map(|p| std::mem::transmute::<*const std::ffi::c_void, unsafe extern "C" fn() -> u32>(p));
            let (limits, alignment) = Probe::queries();
            let mut extensions: Vec<String> = g.supported_extensions().iter().cloned().collect();
            extensions.sort();
            let probe = Probe {
                version,
                glsl: g.get_parameter_string(glow::SHADING_LANGUAGE_VERSION),
                vendor: g.get_parameter_string(glow::VENDOR),
                renderer: g.get_parameter_string(glow::RENDERER),
                limits: limits.iter().map(|&(name, id, _)| (name, g.get_parameter_i32(id))).collect(),
                uniform_offset_alignment: g.get_parameter_i32(alignment),
                extensions,
                robust_context: egl.robust,
                surfaceless: egl.surfaceless,
                reset_status: reset_status.is_some(),
            };
            let short = probe.shortfalls();
            if !short.is_empty() && !options.allow_shortfalls {
                return Err(format!("the device cannot serve what is advertised: {}", short.join(", ")));
            }
            let vertex_array = g.create_vertex_array()?;
            g.bind_vertex_array(Some(vertex_array));
            g.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            g.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
            state::fixed(&g);
            let mut objects = Objects::default();
            objects.anisotropy = 1.0;
            if probe.has_extension("GL_EXT_texture_filter_anisotropic") {
                objects.anisotropy = g.get_parameter_f32(0x84FF).max(1.0);
            }
            // Asking for limits a driver does not know is not an error of ours.
            for _ in 0..16 {
                if g.get_error() == gl::NO_ERROR {
                    break;
                }
            }
            Ok(GlesDevice {
                gl: g,
                egl,
                thread: std::thread::current().id(),
                lost: None,
                timeout: options.fence_timeout,
                probe,
                reset_status,
                vertex_array,
                objects,
                drawing: None,
                raster: None,
                query: None,
                samples: None,
                in_flight: VecDeque::new(),
                log: String::new(),
            })
        }
    }

    pub fn probe(&self) -> &Probe {
        &self.probe
    }

    pub(super) fn check_pair(&mut self, vertex: &str, fragment: &str) -> Result<(), String> {
        if std::thread::current().id() != self.thread || !self.egl.make_current() {
            return Err("not on the device's thread".into());
        }
        // SAFETY: the context is current here.
        unsafe {
            let program = objects::link(&self.gl, vertex, fragment, &[], 0x8C8C)?;
            self.gl.delete_program(program);
        }
        Ok(())
    }

    #[allow(dead_code)]
    pub fn lost(&self) -> Option<Lost> {
        self.lost
    }

    fn enter(&mut self) -> DeviceResult {
        if std::thread::current().id() != self.thread {
            return Err(Lost::Refused);
        }
        if let Some(lost) = self.lost {
            return Err(lost);
        }
        if !self.egl.make_current() {
            self.lost = Some(Lost::Reset);
            return Err(Lost::Reset);
        }
        Ok(())
    }

    /// One entry point: the thread and the context first, and any failure is
    /// for good.
    fn run<T>(&mut self, op: impl FnOnce(&mut Self) -> DeviceResult<T>) -> DeviceResult<T> {
        self.enter()?;
        let result = op(self);
        if let Err(lost) = result {
            self.lost = Some(lost);
        }
        result
    }

    /// Resets and errors since the last check: after a frame or a slow call.
    unsafe fn check(&mut self) -> DeviceResult {
        if self.reset_status.is_some_and(|f| f() != 0) {
            return Err(Lost::Reset);
        }
        let mut result = Ok(());
        for _ in 0..8 {
            match self.gl.get_error() {
                gl::NO_ERROR => break,
                gl::OUT_OF_MEMORY => result = Err(Lost::Memory),
                CONTEXT_LOST => result = Err(Lost::Reset),
                code => {
                    self.log = format!("GL error {code:#x}");
                    result = result.and(Err(Lost::Refused));
                }
            }
        }
        result
    }

    fn max_size(&self, name: &str) -> u32 {
        self.probe.limit(name).max(0) as u32
    }

    // ------------------------------------------------------------- targets

    unsafe fn drop_drawing(&mut self) {
        if let Some(d) = self.drawing.take() {
            self.gl.delete_framebuffer(d.fbo);
            self.gl.delete_texture(d.color);
            if let Some(r) = d.planes {
                self.gl.delete_renderbuffer(r);
            }
        }
    }

    /// The drawing buffer for the context's size and channels, made and cleared
    /// if the one there is differs.
    unsafe fn drawing(&mut self, cx: &Context) -> DeviceResult<glow::Framebuffer> {
        let key = DrawingKey { width: cx.width, height: cx.height, depth: cx.default_depth_channel, stencil: cx.stencil_channel };
        if let Some(d) = &self.drawing {
            if d.key == key {
                return Ok(d.fbo);
            }
        }
        let max = self.max_size("MAX_RENDERBUFFER_SIZE").min(self.max_size("MAX_TEXTURE_SIZE"));
        if key.width > max || key.height > max || (key.width as usize).saturating_mul(key.height as usize) > MAX_PIXELS {
            return Err(Lost::Refused);
        }
        self.drop_drawing();
        // An empty canvas still needs a complete framebuffer.
        let (w, h) = (key.width.max(1) as i32, key.height.max(1) as i32);
        let g = &self.gl;
        let color = g.create_texture().map_err(|_| Lost::Memory)?;
        g.active_texture(gl::TEXTURE0);
        g.bind_texture(gl::TEXTURE_2D, Some(color));
        g.tex_storage_2d(gl::TEXTURE_2D, 1, gl::RGBA8, w, h);
        let fbo = g.create_framebuffer().map_err(|_| Lost::Memory)?;
        g.bind_framebuffer(gl::DRAW_FRAMEBUFFER, Some(fbo));
        g.framebuffer_texture_2d(gl::DRAW_FRAMEBUFFER, gl::COLOR_ATTACHMENT0, gl::TEXTURE_2D, Some(color), 0);
        let format = match (key.depth, key.stencil) {
            (true, true) => Some((gl::DEPTH24_STENCIL8, gl::DEPTH_STENCIL_ATTACHMENT)),
            (true, false) => Some((gl::DEPTH_COMPONENT24, gl::DEPTH_ATTACHMENT)),
            (false, true) => Some((gl::STENCIL_INDEX8, gl::STENCIL_ATTACHMENT)),
            (false, false) => None,
        };
        let planes = match format {
            Some((internal, point)) => {
                let r = g.create_renderbuffer().map_err(|_| Lost::Memory)?;
                g.bind_renderbuffer(gl::RENDERBUFFER, Some(r));
                g.renderbuffer_storage(gl::RENDERBUFFER, internal, w, h);
                g.framebuffer_renderbuffer(gl::DRAW_FRAMEBUFFER, point, gl::RENDERBUFFER, Some(r));
                Some(r)
            }
            None => None,
        };
        let complete = g.check_framebuffer_status(gl::DRAW_FRAMEBUFFER) == gl::FRAMEBUFFER_COMPLETE;
        self.drawing = Some(Drawing { key, fbo, color, planes });
        self.check()?;
        if !complete {
            return Err(Lost::Refused);
        }
        self.clear_drawing(cx)?;
        Ok(fbo)
    }

    /// Transparent black (opaque without alpha), depth 1, stencil 0.
    unsafe fn clear_drawing(&mut self, cx: &Context) -> DeviceResult {
        let Some(d) = &self.drawing else { return Err(Lost::Refused) };
        let g = &self.gl;
        g.bind_framebuffer(gl::DRAW_FRAMEBUFFER, Some(d.fbo));
        g.draw_buffers(&[gl::COLOR_ATTACHMENT0]);
        self.raster = None;
        g.disable(SCISSOR_TEST);
        g.disable(0x8C89); // rasterizer discard
        g.color_mask(true, true, true, true);
        g.depth_mask(true);
        g.stencil_mask(u32::MAX);
        g.clear_color(0.0, 0.0, 0.0, if cx.alpha_channel { 0.0 } else { 1.0 });
        g.clear_depth_f32(1.0);
        g.clear_stencil(0);
        g.clear(gl::COLOR_BUFFER_BIT | gl::DEPTH_BUFFER_BIT | gl::STENCIL_BUFFER_BIT);
        Ok(())
    }

    fn attachments(cx: &Context, id: u32) -> DeviceResult<Attachments> {
        let f = cx.framebuffers.get(&id).ok_or(Lost::Refused)?;
        Ok([f.colors[0], f.colors[1], f.colors[2], f.colors[3], f.depth, f.stencil])
    }

    /// Binds the draw framebuffer and says what it has.
    unsafe fn bind_draw(&mut self, cx: &Context, outputs: Option<&[Option<Scalar>; 4]>) -> DeviceResult<Target> {
        if cx.draw_framebuffer == 0 {
            let fbo = self.drawing(cx)?;
            self.gl.bind_framebuffer(gl::DRAW_FRAMEBUFFER, Some(fbo));
            self.gl.draw_buffers(&[draw_attachment(0, cx.default_draw_color, outputs)]);
            return Ok(Target { default: true, depth: cx.default_depth_channel, stencil: cx.stencil_channel });
        }
        let key = Self::attachments(cx, cx.draw_framebuffer)?;
        self.objects.framebuffer(&self.gl, gl::DRAW_FRAMEBUFFER, key)?;
        let chosen = cx.framebuffers.get(&cx.draw_framebuffer).ok_or(Lost::Refused)?.draw_buffers;
        let mut buffers = [gl::NONE; 4];
        for i in 0..4 {
            buffers[i] = draw_attachment(i, chosen[i] != gl::NONE && key[i] != Attach::None, outputs);
        }
        self.gl.draw_buffers(&buffers);
        Ok(Target { default: false, depth: key[4] != Attach::None, stencil: key[5] != Attach::None })
    }

    /// Binds the read framebuffer and gives its size.
    unsafe fn bind_read(&mut self, cx: &Context) -> DeviceResult<(u32, u32)> {
        if cx.read_framebuffer == 0 {
            let fbo = self.drawing(cx)?;
            self.gl.bind_framebuffer(gl::READ_FRAMEBUFFER, Some(fbo));
            self.gl.read_buffer(gl::COLOR_ATTACHMENT0);
            return Ok((cx.width, cx.height));
        }
        let key = Self::attachments(cx, cx.read_framebuffer)?;
        self.objects.framebuffer(&self.gl, gl::READ_FRAMEBUFFER, key)?;
        let selected = cx.framebuffers.get(&cx.read_framebuffer).ok_or(Lost::Refused)?.read_buffer;
        self.gl.read_buffer(selected);
        for a in key {
            let size = match a {
                Attach::None => None,
                Attach::Texture { id, face, level, .. } => cx.textures.get(&id).and_then(|t| t.level(face, level)).map(|l| (l.w, l.h)),
                Attach::Renderbuffer(id) => cx.renderbuffers.get(&id).map(|r| (r.width, r.height)),
            };
            if let Some(size) = size {
                return Ok(size);
            }
        }
        Err(Lost::Refused)
    }

    // ------------------------------------------------------------- waiting

    unsafe fn fence(&self) -> DeviceResult<glow::Fence> {
        self.gl.fence_sync(glow::SYNC_GPU_COMMANDS_COMPLETE, 0).map_err(|_| Lost::Refused)
    }

    /// Whether the fence passed within `nanoseconds`.
    unsafe fn passed(&self, fence: glow::Fence, nanoseconds: i32) -> DeviceResult<bool> {
        match self.gl.client_wait_sync(fence, glow::SYNC_FLUSH_COMMANDS_BIT, nanoseconds) {
            glow::ALREADY_SIGNALED | glow::CONDITION_SATISFIED => Ok(true),
            glow::TIMEOUT_EXPIRED => Ok(false),
            _ => Err(Lost::Reset),
        }
    }

    unsafe fn wait(&self) -> DeviceResult {
        let fence = self.fence()?;
        let start = Instant::now();
        let result = loop {
            match self.passed(fence, 100_000_000) {
                Ok(true) => break Ok(()),
                Ok(false) if start.elapsed() < self.timeout => {}
                Ok(false) => break Err(Lost::Timeout),
                Err(lost) => break Err(lost),
            }
        };
        self.gl.delete_sync(fence);
        result
    }

    /// The bytes of the buffer bound to `target`.
    unsafe fn copy_out(&self, target: u32, offset: usize, len: usize) -> DeviceResult<Vec<u8>> {
        let mut out = objects::zeros(len)?;
        if len == 0 {
            return Ok(out);
        }
        let p = self.gl.map_buffer_range(target, offset as i32, len as i32, glow::MAP_READ_BIT);
        if p.is_null() {
            return Err(Lost::Refused);
        }
        // SAFETY: the driver mapped `len` readable bytes at `p`.
        out.copy_from_slice(std::slice::from_raw_parts(p, len));
        self.gl.unmap_buffer(target);
        Ok(out)
    }

    /// Starts reading a rectangle of the bound read framebuffer into a new
    /// pixel pack buffer.
    unsafe fn pack(&self, rect: [i32; 4], format: u32, ty: u32, len: usize) -> DeviceResult<glow::Buffer> {
        let g = &self.gl;
        let buffer = g.create_buffer().map_err(|_| Lost::Memory)?;
        g.bind_buffer(glow::PIXEL_PACK_BUFFER, Some(buffer));
        g.buffer_data_size(glow::PIXEL_PACK_BUFFER, len as i32, glow::STREAM_READ);
        g.read_pixels(rect[0], rect[1], rect[2], rect[3], format, ty, glow::PixelPackData::BufferOffset(0));
        g.bind_buffer(glow::PIXEL_PACK_BUFFER, None);
        Ok(buffer)
    }

    unsafe fn unpack(&self, buffer: glow::Buffer, len: usize) -> DeviceResult<Vec<u8>> {
        self.gl.bind_buffer(glow::PIXEL_PACK_BUFFER, Some(buffer));
        let out = self.copy_out(glow::PIXEL_PACK_BUFFER, 0, len);
        self.gl.bind_buffer(glow::PIXEL_PACK_BUFFER, None);
        self.gl.delete_buffer(buffer);
        out
    }

    // ------------------------------------------------------- async picture

    /// Starts reading the drawing buffer without waiting. False when there is
    /// none yet, two are in flight already, or the device is lost.
    #[allow(dead_code)]
    pub fn picture_begin(&mut self) -> bool {
        if self.in_flight.len() >= 2 || self.drawing.is_none() {
            return false;
        }
        self.run(|d| unsafe {
            let Some(drawing) = &d.drawing else { return Ok(false) };
            let (width, height) = (drawing.key.width, drawing.key.height);
            // Without an alpha channel the stored alpha is 1 already.
            d.gl.bind_framebuffer(gl::READ_FRAMEBUFFER, Some(drawing.fbo));
            d.gl.read_buffer(gl::COLOR_ATTACHMENT0);
            let len = width as usize * height as usize * 4;
            let buffer = d.pack([0, 0, width as i32, height as i32], gl::RGBA, gl::UNSIGNED_BYTE, len)?;
            let fence = d.fence()?;
            d.gl.flush();
            d.check()?;
            d.in_flight.push_back(InFlight { buffer, fence, width, height, opaque: false, since: Instant::now() });
            Ok(true)
        })
        .unwrap_or(false)
    }

    /// The oldest picture started, if it has arrived: RGBA8, top row first. A
    /// loss (or one that never arrives) is told by [`GlesDevice::lost`].
    #[allow(dead_code)]
    pub fn picture_poll(&mut self) -> Option<Vec<u8>> {
        self.run(|d| unsafe {
            let Some(next) = d.in_flight.front() else { return Ok(None) };
            if !d.passed(next.fence, 0)? {
                return if next.since.elapsed() < d.timeout { Ok(None) } else { Err(Lost::Timeout) };
            }
            let Some(p) = d.in_flight.pop_front() else { return Ok(None) };
            d.gl.delete_sync(p.fence);
            let stride = p.width as usize * 4;
            let mut out = d.unpack(p.buffer, stride * p.height as usize)?;
            flip_rows(&mut out, stride);
            if p.opaque {
                out.chunks_exact_mut(4).for_each(|c| c[3] = 255);
            }
            d.check()?;
            Ok(Some(out))
        })
        .ok()
        .flatten()
    }

    // --------------------------------------------------------------- draws

    /// Uniform values that changed since this program's last draw, and the
    /// textures its samplers read.
    unsafe fn uniforms(&mut self, cx: &Context, e: &program::Executable, memory: &program::Memory) -> DeviceResult {
        let g = &self.gl;
        let p = self.objects.program(g, cx.current_program, e, &mut self.log)?;
        g.use_program(Some(p.program));
        p.bind_blocks(g, e);
        // Samplers: every (uniform, element) and what it reads.
        let mut uses = Vec::new();
        let mut spans = Vec::new();
        for (entry, uniform) in p.uniforms.iter().enumerate() {
            let slot = e.uniforms.get(uniform.index).ok_or(Lost::Refused)?;
            if let Some(kind) = objects::sampler_kind(&slot.ty.base) {
                let cells = objects::uniform_cells(slot, memory).ok_or(Lost::Refused)?;
                spans.push((entry, uses.len(), cells.len()));
                uses.extend(cells.iter().map(|&unit| (unit, kind)));
            }
        }
        let (of, units) = objects::assign_units(&uses);
        if units.len() > self.probe.limit("MAX_COMBINED_TEXTURE_IMAGE_UNITS").max(0) as usize {
            return Err(Lost::Refused);
        }
        // Resolve once, so the bounds the shader sees describe exactly the
        // images that will be bound, even after a rebind or sampler change.
        let bindings: Vec<_> = units.iter().map(|&(unit, (slot, class))| {
            cx.device_sampling(unit, slot).filter(|s| {
                objects::class_matches(class, s.kind, s.params.compare_mode == gl::COMPARE_REF_TO_TEXTURE)
            })
        }).collect();
        for (entry, uniform) in p.uniforms.iter_mut().enumerate() {
            let slot = e.uniforms.get(uniform.index).ok_or(Lost::Refused)?;
            let sampled: Vec<u32>;
            let cells: &[u32] = match spans.iter().find(|s| s.0 == entry) {
                Some(&(_, at, len)) => {
                    let mapped = of.get(at..at + len).ok_or(Lost::Refused)?;
                    if let Some(location) = &uniform.state {
                        let mut changed = uniform.state_shadow.len() != 4 * len;
                        uniform.state_shadow.resize(4 * len, 0.0);
                        for (dst, &unit) in uniform.state_shadow.chunks_exact_mut(4).zip(mapped) {
                            let binding = bindings.get(unit as usize).ok_or(Lost::Refused)?;
                            let state = Sampling::uniform(binding.as_ref());
                            if dst[..] != state[..] {
                                dst.copy_from_slice(&state);
                                changed = true;
                            }
                        }
                        if changed {
                            g.uniform_4_f32_slice(Some(location), &uniform.state_shadow);
                        }
                    }
                    sampled = mapped.iter().map(|&u| u as u32).collect();
                    &sampled
                }
                None => objects::uniform_cells(slot, memory).ok_or(Lost::Refused)?,
            };
            if let Some(location) = &uniform.location {
                if uniform.shadow.as_slice() != cells {
                    upload(g, location, &slot.ty.base, cells)?;
                    uniform.shadow.clear();
                    uniform.shadow.extend_from_slice(cells);
                }
            }
        }
        for (device_unit, (&(_, (slot, class)), binding)) in units.iter().zip(bindings).enumerate() {
            self.bind_unit(device_unit as u32, slot, class, binding)?;
        }
        Ok(())
    }

    unsafe fn bind_unit(&mut self, device_unit: u32, slot: usize, class: Class, binding: Option<Sampling>) -> DeviceResult {
        self.gl.active_texture(gl::TEXTURE0 + device_unit);
        if let Some(s) = binding {
            let t = self.objects.textures.get(&s.texture).ok_or(Lost::Refused)?;
            self.gl.bind_texture(t.target, Some(t.tex));
            self.objects.levels(&self.gl, s.texture, s.base, s.max);
            return self.objects.sampler(&self.gl, device_unit, &s.params, s.kind);
        }
        self.gl.bind_sampler(device_unit, None);
        self.objects.bind_dummy(&self.gl, slot, class)
    }

    unsafe fn blocks(&mut self, cx: &Context, e: &program::Executable) -> DeviceResult {
        for b in &e.blocks {
            for i in 0..b.instances {
                let binding = b.binding.checked_add(i).ok_or(Lost::Refused)?;
                let &(id, offset, size) = cx.uniform_bindings.get(binding as usize).ok_or(Lost::Refused)?;
                let buffer = self.objects.buffer(&self.gl, cx, id)?;
                let len = cx.buffers.get(&id).map_or(0, |b| b.bytes.len());
                let available = len.checked_sub(offset).ok_or(Lost::Refused)?;
                let size = if size == 0 { available } else { size.min(available) };
                if size < b.data_size as usize || size == 0 {
                    return Err(Lost::Refused);
                }
                self.gl.bind_buffer_range(glow::UNIFORM_BUFFER, binding, Some(buffer), offset as i32, size as i32);
            }
        }
        Ok(())
    }

    /// Arrays the program consumes are bound; every other one is off, so that
    /// nothing unchecked is ever read.
    unsafe fn attributes(&mut self, cx: &Context, e: &program::Executable) -> DeviceResult {
        let mut consumed = [false; MAX_VERTEX_ATTRIBS as usize];
        for a in &e.attributes {
            for slot in a.location..a.location.saturating_add(program::attribute_slots(&a.ty)).min(MAX_VERTEX_ATTRIBS) {
                consumed[slot as usize] = true;
            }
        }
        for (i, a) in cx.attributes.iter().enumerate() {
            let index = i as u32;
            if a.enabled && consumed[i] {
                let buffer = self.objects.buffer(&self.gl, cx, a.buffer)?;
                let offset = i32::try_from(a.offset).map_err(|_| Lost::Refused)?;
                let g = &self.gl;
                g.bind_buffer(gl::ARRAY_BUFFER, Some(buffer));
                if a.integer {
                    g.vertex_attrib_pointer_i32(index, a.size as i32, a.kind, a.stride as i32, offset);
                } else {
                    g.vertex_attrib_pointer_f32(index, a.size as i32, a.kind, a.normalized, a.stride as i32, offset);
                }
                g.vertex_attrib_divisor(index, a.divisor);
                g.enable_vertex_attrib_array(index);
                continue;
            }
            let g = &self.gl;
            g.disable_vertex_attrib_array(index);
            match cx.attribute_int_constants[i] {
                Some((v, true)) => g.vertex_attrib_4_i32(index, v[0] as i32, v[1] as i32, v[2] as i32, v[3] as i32),
                Some((v, false)) => g.vertex_attrib_4_u32(index, v[0], v[1], v[2], v[3]),
                None => {
                    let v = cx.attribute_constants[i];
                    g.vertex_attrib_4_f32(index, v[0], v[1], v[2], v[3]);
                }
            }
        }
        self.gl.bind_buffer(gl::ARRAY_BUFFER, None);
        Ok(())
    }

    /// Binds the transform feedback ranges after what is written already;
    /// returns how many binding points are used.
    unsafe fn capture(&mut self, cx: &Context, e: &program::Executable, call: &DrawCall) -> DeviceResult<Option<(u32, u32)>> {
        let Some(f) = cx.feedbacks.get(&cx.current_feedback) else { return Ok(None) };
        if !f.active || f.paused || e.feedback.is_empty() {
            return Ok(None);
        }
        // ES 3.0 captures only unindexed draws of the very primitive.
        if call.index.is_some() || call.mode != f.mode {
            return Err(Lost::Refused);
        }
        let needed = if e.feedback_mode == 0x8C8D { e.feedback.len().min(4) } else { 1 };
        for i in 0..needed {
            let (id, offset, size) = f.buffers[i];
            let buffer = self.objects.buffer(&self.gl, cx, id)?;
            let len = cx.buffers.get(&id).map_or(0, |b| b.bytes.len());
            let available = len.checked_sub(offset).ok_or(Lost::Refused)?;
            let size = if size == 0 { available } else { size.min(available) };
            let left = size.checked_sub(f.written[i]).ok_or(Lost::Refused)? & !3;
            if left == 0 {
                return Err(Lost::Refused);
            }
            let at = i32::try_from(offset + f.written[i]).map_err(|_| Lost::Refused)?;
            self.gl.bind_buffer_range(glow::TRANSFORM_FEEDBACK_BUFFER, i as u32, Some(buffer), at, left as i32);
        }
        Ok(Some((needed as u32, f.mode)))
    }

    unsafe fn draw_now(&mut self, cx: &Context, call: &DrawCall) -> DeviceResult {
        let program = cx.programs.get(&cx.current_program).ok_or(Lost::Refused)?;
        let e = program.executable.clone().ok_or(Lost::Refused)?;
        let memory = program.memory.clone();
        if call.count > MAX_DRAW_VERTICES || call.instances > MAX_INSTANCES || call.first.checked_add(call.count).is_none_or(|end| end > i32::MAX as u32) {
            return Err(Lost::Refused);
        }
        let target = self.bind_draw(cx, Some(&e.output_kinds))?;
        state::apply(&self.gl, &mut self.raster, Raster::of(cx, target));
        self.uniforms(cx, &e, &memory)?;
        self.blocks(cx, &e)?;
        self.attributes(cx, &e)?;
        let index = match call.index {
            Some((ty, offset)) => {
                let size = match ty {
                    gl::UNSIGNED_BYTE => 1,
                    gl::UNSIGNED_SHORT => 2,
                    gl::UNSIGNED_INT => 4,
                    _ => return Err(Lost::Refused),
                };
                let len = cx.buffers.get(&cx.element_buffer).map_or(0, |b| b.bytes.len());
                if offset % size != 0 || (call.count as usize).checked_mul(size).and_then(|n| n.checked_add(offset)).is_none_or(|end| end > len) {
                    return Err(Lost::Refused);
                }
                let buffer = self.objects.buffer(&self.gl, cx, cx.element_buffer)?;
                self.gl.bind_buffer(gl::ELEMENT_ARRAY_BUFFER, Some(buffer));
                Some((ty, i32::try_from(offset).map_err(|_| Lost::Refused)?))
            }
            None => None,
        };
        let capture = self.capture(cx, &e, call)?;
        let g = &self.gl;
        if self.samples.is_some() && self.query.is_none() {
            let q = g.create_query().map_err(|_| Lost::Memory)?;
            g.begin_query(glow::ANY_SAMPLES_PASSED, q);
            self.query = Some(q);
        }
        if let Some((_, mode)) = capture {
            g.begin_transform_feedback(mode);
        }
        let (count, instances) = (call.count as i32, call.instances as i32);
        match index {
            Some((ty, offset)) => g.draw_elements_instanced(call.mode, count, ty, offset, instances),
            None => g.draw_arrays_instanced(call.mode, call.first as i32, count, instances),
        }
        if let Some((bindings, _)) = capture {
            g.end_transform_feedback();
            // A buffer left bound here could not be used for anything else.
            for i in 0..bindings {
                g.bind_buffer_base(glow::TRANSFORM_FEEDBACK_BUFFER, i, None);
            }
            g.bind_buffer(glow::TRANSFORM_FEEDBACK_BUFFER, None);
        }
        Ok(())
    }

    // ------------------------------------------------------------ textures

    /// Binds the context's texture for an upload and gives its target.
    unsafe fn bind_for_upload(&mut self, cx: &Context, texture: u32) -> DeviceResult<u32> {
        let (tex, target) = self.objects.texture(&self.gl, cx, texture)?;
        self.gl.active_texture(gl::TEXTURE0);
        self.gl.bind_texture(target, Some(tex));
        Ok(target)
    }

    /// The size of a level, checked against the device.
    fn level_size(&self, cx: &Context, at: Image) -> DeviceResult<[u32; 3]> {
        let t = cx.textures.get(&at.texture).ok_or(Lost::Refused)?;
        let l = t.level(at.face as usize, at.level).ok_or(Lost::Refused)?;
        let (side, depth) = match t.target {
            gl::TEXTURE_3D => (self.max_size("MAX_3D_TEXTURE_SIZE"), self.max_size("MAX_3D_TEXTURE_SIZE")),
            gl::TEXTURE_2D_ARRAY => (self.max_size("MAX_TEXTURE_SIZE"), self.max_size("MAX_ARRAY_TEXTURE_LAYERS")),
            gl::TEXTURE_CUBE_MAP => (self.max_size("MAX_CUBE_MAP_TEXTURE_SIZE"), 1),
            _ => (self.max_size("MAX_TEXTURE_SIZE"), 1),
        };
        if l.w > side || l.h > side || l.d > depth || at.level >= 32 || at.face >= 6 {
            return Err(Lost::Refused);
        }
        Ok([l.w, l.h, l.d])
    }

    unsafe fn level_upload(&mut self, cx: &Context, at: Image, data: Option<Pixels>) -> DeviceResult {
        let size = self.level_size(cx, at)?;
        let fmt = cx.textures.get(&at.texture).and_then(|t| t.level(at.face as usize, at.level)).ok_or(Lost::Refused)?.fmt;
        let (internal, format, ty) = crate::device::storage(&fmt);
        let (format, ty, bytes) = match data {
            Some(p) => (p.format, p.ty, p.bytes),
            None => (format, ty, objects::zeros(objects::image_bytes(size, format, ty).ok_or(Lost::Memory)?)?),
        };
        // The driver reads as much as the size says.
        if objects::image_bytes(size, format, ty) != Some(bytes.len()) {
            return Err(Lost::Refused);
        }
        let target = self.bind_for_upload(cx, at.texture)?;
        // Only WebGL 1 uses legacy float layouts. Its base is always zero,
        // and a complete cube has the same layout on all six faces.
        if at.level == 0 && at.face == 0 {
            self.objects.set_swizzle(&self.gl, at.texture, &fmt)?;
        }
        let [w, h, d] = size.map(|s| s as i32);
        let data = glow::PixelUnpackData::Slice(Some(&bytes));
        if matches!(target, gl::TEXTURE_3D | gl::TEXTURE_2D_ARRAY) {
            self.gl.tex_image_3d(target, at.level as i32, internal as i32, w, h, d, 0, format, ty, data);
        } else {
            let face = if target == gl::TEXTURE_CUBE_MAP { gl::TEXTURE_CUBE_MAP_POSITIVE_X + at.face } else { target };
            self.gl.tex_image_2d(face, at.level as i32, internal as i32, w, h, 0, format, ty, data);
        }
        self.check()
    }

    unsafe fn region(&mut self, cx: &Context, at: Image, offset: [u32; 3], size: [u32; 3], format: u32, ty: u32, bytes: &[u8]) -> DeviceResult {
        let level = self.level_size(cx, at)?;
        if (0..3).any(|i| offset[i].checked_add(size[i]).is_none_or(|end| end > level[i])) || objects::image_bytes(size, format, ty) != Some(bytes.len()) {
            return Err(Lost::Refused);
        }
        if bytes.is_empty() {
            return Ok(());
        }
        let target = self.bind_for_upload(cx, at.texture)?;
        let [x, y, z] = offset.map(|s| s as i32);
        let [w, h, d] = size.map(|s| s as i32);
        let data = glow::PixelUnpackData::Slice(Some(bytes));
        if matches!(target, gl::TEXTURE_3D | gl::TEXTURE_2D_ARRAY) {
            self.gl.tex_sub_image_3d(target, at.level as i32, x, y, z, w, h, d, format, ty, data);
        } else {
            let face = if target == gl::TEXTURE_CUBE_MAP { gl::TEXTURE_CUBE_MAP_POSITIVE_X + at.face } else { target };
            self.gl.tex_sub_image_2d(face, at.level as i32, x, y, w, h, format, ty, data);
        }
        Ok(())
    }

    unsafe fn storage_all(&mut self, cx: &Context, texture: u32) -> DeviceResult {
        let t = cx.textures.get(&texture).ok_or(Lost::Refused)?;
        // Older mutable images past this allocation do not belong to it.
        let levels = t.immutable_levels;
        if !(1..=32).contains(&levels) {
            return Err(Lost::Refused);
        }
        let first = Image { texture, face: 0, level: 0 };
        let [w, h, d] = self.level_size(cx, first)?.map(|s| s as i32);
        let fmt = t.level(0, 0).ok_or(Lost::Refused)?.fmt;
        let (internal, format, ty) = crate::device::storage(&fmt);
        let target = self.bind_for_upload(cx, texture)?;
        self.objects.set_swizzle(&self.gl, texture, &fmt)?;
        if matches!(target, gl::TEXTURE_3D | gl::TEXTURE_2D_ARRAY) {
            self.gl.tex_storage_3d(target, levels as i32, internal, w, h, d);
        } else {
            self.gl.tex_storage_2d(target, levels as i32, internal, w, h);
        }
        self.check()?;
        // Immutable storage starts undefined: zero it all.
        let faces = if target == gl::TEXTURE_CUBE_MAP { 6 } else { 1 };
        for face in 0..faces {
            for level in 0..levels {
                let at = Image { texture, face, level };
                let size = self.level_size(cx, at)?;
                let bytes = objects::zeros(objects::image_bytes(size, format, ty).ok_or(Lost::Memory)?)?;
                self.region(cx, at, [0; 3], size, format, ty, &bytes)?;
            }
        }
        self.check()
    }

    unsafe fn read_now(&mut self, cx: &Context, rect: [i32; 4], wide: bool) -> DeviceResult<Vec<u8>> {
        let (w, h) = (rect[2].max(0) as usize, rect[3].max(0) as usize);
        let pixels = w.checked_mul(h).filter(|&n| n <= MAX_PIXELS).ok_or(Lost::Refused)?;
        let out_pixel = if wide { 16 } else { 4 };
        let mut out = objects::zeros(pixels * out_pixel)?;
        let (width, height) = self.bind_read(cx)?;
        let Some(part) = inside(rect, width, height) else { return Ok(out) };
        let fmt = cx.read_color_format();
        let (format, ty, pixel) = match fmt {
            Some(f) if f.kind == Kind::Int => (gl::RGBA_INTEGER, gl::INT, 16),
            Some(f) if f.kind == Kind::Uint => (gl::RGBA_INTEGER, gl::UNSIGNED_INT, 16),
            Some(f) if f.kind == Kind::Float && f.float => (gl::RGBA, gl::FLOAT, 16),
            _ => (gl::RGBA, gl::UNSIGNED_BYTE, 4),
        };
        let stride = part[2] as usize * pixel;
        let len = stride * part[3] as usize;
        let buffer = self.pack(part, format, ty, len)?;
        self.wait()?;
        let got = self.unpack(buffer, len)?;
        self.check()?;
        let (dx, dy) = ((part[0] as i64 - rect[0] as i64) as usize, (part[1] as i64 - rect[1] as i64) as usize);
        for (row, source) in got.chunks_exact(stride.max(1)).enumerate() {
            let at = ((dy + row) * w + dx) * out_pixel;
            let target = &mut out[at..at + part[2] as usize * out_pixel];
            convert(source, ty, target, wide);
        }
        Ok(out)
    }
}

/// One row as read from the device into what `read` promises.
pub(crate) fn convert(source: &[u8], ty: u32, out: &mut [u8], wide: bool) {
    match (ty, wide) {
        (gl::UNSIGNED_BYTE, false) | (gl::FLOAT | gl::INT | gl::UNSIGNED_INT, true) => out.copy_from_slice(source),
        // A float buffer read as bytes clamps.
        (gl::FLOAT, false) => {
            for (o, c) in out.iter_mut().zip(source.chunks_exact(4)) {
                *o = (f32::from_le_bytes([c[0], c[1], c[2], c[3]]).clamp(0.0, 1.0) * 255.0).round() as u8;
            }
        }
        (gl::UNSIGNED_BYTE, true) => {
            for (o, &c) in out.chunks_exact_mut(4).zip(source) {
                o.copy_from_slice(&(c as f32 / 255.0).to_le_bytes());
            }
        }
        // Integers cannot be read as bytes: zero.
        _ => out.fill(0),
    }
}

unsafe fn upload(g: &glow::Context, location: &glow::UniformLocation, base: &Base, cells: &[u32]) -> DeviceResult {
    let l = Some(location);
    let floats = || cells.iter().map(|&c| f32::from_bits(c)).collect::<Vec<f32>>();
    let ints = || cells.iter().map(|&c| c as i32).collect::<Vec<i32>>();
    match base {
        Base::Sampler { .. } => g.uniform_1_i32_slice(l, &ints()),
        Base::Vector(Scalar::Float, 1) => g.uniform_1_f32_slice(l, &floats()),
        Base::Vector(Scalar::Float, 2) => g.uniform_2_f32_slice(l, &floats()),
        Base::Vector(Scalar::Float, 3) => g.uniform_3_f32_slice(l, &floats()),
        Base::Vector(Scalar::Float, 4) => g.uniform_4_f32_slice(l, &floats()),
        Base::Vector(Scalar::Int | Scalar::Bool, 1) => g.uniform_1_i32_slice(l, &ints()),
        Base::Vector(Scalar::Int | Scalar::Bool, 2) => g.uniform_2_i32_slice(l, &ints()),
        Base::Vector(Scalar::Int | Scalar::Bool, 3) => g.uniform_3_i32_slice(l, &ints()),
        Base::Vector(Scalar::Int | Scalar::Bool, 4) => g.uniform_4_i32_slice(l, &ints()),
        Base::Vector(Scalar::Uint, 1) => g.uniform_1_u32_slice(l, cells),
        Base::Vector(Scalar::Uint, 2) => g.uniform_2_u32_slice(l, cells),
        Base::Vector(Scalar::Uint, 3) => g.uniform_3_u32_slice(l, cells),
        Base::Vector(Scalar::Uint, 4) => g.uniform_4_u32_slice(l, cells),
        Base::Matrix(2, 2) => g.uniform_matrix_2_f32_slice(l, false, &floats()),
        Base::Matrix(3, 3) => g.uniform_matrix_3_f32_slice(l, false, &floats()),
        Base::Matrix(4, 4) => g.uniform_matrix_4_f32_slice(l, false, &floats()),
        Base::Matrix(2, 3) => g.uniform_matrix_2x3_f32_slice(l, false, &floats()),
        Base::Matrix(2, 4) => g.uniform_matrix_2x4_f32_slice(l, false, &floats()),
        Base::Matrix(3, 2) => g.uniform_matrix_3x2_f32_slice(l, false, &floats()),
        Base::Matrix(3, 4) => g.uniform_matrix_3x4_f32_slice(l, false, &floats()),
        Base::Matrix(4, 2) => g.uniform_matrix_4x2_f32_slice(l, false, &floats()),
        Base::Matrix(4, 3) => g.uniform_matrix_4x3_f32_slice(l, false, &floats()),
        _ => return Err(Lost::Refused),
    }
    Ok(())
}

// SAFETY of the unsafe blocks below: `run` has checked the thread and made the
// context current, and every size handed to GL was checked on the way.
impl Device for GlesDevice {
    fn float_linear(&self) -> bool {
        self.probe.has_extension("GL_OES_texture_float_linear")
    }
    fn float_blend(&self) -> bool {
        self.probe.has_extension("GL_EXT_float_blend")
    }
    fn drawing_buffer(&mut self, cx: &Context) -> DeviceResult {
        self.run(|d| unsafe {
            d.drawing(cx)?;
            d.clear_drawing(cx)?;
            d.check()
        })
    }

    fn tex_level(&mut self, cx: &Context, at: Image, data: Option<Pixels>) -> DeviceResult {
        self.run(|d| unsafe { d.level_upload(cx, at, data) })
    }

    fn tex_storage(&mut self, cx: &Context, texture: u32) -> DeviceResult {
        self.run(|d| unsafe { d.storage_all(cx, texture) })
    }

    fn tex_region(&mut self, cx: &Context, at: Image, offset: [u32; 3], size: [u32; 3], data: Pixels) -> DeviceResult {
        self.run(|d| unsafe {
            d.region(cx, at, offset, size, data.format, data.ty, &data.bytes)?;
            d.check()
        })
    }

    fn tex_copy(&mut self, cx: &Context, at: Image, offset: [u32; 3], source: [i32; 4]) -> DeviceResult {
        self.run(|d| unsafe {
            let level = d.level_size(cx, at)?;
            let size = [source[2].max(0) as u32, source[3].max(0) as u32, 1];
            if (0..3).any(|i| offset[i].checked_add(size[i]).is_none_or(|end| end > level[i])) {
                return Err(Lost::Refused);
            }
            let (width, height) = d.bind_read(cx)?;
            // What lies outside the framebuffer is left alone.
            let Some(part) = inside(source, width, height) else { return Ok(()) };
            let x = offset[0] as i32 + (part[0] - source[0]);
            let y = offset[1] as i32 + (part[1] - source[1]);
            let target = d.bind_for_upload(cx, at.texture)?;
            if matches!(target, gl::TEXTURE_3D | gl::TEXTURE_2D_ARRAY) {
                d.gl.copy_tex_sub_image_3d(target, at.level as i32, x, y, offset[2] as i32, part[0], part[1], part[2], part[3]);
            } else {
                let face = if target == gl::TEXTURE_CUBE_MAP { gl::TEXTURE_CUBE_MAP_POSITIVE_X + at.face } else { target };
                d.gl.copy_tex_sub_image_2d(face, at.level as i32, x, y, part[0], part[1], part[2], part[3]);
            }
            d.check()
        })
    }

    fn mipmap(&mut self, cx: &Context, texture: u32) -> DeviceResult {
        self.run(|d| unsafe {
            // The context has already listed the new images. Reopen the
            // range after a base-only draw, but never generate past it.
            let Some((base, max)) = cx.device_levels(texture) else { return Ok(()) };
            if max == base {
                return Ok(());
            }
            let target = d.bind_for_upload(cx, texture)?;
            d.objects.levels(&d.gl, texture, base, max);
            d.gl.generate_mipmap(target);
            d.check()
        })
    }

    fn renderbuffer(&mut self, cx: &Context, id: u32) -> DeviceResult {
        self.run(|d| unsafe {
            let max = d.max_size("MAX_RENDERBUFFER_SIZE");
            d.raster = None;
            d.objects.renderbuffer(&d.gl, cx, id, max)?;
            d.check()
        })
    }

    fn buffer(&mut self, cx: &Context, id: u32, range: Range<usize>, resized: bool) -> DeviceResult {
        self.run(|d| unsafe {
            d.objects.upload(&d.gl, cx, id, range, resized)?;
            if resized {
                d.check()?;
            }
            Ok(())
        })
    }

    fn clear(&mut self, cx: &Context, mask: u32) -> DeviceResult {
        self.run(|d| unsafe {
            let target = d.bind_draw(cx, None)?;
            let mut raster = Raster::of(cx, target);
            // The software path clears whatever rasterizer discard says.
            raster.discard = false;
            state::apply(&d.gl, &mut d.raster, raster);
            let c = cx.clear_color;
            d.gl.clear_color(c[0], c[1], c[2], c[3]);
            d.gl.clear_depth_f32(cx.clear_depth);
            d.gl.clear_stencil(cx.clear_stencil);
            d.gl.clear(mask & (gl::COLOR_BUFFER_BIT | gl::DEPTH_BUFFER_BIT | gl::STENCIL_BUFFER_BIT));
            Ok(())
        })
    }

    fn clear_color(&mut self, cx: &Context, index: usize, values: [f64; 4], kind: u8) -> DeviceResult {
        self.run(|d| unsafe {
            if index >= 4 {
                return Err(Lost::Refused);
            }
            let target = d.bind_draw(cx, None)?;
            let mut raster = Raster::of(cx, target);
            raster.discard = false;
            state::apply(&d.gl, &mut d.raster, raster);
            let index = index as u32;
            match kind {
                1 => d.gl.clear_buffer_i32_slice(COLOR, index, &values.map(|v| v as i64 as i32)),
                2 => d.gl.clear_buffer_u32_slice(COLOR, index, &values.map(|v| v as i64 as u32)),
                _ => d.gl.clear_buffer_f32_slice(COLOR, index, &values.map(|v| v as f32)),
            }
            Ok(())
        })
    }

    fn draw(&mut self, cx: &Context, call: &DrawCall) -> DeviceResult {
        self.run(|d| unsafe { d.draw_now(cx, call) })
    }

    fn blit(&mut self, cx: &Context, source: [i32; 4], destination: [i32; 4], mask: u32, filter: u32) -> DeviceResult {
        self.run(|d| unsafe {
            d.bind_read(cx)?;
            let target = d.bind_draw(cx, None)?;
            state::apply(&d.gl, &mut d.raster, Raster::of(cx, target));
            let (s, t) = (source, destination);
            d.gl.blit_framebuffer(s[0], s[1], s[2], s[3], t[0], t[1], t[2], t[3], mask, filter);
            // A blit ignores the colour mask: give a drawing buffer without
            // alpha its ones back where it was written.
            if target.default && !cx.alpha_channel && mask & gl::COLOR_BUFFER_BIT != 0 {
                let low = |a: i32, b: i32| a.min(b) as i64;
                let size = |a: i32, b: i32| (a as i64 - b as i64).abs().min(i32::MAX as i64) as i32;
                let written = [low(t[0], t[2]) as i32, low(t[1], t[3]) as i32, size(t[0], t[2]), size(t[1], t[3])];
                let mut part = inside(written, cx.width, cx.height);
                if cx.scissor_enabled {
                    let c = cx.scissor_rect();
                    part = part.and_then(|p| {
                        let moved = [c[0].saturating_sub(p[0]), c[1].saturating_sub(p[1]), c[2], c[3]];
                        inside(moved, p[2] as u32, p[3] as u32).map(|q| [p[0] + q[0], p[1] + q[1], q[2], q[3]])
                    });
                }
                if let Some(p) = part {
                    d.raster = None;
                    d.gl.enable(SCISSOR_TEST);
                    d.gl.scissor(p[0], p[1], p[2], p[3]);
                    d.gl.disable(0x8C89); // rasterizer discard
                    d.gl.color_mask(false, false, false, true);
                    d.gl.clear_color(0.0, 0.0, 0.0, 1.0);
                    d.gl.clear(gl::COLOR_BUFFER_BIT);
                }
            }
            d.check()
        })
    }

    fn read(&mut self, cx: &Context, rect: [i32; 4], wide: bool) -> DeviceResult<Vec<u8>> {
        self.run(|d| unsafe { d.read_now(cx, rect, wide) })
    }

    fn picture(&mut self, cx: &Context) -> DeviceResult<Vec<u8>> {
        self.run(|d| unsafe {
            let fbo = d.drawing(cx)?;
            let (width, height) = (cx.width, cx.height);
            let stride = width as usize * 4;
            let len = stride * height as usize;
            if len == 0 {
                return Ok(Vec::new());
            }
            d.gl.bind_framebuffer(gl::READ_FRAMEBUFFER, Some(fbo));
            d.gl.read_buffer(gl::COLOR_ATTACHMENT0);
            let buffer = d.pack([0, 0, width as i32, height as i32], gl::RGBA, gl::UNSIGNED_BYTE, len)?;
            d.wait()?;
            let mut out = d.unpack(buffer, len)?;
            d.check()?;
            flip_rows(&mut out, stride);
            if !cx.alpha_channel {
                out.chunks_exact_mut(4).for_each(|c| c[3] = 255);
            }
            Ok(out)
        })
    }

    fn picture_begin(&mut self) -> DeviceResult<bool> {
        let begun = GlesDevice::picture_begin(self);
        self.lost.map_or(Ok(begun), Err)
    }

    fn picture_poll(&mut self) -> DeviceResult<Option<Vec<u8>>> {
        let picture = GlesDevice::picture_poll(self);
        self.lost.map_or(Ok(picture), Err)
    }

    fn feedback(&mut self, cx: &Context, buffer: u32, range: Range<usize>) -> DeviceResult<Vec<u8>> {
        self.run(|d| unsafe {
            let len = cx.buffers.get(&buffer).map_or(0, |b| b.bytes.len());
            let b = d.objects.buffers.get(&buffer).ok_or(Lost::Refused)?;
            if range.start > range.end || range.end > len || range.end > b.len {
                return Err(Lost::Refused);
            }
            let b = b.buffer;
            d.wait()?;
            d.gl.bind_buffer(glow::COPY_READ_BUFFER, Some(b));
            let out = d.copy_out(glow::COPY_READ_BUFFER, range.start, range.end - range.start);
            d.gl.bind_buffer(glow::COPY_READ_BUFFER, None);
            d.check()?;
            out
        })
    }

    fn samples_passed(&mut self) -> DeviceResult<u64> {
        self.run(|d| unsafe {
            let previous = *d.samples.get_or_insert(0);
            let Some(q) = d.query.take() else { return Ok(previous) };
            d.gl.end_query(glow::ANY_SAMPLES_PASSED);
            d.wait()?;
            let start = Instant::now();
            while d.gl.get_query_parameter_u32(q, glow::QUERY_RESULT_AVAILABLE) == 0 {
                if start.elapsed() > d.timeout {
                    return Err(Lost::Timeout);
                }
                std::thread::yield_now();
            }
            let passed = d.gl.get_query_parameter_u32(q, glow::QUERY_RESULT) != 0;
            let total = previous.saturating_add(u64::from(passed));
            d.samples = Some(total);
            d.gl.delete_query(q);
            d.check()?;
            Ok(total)
        })
    }

    fn release(&mut self, resource: Resource) -> DeviceResult {
        self.run(|d| unsafe {
            d.objects.release(&d.gl, resource);
            d.check()
        })
    }

    fn finish(&mut self) -> DeviceResult {
        self.run(|d| unsafe {
            d.wait()?;
            d.check()
        })
    }

    fn flush(&mut self) -> DeviceResult {
        self.run(|d| unsafe {
            d.gl.flush();
            Ok(())
        })
    }

    fn sweep(&mut self, cx: &Context) {
        // A failure is remembered and told by the next call.
        let _ = self.run(|d| unsafe {
            d.objects.sweep(&d.gl, cx);
            d.gl.bind_vertex_array(Some(d.vertex_array));
            d.check()
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn draws_only_enable_present_fragment_outputs() {
        let color = gl::COLOR_ATTACHMENT0;
        assert_eq!(draw_attachment(0, true, Some(&[None; 4])), gl::NONE);
        let sparse = [None, Some(Scalar::Uint), None, Some(Scalar::Float)];
        let enabled = [true, true, true, false];
        let selected = |outputs| std::array::from_fn::<_, 4, _>(|i| draw_attachment(i, enabled[i], outputs));
        assert_eq!(selected(Some(&sparse)), [gl::NONE, color + 1, gl::NONE, gl::NONE]);
        assert_eq!(selected(None), [color, color + 1, color + 2, gl::NONE]);
        let broadcast = [Some(Scalar::Float); 4];
        assert_eq!(selected(Some(&broadcast)), selected(None));
        assert_eq!(draw_attachment(0, false, None), gl::NONE);
    }

    #[test]
    fn rectangles_are_cut_to_the_image_without_overflow() {
        assert_eq!(inside([-2, 1, 4, 10], 8, 4), Some([0, 1, 2, 3]));
        assert_eq!(inside([8, 0, 1, 1], 8, 4), None);
        assert_eq!(inside([i32::MAX, i32::MIN, i32::MAX, i32::MAX], 8, 4), None);
        assert_eq!(inside([i32::MIN, 0, i32::MAX, 1], 8, 4), None);
    }

    #[test]
    fn rows_flip_and_reads_convert() {
        let mut p = vec![1, 2, 3, 4, 5, 6];
        flip_rows(&mut p, 2);
        assert_eq!(p, [5, 6, 3, 4, 1, 2]);
        let mut out = [7u8; 4];
        let floats: Vec<u8> = [2.0f32, 0.5, -1.0, 1.0].iter().flat_map(|f| f.to_le_bytes()).collect();
        convert(&floats, gl::FLOAT, &mut out, false);
        assert_eq!(out, [255, 128, 0, 255]);
        convert(&[0; 16], gl::INT, &mut out, false);
        assert_eq!(out, [0; 4]);
    }
}
