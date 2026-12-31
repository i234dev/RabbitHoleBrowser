//! Experimental software WebGL rendering. See README.md
//! for the supported GLSL subset and explicit implementation limits.
#[cfg(test)]
mod alloc_count;
mod blend;
pub mod client;
pub mod command;
mod defer;
#[cfg(test)]
mod device_tests;
#[cfg(test)]
mod rule_tests;
pub mod device;
mod format;
mod framebuffer;
pub mod gl;
pub mod loopback;
pub mod messages;
// Exercise the device's pure unit tests without requiring EGL or making a
// GPU context. In the application the backend is strictly opt-in.
#[cfg(any(feature = "gles", all(test, not(target_arch = "wasm32"))))]
pub mod gles;
mod pool;
mod preprocessor;
mod raster;
mod glsl;
mod program;
mod remote;
pub mod service;
#[cfg(unix)]
pub mod service_replay;
mod texture;
pub mod trace;
mod vertex_array;
pub mod wire;
use glsl::types::{Scalar, Type};
use program::{Executable, Memory};
use std::sync::Arc;
use std::collections::BTreeMap;
pub use defer::{default_framebuffer_rasters, set_stop_check};
pub use pool::{set_cpu_clock, set_worker_start, vertex_time, waited};
pub use texture::{Unpack, MAX_TEXTURE_UNITS};

pub const MAX_DIMENSION: u32 = 4096;
pub const MAX_PIXELS: usize = 4_194_304;
pub const MAX_VERTEX_ATTRIBS: u32 = 16;
/// Largest single buffer object.
const MAX_BUFFER_BYTES: usize = 64 * 1024 * 1024;
/// All live buffer objects of one context together. Scenes built from many
/// meshes (one vertex buffer per attribute) need well over one buffer's worth;
/// a 64 MiB total made later uploads fail with OUT_OF_MEMORY and the meshes
/// silently vanish. This bounds memory like the texture and renderbuffer totals.
const MAX_TOTAL_BUFFER_BYTES: usize = 512 * 1024 * 1024;
const MAX_SHADER_SOURCE: usize = 4 * 1024 * 1024;
/// Live source, compiled stages and linked programs of one context.
const MAX_SHADER_BYTES: usize = 64 * 1024 * 1024;
const MAX_UNIFORM_BUFFER_BINDINGS: u32 = 24;
/// Index and vertex counts a single draw may process (memory stays bounded by the work guard).
const MAX_DRAW_VERTICES: u32 = 4_194_304;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidEnum,
    InvalidValue,
    InvalidOperation,
    InvalidFramebufferOperation,
    OutOfMemory,
    /// The device of a remote context gave up (CONTEXT_LOST_WEBGL).
    ContextLost,
}
impl Error {
    pub fn code(self) -> u32 {
        match self {
            Self::InvalidEnum => gl::INVALID_ENUM,
            Self::InvalidValue => gl::INVALID_VALUE,
            Self::InvalidOperation => gl::INVALID_OPERATION,
            Self::InvalidFramebufferOperation => gl::INVALID_FRAMEBUFFER_OPERATION,
            Self::OutOfMemory => gl::OUT_OF_MEMORY,
            Self::ContextLost => gl::CONTEXT_LOST_WEBGL,
        }
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for Error {}
type Result<T> = std::result::Result<T, Error>;
#[derive(Clone, Debug)]
struct ShaderObject {
    kind: u32,
    source: Arc<str>,
    compiled: Option<ShaderBuild>,
    log: String,
    deleted: bool,
}

/// A successful compilation outlives changes to shaderSource and extensions.
/// The first link can move the compiled stage straight into its executable.
/// A later link rebuilds it with exactly the original inputs.
#[derive(Clone, Debug)]
struct ShaderBuild {
    source: Arc<str>,
    limits: glsl::Limits,
    bytes: usize,
    cached: Option<glsl::Compiled>,
}

impl ShaderBuild {
    fn storage_bytes(&self) -> usize {
        self.source.len() + if self.cached.is_some() { self.bytes } else { 0 }
    }
}

impl ShaderObject {
    fn storage_bytes(&self) -> usize {
        let Some(build) = &self.compiled else { return self.source.len() };
        let other = if Arc::ptr_eq(&self.source, &build.source) { 0 } else { self.source.len() };
        build.storage_bytes() + other
    }
}

#[derive(Clone, Debug, Default)]
struct Program {
    attached: Vec<u32>,
    executable: Option<Arc<Executable>>,
    /// Includes the generated source reservation, excludes uniform values.
    executable_bytes: usize,
    /// Uniform values of `executable`.
    memory: Arc<Memory>,
    log: String,
    deleted: bool,
    bindings: BTreeMap<String, u32>,
    validated: bool,
    /// transformFeedbackVaryings: names and INTERLEAVED/SEPARATE mode.
    feedback: (Vec<String>, u32),
}
/// Transform feedback object state (GLES 3.0 §2.15).
#[derive(Clone, Debug, Default)]
pub(crate) struct Feedback {
    /// Indexed TRANSFORM_FEEDBACK_BUFFER bindings: (buffer, offset, size; 0 = whole buffer).
    pub buffers: [(u32, usize, usize); 4],
    pub active: bool,
    pub paused: bool,
    pub mode: u32,
    /// Bytes written per binding since begin.
    pub written: [usize; 4],
    pub primitives: u64,
    pub program: u32,
}
#[derive(Clone, Debug, Default)]
struct Buffer {
    target: Option<u32>,
    deleted: bool,
    bytes: Vec<u8>,
    /// Changes with the contents (the highest-index cache of remote draws).
    version: u64,
}
#[derive(Clone, Copy, Debug)]
struct Attribute {
    enabled: bool,
    buffer: u32,
    size: u32,
    kind: u32,
    normalized: bool,
    stride: u32,
    offset: usize,
    divisor: u32,
    /// Set by vertexAttribIPointer: values are read as integers, unconverted.
    integer: bool,
}
impl Default for Attribute {
    fn default() -> Self {
        Self {
            enabled: false,
            buffer: 0,
            size: 4,
            kind: gl::FLOAT,
            normalized: false,
            stride: 0,
            offset: 0,
            divisor: 0,
            integer: false,
        }
    }
}

/// Reflection of a linked, active shader input or uniform.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveInfo {
    pub name: String,
    pub size: i32,
    pub kind: u32,
}

/// A context owns its resources; handles are never reused. Pixels for
/// presentation are RGBA bytes in top-left order. read_pixels uses GL's
/// lower-left origin and returns rows from bottom to top.
#[derive(Debug)]
pub struct Context {
    /// (unit, target slot, complete) of the textures the current draw samples; empty outside draws.
    complete_cache: Vec<(u32, usize, bool)>,
    /// Vertex shader runs so far (tests count work with it).
    vertex_runs: u64,
    /// Shades vertices as a shader that carries state must: every index, on
    /// the calling thread. The reference of the tests.
    #[cfg(test)]
    serial_vertices: bool,
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    depth: Vec<f32>,
    /// Default framebuffer stencil (empty without a stencil channel).
    stencil: Vec<u8>,
    /// Color images of draw buffers 1–3 while drawing to a framebuffer object.
    extra_colors: Vec<Option<Vec<u8>>>,
    /// Integer/float draw images by draw buffer, while drawing to a framebuffer.
    wide_colors: [Option<framebuffer::WideImage>; framebuffer::MAX_COLOR_ATTACHMENTS],
    /// Depth precision of the current depth image (16, 24 or 32).
    depth_bits: u8,
    stencil_channel: bool,
    stencil_test: bool,
    /// Per face (front, back): func, ref, value mask, fail, zfail, zpass, write mask.
    stencil_ops: [[u32; 7]; 2],
    clear_stencil: i32,
    viewport: [i64; 4],
    scissor: [i64; 4],
    scissor_enabled: bool,
    clear_color: [f32; 4],
    clear_depth: f32,
    color_mask: [bool; 4],
    alpha_channel: bool,
    default_depth_channel: bool,
    default_read_color: bool,
    default_draw_color: bool,
    blend: blend::BlendState,
    depth_mask: bool,
    depth_test: bool,
    depth_func: u32,
    front_face: u32,
    cull: bool,
    cull_mode: u32,
    polygon_offset: bool,
    polygon_offset_values: (f32, f32),
    depth_range: (f32, f32),
    context_version: u32,
    /// Transform feedback objects; 0 is the default one.
    feedbacks: BTreeMap<u32, Feedback>,
    current_feedback: u32,
    rasterizer_discard: bool,
    /// Fragments that passed the depth test, for occlusion queries.
    samples_passed: u64,
    /// Draws into the default framebuffer that are recorded, not rasterised,
    /// and what is known about the planes (see `defer.rs`).
    deferral: defer::Deferral,
    /// WebGL extensions enabled through getExtension.
    extensions: std::collections::BTreeSet<String>,
    max_glsl_version: u32,
    current_vertex_array: u32,
    vertex_arrays: BTreeMap<u32, vertex_array::VertexArray>,
    /// Whether 32-bit float images can be blended into (EXT_float_blend).
    float_blend: bool,
    attribute_constants: [[f32; 4]; MAX_VERTEX_ATTRIBS as usize],
    attribute_int_constants: [Option<([u32; 4], bool)>; MAX_VERTEX_ATTRIBS as usize],
    next_id: u32,
    next_location: i32,
    shaders: BTreeMap<u32, ShaderObject>,
    programs: BTreeMap<u32, Program>,
    buffers: BTreeMap<u32, Arc<Buffer>>,
    array_buffer: u32,
    /// WebGL 2 generic binding points (copy, uniform, transform feedback, pixel buffers).
    other_buffers: BTreeMap<u32, u32>,
    /// Indexed uniform buffer bindings: (buffer, offset, size; 0 = whole buffer).
    uniform_bindings: Vec<(u32, usize, usize)>,
    element_buffer: u32,
    current_program: u32,
    attributes: [Attribute; MAX_VERTEX_ATTRIBS as usize],
    buffer_bytes: usize,
    textures: BTreeMap<u32, Arc<texture::Texture>>,
    bound_textures: [u32; MAX_TEXTURE_UNITS as usize],
    /// Cube map, 3D and 2D array bindings per unit.
    bound_other: [[u32; 3]; MAX_TEXTURE_UNITS as usize],
    samplers: BTreeMap<u32, texture::Params>,
    bound_samplers: [u32; MAX_TEXTURE_UNITS as usize],
    active_texture_unit: usize,
    texture_bytes: usize,
    framebuffers: BTreeMap<u32, framebuffer::Framebuffer>,
    renderbuffers: BTreeMap<u32, framebuffer::Renderbuffer>,
    draw_framebuffer: u32,
    read_framebuffer: u32,
    renderbuffer_binding: u32,
    renderbuffer_bytes: usize,
    drawing_to_texture: bool,
    /// The device keeps the pixels: nothing here holds texels.
    remote: bool,
    /// The client and service must agree on link status, including when
    /// the service uses a software context for replay.
    translate_shaders: bool,
    /// Includes the generated source reservation even on a validation proxy.
    shader_bytes: usize,
    /// Of that, live translated source actually retained for the driver.
    emitted_bytes: usize,
    /// Keeps the pixels and does the work instead of the software rasteriser.
    /// Behind a lock so that queries can read back; empty during a call.
    device: std::sync::Mutex<Option<Box<dyn device::Device>>>,
    /// Why the device gave up.
    lost: std::sync::OnceLock<device::Lost>,
    /// Buffers transform feedback wrote in the device: our bytes are stale.
    gpu_written: std::collections::BTreeSet<u32>,
    index_ranges: BTreeMap<remote::IndexKey, remote::IndexRange>,
    buffer_version: u64,
}
fn filled<T: Clone>(n: usize, v: T) -> Result<Vec<T>> {
    let mut out = Vec::new();
    out.try_reserve_exact(n).map_err(|_| Error::OutOfMemory)?;
    out.resize(n, v);
    Ok(out)
}
fn dimensions(w: u32, h: u32) -> Result<usize> {
    let n = (w as usize)
        .checked_mul(h as usize)
        .ok_or(Error::OutOfMemory)?;
    if w > MAX_DIMENSION || h > MAX_DIMENSION || n > MAX_PIXELS {
        return Err(Error::OutOfMemory);
    }
    Ok(n)
}
fn clamp(v: f32) -> f32 {
    if v.is_nan() {
        0.
    } else {
        v.clamp(0., 1.)
    }
}
fn byte(v: f32) -> u8 {
    (clamp(v) * 255.).round() as u8
}
impl Context {
    pub fn new(width: u32, height: u32) -> Result<Self> {
        let n = dimensions(width, height)?;
        let mut context = Self::blank(width, height);
        context.rgba = filled(n * 4, 0)?;
        context.depth = filled(n, 1.)?;
        Ok(context)
    }
    /// The state of a new context, without planes.
    fn blank(width: u32, height: u32) -> Self {
        Self {
            complete_cache: Vec::new(),
            vertex_runs: 0,
            #[cfg(test)]
            serial_vertices: false,
            width,
            height,
            rgba: Vec::new(),
            depth: Vec::new(),
            stencil: Vec::new(),
            extra_colors: vec![None, None, None],
            wide_colors: Default::default(),
            depth_bits: 32,
            stencil_channel: false,
            stencil_test: false,
            stencil_ops: [[gl::ALWAYS, 0, u32::MAX, gl::KEEP, gl::KEEP, gl::KEEP, u32::MAX]; 2],
            clear_stencil: 0,
            viewport: [0, 0, width as i64, height as i64],
            scissor: [0, 0, width as i64, height as i64],
            scissor_enabled: false,
            clear_color: [0.; 4],
            clear_depth: 1.,
            color_mask: [true; 4],
            alpha_channel: true,
            default_depth_channel: true,
            default_read_color: true,
            default_draw_color: true,
            blend: blend::BlendState::default(),
            depth_mask: true,
            depth_test: false,
            depth_func: gl::LESS,
            front_face: gl::CCW,
            cull: false,
            cull_mode: gl::BACK,
            polygon_offset: false,
            polygon_offset_values: (0.0, 0.0),
            depth_range: (0.0, 1.0),
            context_version: 1,
            feedbacks: BTreeMap::from([(0, Feedback::default())]),
            current_feedback: 0,
            rasterizer_discard: false,
            samples_passed: 0,
            deferral: defer::Deferral::default(),
            extensions: std::collections::BTreeSet::new(),
            max_glsl_version: 100,
            current_vertex_array: 0,
            vertex_arrays: BTreeMap::from([(0, vertex_array::VertexArray::default())]),
            float_blend: true,
            attribute_constants: [[0., 0., 0., 1.]; MAX_VERTEX_ATTRIBS as usize],
            attribute_int_constants: [None; MAX_VERTEX_ATTRIBS as usize],
            next_id: 1,
            next_location: 0,
            shaders: BTreeMap::new(),
            programs: BTreeMap::new(),
            buffers: BTreeMap::new(),
            array_buffer: 0,
            other_buffers: BTreeMap::new(),
            uniform_bindings: vec![(0, 0, 0); MAX_UNIFORM_BUFFER_BINDINGS as usize],
            element_buffer: 0,
            current_program: 0,
            attributes: [Attribute::default(); MAX_VERTEX_ATTRIBS as usize],
            buffer_bytes: 0,
            textures: BTreeMap::new(),
            bound_textures: [0; MAX_TEXTURE_UNITS as usize],
            bound_other: [[0; 3]; MAX_TEXTURE_UNITS as usize],
            samplers: BTreeMap::new(),
            bound_samplers: [0; MAX_TEXTURE_UNITS as usize],
            active_texture_unit: 0,
            texture_bytes: 0,
            framebuffers: BTreeMap::new(),
            renderbuffers: BTreeMap::new(),
            draw_framebuffer: 0,
            read_framebuffer: 0,
            renderbuffer_binding: 0,
            renderbuffer_bytes: 0,
            drawing_to_texture: false,
            remote: false,
            translate_shaders: false,
            shader_bytes: 0,
            emitted_bytes: 0,
            device: Default::default(),
            lost: Default::default(),
            gpu_written: Default::default(),
            index_ranges: BTreeMap::new(),
            buffer_version: 0,
        }
    }
    /// Backend-only shader language ceiling, not a WebGL version or context.
    /// 300 admits both GLSL ES 1.00 and 3.00 sources; new() admits only 1.00.
    /// A program's stages must still use the same source version.
    pub fn new_with_glsl_version(width: u32, height: u32, max_version: u32) -> Result<Self> {
        if !matches!(max_version, 100 | 300) {
            return Err(Error::InvalidValue);
        }
        let mut context = Self::new(width, height)?;
        context.max_glsl_version = max_version;
        Ok(context)
    }
    /// Enables a WebGL extension (names as getExtension reports them).
    pub fn enable_extension(&mut self, name: &str) {
        self.extensions.insert(name.to_string());
    }
    pub(crate) fn has_ext(&self, name: &str) -> bool {
        self.extensions.contains(name)
    }
    /// Compare before and after a draw interval to implement an occlusion
    /// query. A remote device may return only the number of nonempty
    /// intervals since the first query.
    pub fn samples_passed(&self) -> u64 {
        if self.remote {
            // A lost context has no count.
            return self.device_call(|d, _| d.samples_passed()).unwrap_or(0);
        }
        self.samples_passed
    }
    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }
    pub fn framebuffer_rgba(&self) -> &[u8] {
        &self.rgba
    }
    /// The drawing buffer as RGBA8, top row first, deferred draws included.
    pub fn picture(&mut self) -> Result<Vec<u8>> {
        self.alive()?;
        if self.remote {
            let len = self.width as usize * self.height as usize * 4;
            return self.device_bytes(len, |d, cx| d.picture(cx));
        }
        self.flush_deferred();
        let mut out = filled(self.rgba.len(), 0)?;
        out.copy_from_slice(&self.rgba);
        Ok(out)
    }
    /// Clear the replacement drawing buffer, preserving GL state and resources.
    pub fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        self.alive()?;
        let n = dimensions(width, height)?;
        if self.remote {
            (self.width, self.height) = (width, height);
            self.deferral.forget();
            return self.device_call(|d, cx| d.drawing_buffer(cx));
        }
        let rgba = filled(n * 4, 0)?;
        let depth = filled(n, 1.)?;
        self.rgba = rgba;
        if !self.alpha_channel {
            for pixel in self.rgba.chunks_exact_mut(4) {
                pixel[3] = 255;
            }
        }
        self.depth = depth;
        self.deferral.forget();
        self.stencil = if self.stencil_channel { filled(n, 0u8)? } else { Vec::new() };
        self.width = width;
        self.height = height;
        Ok(())
    }
    /// Gives the default framebuffer the contents `resize` to the same size would: cleared
    /// color (opaque alpha without an alpha channel), depth 1 and stencil 0. The buffers are
    /// reused, so presenting a frame does not reallocate them.
    pub fn reset_drawing_buffer(&mut self) {
        if self.remote {
            self.remote_drawing_buffer();
        }
        self.rgba.fill(0);
        if !self.alpha_channel {
            for pixel in self.rgba.chunks_exact_mut(4) {
                pixel[3] = 255;
            }
        }
        self.depth.fill(1.);
        self.stencil.fill(0);
        self.deferral.drawn = false;
    }
    pub fn viewport(&mut self, x: i32, y: i32, w: u32, h: u32) -> Result<()> {
        self.alive()?;
        if w > i32::MAX as u32 || h > i32::MAX as u32 {
            return Err(Error::InvalidValue);
        }
        self.viewport = [
            x as i64,
            y as i64,
            w.min(MAX_DIMENSION) as i64,
            h.min(MAX_DIMENSION) as i64,
        ];
        Ok(())
    }
    pub fn scissor(&mut self, x: i32, y: i32, w: u32, h: u32) -> Result<()> {
        self.alive()?;
        if w > i32::MAX as u32 || h > i32::MAX as u32 {
            return Err(Error::InvalidValue);
        }
        self.scissor = [x as i64, y as i64, w as i64, h as i64];
        Ok(())
    }
    pub fn viewport_rect(&self) -> [i32; 4] {
        self.viewport.map(|v| v as i32)
    }
    pub fn scissor_rect(&self) -> [i32; 4] {
        self.scissor.map(|v| v as i32)
    }
    pub fn enable_scissor(&mut self, on: bool) {
        self.scissor_enabled = on;
    }
    pub fn clear_color(&mut self, color: [f32; 4]) {
        // WebGL 1 clamps the clear color; WebGL 2 and WEBGL_color_buffer_float keep it
        // for float buffers (normalized buffers clamp when written).
        self.clear_color = if self.webgl2() || self.legacy_float_targets(false) || self.legacy_float_targets(true) { color } else { color.map(clamp) };
    }
    pub fn clear_depth(&mut self, v: f32) {
        self.clear_depth = clamp(v);
    }
    pub fn color_mask(&mut self, v: [bool; 4]) {
        self.color_mask = v;
    }
    pub fn depth_mask(&mut self, on: bool) {
        self.depth_mask = on;
    }
    pub fn set_stencil_channel(&mut self, on: bool) {
        if self.remote {
            if std::mem::replace(&mut self.stencil_channel, on) != on {
                self.remote_drawing_buffer();
            }
            return;
        }
        self.stencil_channel = on;
        let n = self.width as usize * self.height as usize;
        self.stencil = if on { vec![0; n] } else { Vec::new() };
    }
    pub fn enable_stencil(&mut self, on: bool) {
        self.stencil_test = on;
    }
    pub fn stencil_state(&mut self, faces: [[u32; 7]; 2]) {
        self.stencil_ops = faces;
    }
    pub fn clear_stencil_value(&mut self, v: i32) {
        self.clear_stencil = v;
    }
    /// Stencil test and update for one fragment; returns whether it passed the stencil test.
    /// `depth` is None before the depth test (stencil fail), Some(pass) after it.
    pub(crate) fn stencil_apply(&mut self, at: usize, front: bool, depth: Option<bool>) -> bool {
        if !self.stencil_test || self.stencil.is_empty() || at >= self.stencil.len() {
            return true;
        }
        let (pass, new) = self.stencil_step(self.stencil[at], front, depth);
        if let Some(new) = new {
            self.stencil[at] = new;
        }
        pass
    }
    /// Stencil test of one fragment over the stored value `cur`: whether it
    /// passed, and the value to store when the operation writes one.
    pub(crate) fn stencil_step(&self, cur: u8, front: bool, depth: Option<bool>) -> (bool, Option<u8>) {
        let f = self.stencil_ops[if front { 0 } else { 1 }];
        let (func, r, mask, writemask) = (f[0], (f[1] as i32).clamp(0, 255) as u32, f[2], f[6]);
        let cur = cur as u32;
        let (a, b) = (r & mask, cur & mask);
        let pass = match func {
            gl::NEVER => false,
            gl::LESS => a < b,
            gl::LEQUAL => a <= b,
            gl::GREATER => a > b,
            gl::GEQUAL => a >= b,
            gl::EQUAL => a == b,
            gl::NOTEQUAL => a != b,
            _ => true,
        };
        let op = match (pass, depth) {
            (false, _) => f[3],
            (true, Some(false)) => f[4],
            (true, Some(true)) => f[5],
            (true, None) => return (true, None),
        };
        let new = match op {
            gl::ZERO => 0,
            gl::REPLACE => r,
            gl::INCR => (cur + 1).min(255),
            gl::DECR => cur.saturating_sub(1),
            gl::INVERT => !cur & 255,
            gl::INCR_WRAP => (cur + 1) & 255,
            gl::DECR_WRAP => cur.wrapping_sub(1) & 255,
            _ => cur,
        };
        (pass, Some(((cur & !writemask) | (new & writemask)) as u8))
    }
    pub fn enable_cull_face(&mut self, on: bool) {
        self.cull = on;
    }
    pub fn cull_face(&mut self, mode: u32) -> Result<()> {
        self.alive()?;
        if !matches!(mode, gl::FRONT | gl::BACK | gl::FRONT_AND_BACK) {
            return Err(Error::InvalidEnum);
        }
        self.cull_mode = mode;
        Ok(())
    }
    pub fn enable_polygon_offset(&mut self, on: bool) {
        self.polygon_offset = on;
    }
    pub fn polygon_offset_values(&mut self, factor: f32, units: f32) {
        self.polygon_offset_values = (factor, units);
    }
    pub fn depth_range(&mut self, near: f32, far: f32) -> Result<()> {
        self.alive()?;
        if near > far && self.max_glsl_version < 300 {
            return Err(Error::InvalidOperation);
        }
        self.depth_range = (near.clamp(0.0, 1.0), far.clamp(0.0, 1.0));
        Ok(())
    }
    pub fn enable_depth_test(&mut self, on: bool) {
        self.depth_test = on;
    }
    pub fn depth_func(&mut self, func: u32) -> Result<()> {
        self.alive()?;
        if !(gl::NEVER..=gl::ALWAYS).contains(&func) {
            return Err(Error::InvalidEnum);
        }
        self.depth_func = func;
        Ok(())
    }
    pub fn front_face(&mut self, winding: u32) -> Result<()> {
        self.alive()?;
        if !matches!(winding, gl::CW | gl::CCW) { return Err(Error::InvalidEnum); }
        self.front_face = winding;
        Ok(())
    }
    pub fn clear(&mut self, mask: u32) -> Result<()> {
        self.alive()?;
        if mask & !(gl::COLOR_BUFFER_BIT | gl::DEPTH_BUFFER_BIT | gl::STENCIL_BUFFER_BIT) != 0 {
            return Err(Error::InvalidValue);
        }
        // WebGL 2 §5.13: clear() cannot fill integer color buffers (use clearBuffer[u]iv).
        if mask & gl::COLOR_BUFFER_BIT != 0
            && self.draw_buffer_kinds().iter().any(|k| matches!(k, Some(framebuffer::BufferKind::Int | framebuffer::BufferKind::Uint)))
        {
            return Err(Error::InvalidOperation);
        }
        self.deferrable(defer::Call::Clear(mask), |ctx| {
            ctx.with_draw_framebuffer(|ctx| {
                if ctx.stop_to_defer() {
                    return Ok(());
                }
                ctx.before_default_write();
                ctx.clear_current(mask)
            })
        })
    }
    /// clearBuffer{fv,iv,uiv}(COLOR, i): fills draw buffer `i` with values of `kind`
    /// (0 float, 1 int, 2 uint), honouring the scissor and color mask.
    fn clear_color_buffer(&mut self, index: usize, values: [f64; 4], kind: u8) -> Result<()> {
        let r = self.clip_rect(false);
        let mask = self.color_mask;
        if self.remote {
            if r[0] >= r[2] || r[1] >= r[3] {
                return Ok(());
            }
            return self.device_call(|d, cx| d.clear_color(cx, index, values, kind));
        }
        if let Some(img) = self.wide_colors.get_mut(index).and_then(|w| w.as_mut()) {
            let fmt = img.fmt;
            let mut texel = if kind == 0 {
                framebuffer::color_texel(values.map(|v| v as f32), &fmt)
            } else {
                values.map(|v| v as i64 as u32)
            };
            if kind != 0 {
                format::mask_layout(&mut texel, fmt.layout, 0, 1);
            }
            let w = self.width as i64;
            for y in r[1]..r[3] {
                for x in r[0]..r[2] {
                    let at = (y * w + x) as usize;
                    for c in 0..4 {
                        if mask[c] {
                            img.texels[at][c] = texel[c];
                        }
                    }
                }
            }
            return Ok(());
        }
        let mut col = values.map(|v| byte(v as f32));
        if index == 0 && !self.alpha_channel {
            col[3] = 255;
        }
        for y in r[1]..r[3] {
            for x in r[0]..r[2] {
                let i = self.pixel_index(x, y);
                let image = if index == 0 { Some(&mut self.rgba) } else { self.extra_colors.get_mut(index - 1).and_then(|e| e.as_mut()) };
                let Some(image) = image else { return Ok(()) };
                for c in 0..4 {
                    if mask[c] {
                        image[i * 4 + c] = col[c];
                    }
                }
            }
        }
        Ok(())
    }
    fn clear_current(&mut self, mask: u32) -> Result<()> {
        if self.remote {
            let r = self.clip_rect(false);
            if mask == 0 || r[0] >= r[2] || r[1] >= r[3] {
                return Ok(());
            }
            return self.device_call(|d, cx| d.clear(cx, mask));
        }
        let mut col = self.clear_color.map(byte);
        let depth = self.stored_depth(self.clear_depth);
        if !self.alpha_channel {
            col[3] = 255;
        }
        let r = self.clip_rect(false);
        let has_wide = self.wide_colors.iter().any(|w| w.is_some());
        for y in r[1]..r[3] {
            for x in r[0]..r[2] {
                let i = self.pixel_index(x, y);
                if mask & gl::COLOR_BUFFER_BIT != 0 {
                    for (k, &v) in col.iter().enumerate() {
                        if self.color_mask[k] {
                            self.rgba[i * 4 + k] = v;
                            for img in self.extra_colors.iter_mut().flatten() {
                                img[i * 4 + k] = v;
                            }
                        }
                    }
                    if has_wide {
                        for img in self.wide_colors.iter_mut().flatten() {
                            let texel = framebuffer::color_texel(self.clear_color, &img.fmt);
                            for k in 0..4 {
                                if self.color_mask[k] {
                                    img.texels[i][k] = texel[k];
                                }
                            }
                        }
                    }
                }
                if mask & gl::DEPTH_BUFFER_BIT != 0 && self.depth_mask {
                    self.depth[i] = depth;
                }
                if mask & gl::STENCIL_BUFFER_BIT != 0 && i < self.stencil.len() {
                    let w = self.stencil_ops[0][6] & 255;
                    let v = (self.clear_stencil as u32) & 255;
                    self.stencil[i] = ((self.stencil[i] as u32 & !w) | (v & w)) as u8;
                }
            }
        }
        Ok(())
    }
    /// Kind of the read buffer: 0 normalized, 1 float, 2 int, 3 uint.
    pub fn read_buffer_kind_code(&self) -> u32 {
        match self.read_buffer_kind() {
            framebuffer::BufferKind::Normalized => 0,
            framebuffer::BufferKind::Float => 1,
            framebuffer::BufferKind::Int => 2,
            framebuffer::BufferKind::Uint => 3,
        }
    }
    /// readPixels of an integer or float read buffer: four 32-bit components per pixel
    /// (f32, i32 or u32 bits, little endian), rows bottom-up; outside pixels are zero.
    pub fn read_pixels_wide(&self, x: i32, y: i32, w: u32, h: u32) -> Result<Vec<u8>> {
        if self.framebuffer_status(self.read_framebuffer) != gl::FRAMEBUFFER_COMPLETE {
            return Err(Error::InvalidFramebufferOperation);
        }
        let n = dimensions(w, h)?;
        if self.remote {
            self.read_wide_info().ok_or(Error::InvalidOperation)?;
            let rect = [x, y, w as i32, h as i32];
            return self.device_bytes(n * 16, |d, cx| d.read(cx, rect, true));
        }
        let (width, height, _, texels) = self.read_wide_image().ok_or(Error::InvalidOperation)?;
        let mut out = filled(n * 16, 0)?;
        for j in 0..h as i64 {
            for i in 0..w as i64 {
                let (px, py) = (x as i64 + i, y as i64 + j);
                if px >= 0 && py >= 0 && px < width as i64 && py < height as i64 {
                    let t = texels[(py * width as i64 + px) as usize];
                    let dst = (j * w as i64 + i) as usize * 16;
                    for c in 0..4 {
                        out[dst + c * 4..dst + c * 4 + 4].copy_from_slice(&t[c].to_le_bytes());
                    }
                }
            }
        }
        Ok(out)
    }
    pub fn read_pixels(&self, x: i32, y: i32, w: u32, h: u32) -> Result<Vec<u8>> {
        let n = dimensions(w, h)?;
        if self.remote {
            self.read_source_size()?;
            // An integer buffer has no RGBA8 form (GL refuses the read).
            if matches!(self.read_buffer_kind(), framebuffer::BufferKind::Int | framebuffer::BufferKind::Uint) {
                self.alive()?;
                return filled(n * 4, 0);
            }
            let rect = [x, y, w as i32, h as i32];
            return self.device_bytes(n * 4, |d, cx| d.read(cx, rect, false));
        }
        let (width, height, pixels, bottom_up) = self.read_buffer()?;
        let mut out = filled(n * 4, 0)?;
        for j in 0..h as i64 {
            for i in 0..w as i64 {
                let (px, py) = (x as i64 + i, y as i64 + j);
                if px >= 0 && py >= 0 && px < width as i64 && py < height as i64 {
                    let row = if bottom_up {
                        py
                    } else {
                        height as i64 - 1 - py
                    };
                    let src = (row * width as i64 + px) as usize * 4;
                    let dst = (j * w as i64 + i) as usize * 4;
                    out[dst..dst + 4].copy_from_slice(&pixels[src..src + 4]);
                }
            }
        }
        Ok(out)
    }
    fn clip_rect(&self, viewport: bool) -> [i64; 4] {
        // (A remote context keeps its own size while drawing to a framebuffer.)
        let (w, h) = if self.remote { self.draw_size() } else { (self.width, self.height) };
        let mut r = [0, 0, w as i64, h as i64];
        if viewport {
            let v = self.viewport;
            r = [
                r[0].max(v[0]),
                r[1].max(v[1]),
                r[2].min(v[0] + v[2]),
                r[3].min(v[1] + v[3]),
            ];
        }
        if self.scissor_enabled {
            let s = self.scissor;
            r = [
                r[0].max(s[0]),
                r[1].max(s[1]),
                r[2].min(s[0] + s[2]),
                r[3].min(s[1] + s[3]),
            ];
        }
        if r[2] < r[0] {
            r[2] = r[0];
        }
        if r[3] < r[1] {
            r[3] = r[1];
        }
        r
    }
    fn id(&mut self) -> u32 {
        if self.next_id == 0 {
            return 0;
        }
        let i = self.next_id;
        self.next_id = i.checked_add(1).unwrap_or(0);
        i
    }
    pub fn create_shader(&mut self, kind: u32) -> Result<u32> {
        self.alive()?;
        if !matches!(kind, gl::VERTEX_SHADER | gl::FRAGMENT_SHADER) {
            return Err(Error::InvalidEnum);
        }
        if self.shaders.len() >= 1024 {
            return Err(Error::OutOfMemory);
        }
        let id = self.id();
        if id == 0 {
            return Err(Error::OutOfMemory);
        }
        self.shaders.insert(
            id,
            ShaderObject {
                kind,
                source: Arc::from(""),
                compiled: None,
                log: String::new(),
                deleted: false,
            },
        );
        Ok(id)
    }
    pub fn shader_source(&mut self, id: u32, source: &str) -> Result<()> {
        self.alive()?;
        // Real engines (three.js physical materials) send fragment shaders
        // well above 64 KiB, mostly in disabled `#ifdef` branches.
        if source.len() > MAX_SHADER_SOURCE {
            return Err(Error::OutOfMemory);
        }
        let s = self.shaders.get_mut(&id).ok_or(Error::InvalidValue)?;
        if s.source.as_ref() == source {
            return Ok(());
        }
        let other = self.shader_bytes - s.storage_bytes();
        // A new source does not replace the last successful compilation.
        let kept = s.compiled.as_ref().map_or(0, ShaderBuild::storage_bytes);
        s.source = match &s.compiled {
            Some(b) if b.source.as_ref() == source => b.source.clone(),
            _ if other + kept + source.len() > MAX_SHADER_BYTES => return Err(Error::OutOfMemory),
            _ => Arc::from(source),
        };
        self.shader_bytes = other + s.storage_bytes();
        Ok(())
    }
    pub fn compile_shader(&mut self, id: u32) -> Result<()> {
        self.alive()?;
        let webgl2 = self.max_glsl_version >= 300;
        let extensions = [
            ("OES_standard_derivatives", "GL_OES_standard_derivatives"),
            ("EXT_shader_texture_lod", "GL_EXT_shader_texture_lod"),
            ("EXT_frag_depth", "GL_EXT_frag_depth"),
            ("WEBGL_draw_buffers", "GL_EXT_draw_buffers"),
        ];
        let limits = glsl::Limits {
            max_identifier: if webgl2 { 1024 } else { 256 },
            for_translation: self.translate_shaders,
            draw_buffers: if webgl2 || self.has_ext("WEBGL_draw_buffers") { framebuffer::MAX_COLOR_ATTACHMENTS as u32 } else { 1 },
            varying_vectors: if webgl2 { 15 } else { 8 },
            extensions: extensions.iter().filter(|(e, _)| self.has_ext(e)).map(|(_, g)| g.to_string()).collect(),
            ..glsl::Limits::default()
        };
        let s = self.shaders.get_mut(&id).ok_or(Error::InvalidValue)?;
        // Release the previous compilation even when the new one fails.
        self.shader_bytes -= s.storage_bytes() - s.source.len();
        s.compiled = None;
        match glsl::compile(&s.source, s.kind == gl::VERTEX_SHADER, self.max_glsl_version, &limits) {
            Ok(c) => {
                let bytes = c.storage_bytes();
                if bytes > MAX_SHADER_BYTES - self.shader_bytes {
                    s.log = "shader storage limit exceeded".into();
                    return Ok(());
                }
                let cached = (!s.deleted).then_some(c);
                s.compiled = Some(ShaderBuild { source: s.source.clone(), limits, bytes, cached });
                self.shader_bytes += s.storage_bytes() - s.source.len();
                s.log = String::new();
            }
            Err(e) => s.log = e,
        }
        Ok(())
    }
    pub fn shader_compile_status(&self, id: u32) -> Result<bool> {
        Ok(self
            .shaders
            .get(&id)
            .ok_or(Error::InvalidValue)?
            .compiled
            .is_some())
    }
    pub fn shader_info_log(&self, id: u32) -> Result<&str> {
        Ok(&self.shaders.get(&id).ok_or(Error::InvalidValue)?.log)
    }
    pub fn shader_source_text(&self, id: u32) -> Result<&str> {
        Ok(&self.shaders.get(&id).ok_or(Error::InvalidValue)?.source)
    }
    pub fn delete_shader(&mut self, id: u32) -> Result<()> {
        self.alive()?;
        if id == 0 {
            return Ok(());
        }
        let s = self.shaders.get_mut(&id).ok_or(Error::InvalidValue)?;
        s.deleted = true;
        if let Some(b) = &mut s.compiled {
            if b.cached.take().is_some() {
                self.shader_bytes -= b.bytes;
            }
        }
        self.collect_shaders();
        Ok(())
    }
    fn collect_shaders(&mut self) {
        self.shaders.retain(|id, s| {
            let keep = !s.deleted || self.programs.values().any(|p| p.attached.contains(id));
            if !keep {
                self.shader_bytes -= s.storage_bytes();
            }
            keep
        });
    }
    pub fn create_program(&mut self) -> u32 {
        if self.programs.len() >= 1024 {
            return 0;
        }
        let id = self.id();
        if id != 0 {
            self.programs.insert(id, Program::default());
        }
        id
    }
    pub fn attach_shader(&mut self, program: u32, shader: u32) -> Result<()> {
        self.alive()?;
        if !self.shaders.contains_key(&shader) {
            return Err(Error::InvalidValue);
        }
        let kind = self.shaders[&shader].kind;
        let p = self.programs.get(&program).ok_or(Error::InvalidValue)?;
        // At most one shader of each type, and each shader once (ES 2.0 §2.10).
        if p.attached.contains(&shader) || p.attached.iter().any(|s| self.shaders.get(s).is_some_and(|o| o.kind == kind)) {
            return Err(Error::InvalidOperation);
        }
        self.programs.get_mut(&program).unwrap().attached.push(shader);
        Ok(())
    }
    pub fn detach_shader(&mut self, program: u32, shader: u32) -> Result<()> {
        self.alive()?;
        if !self.shaders.contains_key(&shader) {
            return Err(Error::InvalidValue);
        }
        let p = self.programs.get_mut(&program).ok_or(Error::InvalidValue)?;
        let Some(at) = p.attached.iter().position(|s| *s == shader) else {
            return Err(Error::InvalidOperation);
        };
        p.attached.remove(at);
        self.collect_shaders();
        Ok(())
    }
    pub fn bind_attrib_location(&mut self, program: u32, index: u32, name: &str) -> Result<()> {
        self.alive()?;
        if index >= MAX_VERTEX_ATTRIBS {
            return Err(Error::InvalidValue);
        }
        if name.starts_with("gl_") || name.starts_with("webgl_") || name.starts_with("_webgl_") {
            return Err(Error::InvalidOperation);
        }
        self.programs
            .get_mut(&program)
            .ok_or(Error::InvalidValue)?
            .bindings
            .insert(name.into(), index);
        Ok(())
    }
    /// Relinking also removes the old executable on failure.
    fn release_executable(&mut self, id: u32) -> Result<()> {
        let p = self.programs.get(&id).ok_or(Error::InvalidValue)?;
        let Some(e) = &p.executable else { return Ok(()) };
        self.release(device::Resource::Program(id))?;
        self.shader_bytes -= p.executable_bytes + p.memory.bytes();
        if let Some(text) = &e.emitted {
            self.emitted_bytes -= text.vertex.len() + text.fragment.len();
        }
        let p = self.programs.get_mut(&id).unwrap();
        p.executable = None;
        p.executable_bytes = 0;
        p.memory = Arc::default();
        Ok(())
    }
    pub fn link_program(&mut self, id: u32) -> Result<()> {
        self.alive()?;
        self.release_executable(id)?;
        let result = self.link(id);
        let p = self.programs.get_mut(&id).unwrap();
        match result {
            Ok((e, bytes)) => {
                if let Some(text) = &e.emitted {
                    self.emitted_bytes += text.vertex.len() + text.fragment.len();
                }
                p.memory = Arc::new(Memory::new(&e));
                self.shader_bytes += bytes + p.memory.bytes();
                p.executable_bytes = bytes;
                p.executable = Some(Arc::new(e));
                p.log = String::new();
            }
            Err(e) => p.log = e,
        }
        Ok(())
    }
    fn link(&mut self, id: u32) -> std::result::Result<(Executable, usize), String> {
        let p = &self.programs[&id];
        // Rebuilds need headroom for both trees until translation is done.
        let mut available = MAX_SHADER_BYTES - self.shader_bytes;
        for id in &p.attached {
            let b = self.shaders.get(id).and_then(|s| s.compiled.as_ref()).ok_or("attached shader did not compile")?;
            if b.cached.is_none() {
                available = available.checked_sub(b.bytes).ok_or("shader storage limit exceeded")?;
            }
        }
        let mut vertex = None;
        let mut fragment = None;
        for id in &p.attached {
            let s = self.shaders.get_mut(id).ok_or("attached shader no longer exists")?;
            let b = s.compiled.as_mut().ok_or("attached shader did not compile")?;
            let is_vertex = s.kind == gl::VERTEX_SHADER;
            let c = match b.cached.take() {
                Some(c) => {
                    self.shader_bytes -= b.bytes;
                    c
                }
                None => glsl::compile(&b.source, is_vertex, self.max_glsl_version, &b.limits)?,
            };
            if is_vertex {
                if vertex.replace(c).is_some() {
                    return Err("one vertex shader is required".into());
                }
            } else if fragment.replace(c).is_some() {
                return Err("one fragment shader is required".into());
            }
        }
        let vertex = vertex.ok_or("missing vertex shader")?;
        let fragment = fragment.ok_or("missing fragment shader")?;
        let max_varyings = if self.max_glsl_version >= 300 { 15 } else { 8 };
        let mut e = program::link(vertex, fragment, &p.bindings, &mut self.next_location, max_varyings)?;
        e.feedback = program::feedback_layout(&e, &p.feedback.0)?;
        e.feedback_mode = p.feedback.1;
        e.independent_vertices = e.computes_independent_vertices();
        if e.feedback_mode == 0x8C8D && e.feedback.len() > 4 {
            return Err("too many separate transform feedback varyings".into());
        }
        let mut text_bytes = 0;
        if self.translate_shaders {
            // A translation limit is a link error, before any driver work.
            // Reserve the same space on both ends, even when only a drawing
            // device needs the generated text afterwards.
            let emitted = glsl::emit::program(&e)?;
            text_bytes = emitted.storage_bytes();
            if self.remote && self.wants_data() {
                e.emitted = Some(Arc::new(emitted));
            }
            e.vertex.tree = None;
            e.fragment.tree = None;
        }
        let bytes = e.storage_bytes().saturating_add(text_bytes);
        let memory = (e.vertex.program.init.len() + e.fragment.program.init.len()) * 4;
        if bytes.saturating_add(memory) > MAX_SHADER_BYTES - self.shader_bytes {
            return Err("linked program storage limit exceeded".into());
        }
        Ok((e, bytes))
    }
    pub fn program_link_status(&self, id: u32) -> Result<bool> {
        Ok(self
            .programs
            .get(&id)
            .ok_or(Error::InvalidValue)?
            .executable
            .is_some())
    }
    pub fn program_info_log(&self, id: u32) -> Result<&str> {
        Ok(&self.programs.get(&id).ok_or(Error::InvalidValue)?.log)
    }
    /// Validate the currently linked executable without binding it. With this
    /// compiler's single supported sampler target there can be no cross-target
    /// unit alias, but the active sampler count and unit range are real checks.
    /// Framebuffer completeness/feedback and texture completeness are draw-time
    /// checks, not reasons to report every linked program as invalid here.
    pub fn validate_program(&mut self, id: u32) -> Result<()> {
        self.alive()?;
        let p = self.programs.get_mut(&id).ok_or(Error::InvalidValue)?;
        let problem = match p.executable.as_ref() {
            None => Some("program has no successfully linked executable"),
            Some(executable) => {
                let samplers = executable.samplers(&p.memory);
                let invalid_unit = samplers.iter().any(|(u, _)| *u >= MAX_TEXTURE_UNITS);
                let mut conflict = false;
                for (i, (u, t)) in samplers.iter().enumerate() {
                    conflict |= samplers[..i].iter().any(|(v, s)| v == u && program::gl_kind(s) != program::gl_kind(t));
                }
                if samplers.len() > MAX_TEXTURE_UNITS as usize { Some("active sampler count exceeds the supported texture unit limit") }
                else if invalid_unit { Some("sampler refers to an unsupported texture unit") }
                else if conflict { Some("samplers of different types use the same texture unit") }
                else { None }
            }
        };
        p.validated = problem.is_none();
        p.log = problem.unwrap_or("").into();
        Ok(())
    }
    /// Initially false; only an explicit validation attempt changes this
    /// historical result. Linking does not perform validation implicitly.
    pub fn program_validation_status(&self, id: u32) -> Result<bool> {
        Ok(self.programs.get(&id).ok_or(Error::InvalidValue)?.validated)
    }
    pub fn use_program(&mut self, id: u32) -> Result<()> {
        self.alive()?;
        if id != 0
            && self
                .programs
                .get(&id)
                .and_then(|p| p.executable.as_ref())
                .is_none()
        {
            return Err(Error::InvalidOperation);
        }
        let old = self.current_program;
        self.current_program = id;
        if old != id && self.programs.get(&old).is_some_and(|p| p.deleted) {
            self.release_executable(old)?;
            self.programs.remove(&old);
            self.collect_shaders();
        }
        Ok(())
    }
    pub fn delete_program(&mut self, id: u32) -> Result<()> {
        self.alive()?;
        if id == 0 {
            return Ok(());
        }
        let p = self.programs.get_mut(&id).ok_or(Error::InvalidValue)?;
        if self.current_program == id {
            p.deleted = true;
        } else {
            self.release_executable(id)?;
            self.programs.remove(&id);
            self.collect_shaders();
        }
        Ok(())
    }
    fn executable(&self, id: u32) -> Result<&Executable> {
        self.programs.get(&id).and_then(|p| p.executable.as_deref()).ok_or(Error::InvalidOperation)
    }
    pub fn get_attrib_location(&self, id: u32, name: &str) -> Result<i32> {
        Ok(self.executable(id)?.attribute_location(name))
    }
    pub fn get_uniform_location(&self, id: u32, name: &str) -> Result<Option<i32>> {
        Ok(self.executable(id)?.uniform_location(name))
    }
    pub fn active_attributes(&self, id: u32) -> Result<Vec<ActiveInfo>> {
        Ok(self.executable(id)?.active_attributes())
    }
    pub fn active_uniforms(&self, id: u32) -> Result<Vec<ActiveInfo>> {
        let e = self.executable(id)?;
        let mut list = e.active_uniforms();
        list.extend(e.blocks.iter().flat_map(|b| b.members.iter().map(|m| ActiveInfo { name: m.name.clone(), size: m.size as i32, kind: program::gl_kind(&m.ty) })));
        Ok(list)
    }
    /// Uniform value as numbers: floats, ints, uints and bools (0/1) by kind.
    pub fn get_uniform(&self, id: u32, location: i32) -> Result<Vec<f32>> {
        Ok(self.get_uniform_numbers(id, location)?.into_iter().map(|v| v as f32).collect())
    }
    pub fn get_uniform_numbers(&self, id: u32, location: i32) -> Result<Vec<f64>> {
        let (cells, ty) = self.executable(id)?.read_uniform(&self.programs[&id].memory, location).ok_or(Error::InvalidOperation)?;
        let k = ty.scalar_kind().unwrap_or(Scalar::Int);
        Ok(cells
            .iter()
            .map(|c| match k {
                Scalar::Float => f32::from_bits(*c) as f64,
                Scalar::Int => *c as i32 as f64,
                Scalar::Uint => *c as f64,
                Scalar::Bool => (*c != 0) as u32 as f64,
            })
            .collect())
    }
    pub fn get_uniform_kind(&self, id: u32, location: i32) -> Result<u32> {
        let (s, _) = self.executable(id)?.slot(location).ok_or(Error::InvalidOperation)?;
        Ok(program::gl_kind(&s.ty))
    }
    /// glUniform{1234}{f,i,ui}v: `kind` is FLOAT, INT or UNSIGNED_INT; `values`
    /// holds the numbers as given (count × components).
    pub fn uniform_values(&mut self, location: i32, components: u32, kind: u32, values: &[f64]) -> Result<()> {
        self.alive()?;
        if location < 0 {
            return Ok(());
        }
        if !(1..=4).contains(&components) {
            return Err(Error::InvalidValue);
        }
        let current = self.current_program;
        let p = self.programs.get_mut(&current).ok_or(Error::InvalidOperation)?;
        let e = p.executable.as_ref().ok_or(Error::InvalidOperation)?;
        let (slot, elem) = e.slot(location).ok_or(Error::InvalidOperation)?;
        let ty = slot.ty.clone();
        let array = slot.size > 1;
        if ty.is_matrix() || ty.components() as u32 != components && !ty.is_sampler() || (ty.is_sampler() && components != 1) {
            return Err(Error::InvalidOperation);
        }
        if values.is_empty() || values.len() % components as usize != 0 {
            return Err(Error::InvalidValue);
        }
        if !array && values.len() != components as usize {
            return Err(Error::InvalidOperation);
        }
        let _ = elem;
        let k = if ty.is_sampler() { Scalar::Int } else { ty.scalar_kind().unwrap_or(Scalar::Float) };
        let ok = match (k, kind) {
            (Scalar::Float, gl::FLOAT) => true,
            (Scalar::Int, gl::INT) => true,
            (Scalar::Uint, gl::UNSIGNED_INT) => true,
            (Scalar::Bool, _) => true,
            _ => false,
        };
        if !ok {
            return Err(Error::InvalidOperation);
        }
        if ty.is_sampler() && values.iter().any(|v| *v < 0.0 || *v >= MAX_TEXTURE_UNITS as f64) {
            return Err(Error::InvalidValue);
        }
        let cells: Vec<u32> = values
            .iter()
            .map(|v| match k {
                Scalar::Float => (*v as f32).to_bits(),
                Scalar::Int => *v as i32 as u32,
                Scalar::Uint => *v as u32,
                Scalar::Bool => (*v != 0.0) as u32,
            })
            .collect();
        e.write_uniform(Arc::make_mut(&mut p.memory), location, &cells);
        Ok(())
    }
    pub fn uniform_f32_components(&mut self, location: i32, components: u32, values: &[f32]) -> Result<()> {
        self.alive()?;
        let v: Vec<f64> = values.iter().map(|x| *x as f64).collect();
        self.uniform_values(location, components, gl::FLOAT, &v)
    }
    pub fn uniform_f32(&mut self, location: i32, values: &[f32]) -> Result<()> {
        self.alive()?;
        if values.is_empty() && location >= 0 {
            return Err(Error::InvalidOperation);
        }
        let n = values.len().clamp(1, 4) as u32;
        self.uniform_f32_components(location, n, values)
    }
    pub fn uniform_matrix2fv(&mut self, location: i32, transpose: bool, values: &[f32]) -> Result<()> {
        self.alive()?;
        self.uniform_matrix(location, 2, 2, transpose, values)
    }
    pub fn uniform_matrix3fv(&mut self, location: i32, transpose: bool, values: &[f32]) -> Result<()> {
        self.alive()?;
        self.uniform_matrix(location, 3, 3, transpose, values)
    }
    pub fn uniform_matrix4fv(&mut self, location: i32, transpose: bool, values: &[f32]) -> Result<()> {
        self.alive()?;
        self.uniform_matrix(location, 4, 4, transpose, values)
    }
    /// glUniformMatrix{C}x{R}fv.
    pub fn uniform_matrix(&mut self, location: i32, cols: u8, rows: u8, transpose: bool, values: &[f32]) -> Result<()> {
        self.alive()?;
        if location < 0 {
            return Ok(());
        }
        let n = cols as usize * rows as usize;
        if transpose && self.max_glsl_version < 300 {
            return Err(Error::InvalidValue);
        }
        // (No columns or rows only comes from another process.)
        if n == 0 || values.is_empty() || values.len() % n != 0 {
            return Err(Error::InvalidValue);
        }
        let current = self.current_program;
        let p = self.programs.get_mut(&current).ok_or(Error::InvalidOperation)?;
        let e = p.executable.as_ref().ok_or(Error::InvalidOperation)?;
        let (slot, _) = e.slot(location).ok_or(Error::InvalidOperation)?;
        if slot.ty != Type::matrix(cols, rows) || (slot.size == 1 && values.len() != n) {
            return Err(Error::InvalidOperation);
        }
        let mut cells = Vec::with_capacity(values.len());
        for m in values.chunks(n) {
            for c in 0..cols as usize {
                for r in 0..rows as usize {
                    let v = if transpose { m[r * cols as usize + c] } else { m[c * rows as usize + r] };
                    cells.push(v.to_bits());
                }
            }
        }
        e.write_uniform(Arc::make_mut(&mut p.memory), location, &cells);
        Ok(())
    }
    pub fn create_buffer(&mut self) -> u32 {
        if self.buffers.len() >= 4096 {
            return 0;
        }
        let id = self.id();
        if id != 0 {
            self.buffers.insert(id, Arc::default());
        }
        id
    }
    fn generic_target(&self, target: u32) -> bool {
        self.max_glsl_version >= 300 && matches!(target, 0x8F36 | 0x8F37 | 0x8A11 | 0x8C8E | 0x88EB | 0x88EC)
    }
    pub fn bind_buffer(&mut self, target: u32, id: u32) -> Result<()> {
        self.alive()?;
        if !matches!(target, gl::ARRAY_BUFFER | gl::ELEMENT_ARRAY_BUFFER) && !self.generic_target(target) {
            return Err(Error::InvalidEnum);
        }
        if id != 0 {
            let b = self.buffers.get_mut(&id).ok_or(Error::InvalidOperation)?;
            if b.deleted {
                return Err(Error::InvalidOperation);
            }
            // Element array buffers and other buffers cannot be interchanged;
            // copy targets accept either (WebGL 2 §5.1).
            let copy = matches!(target, 0x8F36 | 0x8F37);
            let element = target == gl::ELEMENT_ARRAY_BUFFER;
            match b.target {
                Some(t) if !copy && (t == gl::ELEMENT_ARRAY_BUFFER) != element => return Err(Error::InvalidOperation),
                None if !copy => Arc::make_mut(b).target = Some(if element { gl::ELEMENT_ARRAY_BUFFER } else { gl::ARRAY_BUFFER }),
                _ => {}
            }
        }
        match target {
            gl::ARRAY_BUFFER => self.array_buffer = id,
            gl::ELEMENT_ARRAY_BUFFER => self.element_buffer = id,
            _ => {
                self.other_buffers.insert(target, id);
            }
        }
        self.collect_deleted_buffers()
    }
    fn bound_buffer(&self, target: u32) -> Result<u32> {
        let id = match target {
            gl::ARRAY_BUFFER => self.array_buffer,
            gl::ELEMENT_ARRAY_BUFFER => self.element_buffer,
            _ if self.generic_target(target) => self.other_buffers.get(&target).copied().unwrap_or(0),
            _ => return Err(Error::InvalidEnum),
        };
        if id == 0 {
            return Err(Error::InvalidOperation);
        }
        Ok(id)
    }
    /// bindBufferBase / bindBufferRange (WebGL 2); `size` 0 binds the whole buffer.
    pub fn bind_buffer_range(&mut self, target: u32, index: u32, id: u32, offset: i64, size: i64) -> Result<()> {
        self.alive()?;
        if self.max_glsl_version < 300 || !matches!(target, 0x8A11 | 0x8C8E) {
            return Err(Error::InvalidEnum);
        }
        let max = if target == 0x8A11 { MAX_UNIFORM_BUFFER_BINDINGS } else { 4 };
        if index >= max || offset < 0 || size < 0 {
            return Err(Error::InvalidValue);
        }
        if target == 0x8A11 && offset % 256 != 0 {
            return Err(Error::InvalidValue);
        }
        if id != 0 && self.buffers.get(&id).is_none_or(|b| b.deleted) {
            return Err(Error::InvalidOperation);
        }
        self.bind_buffer(target, id)?;
        if target == 0x8A11 {
            self.uniform_bindings[index as usize] = (id, offset as usize, size as usize);
        } else {
            if offset % 4 != 0 || size % 4 != 0 {
                return Err(Error::InvalidValue);
            }
            let f = self.feedbacks.get_mut(&self.current_feedback).unwrap();
            if f.active {
                return Err(Error::InvalidOperation);
            }
            f.buffers[index as usize] = (id, offset as usize, size as usize);
        }
        Ok(())
    }
    pub fn transform_feedback_varyings(&mut self, program: u32, names: Vec<String>, mode: u32) -> Result<()> {
        self.alive()?;
        if !matches!(mode, 0x8C8C | 0x8C8D) {
            return Err(Error::InvalidEnum);
        }
        if mode == 0x8C8D && names.len() > 4 {
            return Err(Error::InvalidValue);
        }
        self.programs.get_mut(&program).ok_or(Error::InvalidOperation)?.feedback = (names, mode);
        Ok(())
    }
    pub fn transform_feedback_varying(&self, program: u32, index: u32) -> Result<ActiveInfo> {
        let e = self.executable(program)?;
        let v = e.feedback.get(index as usize).ok_or(Error::InvalidValue)?;
        Ok(ActiveInfo { name: v.name.clone(), size: v.ty.array.unwrap_or(1) as i32, kind: program::gl_kind(&v.ty.element()) })
    }
    pub fn transform_feedback_varying_count(&self, program: u32) -> Result<(u32, u32)> {
        let e = self.executable(program)?;
        Ok((e.feedback.len() as u32, e.feedback_mode))
    }
    pub fn create_transform_feedback(&mut self) -> u32 {
        let id = self.id();
        if id != 0 {
            self.feedbacks.insert(id, Feedback::default());
        }
        id
    }
    pub fn delete_transform_feedback(&mut self, id: u32) -> Result<()> {
        self.alive()?;
        // The default object stays: draws look it up while nothing else is bound.
        if id == 0 {
            return Ok(());
        }
        if self.feedbacks.get(&id).is_some_and(|f| f.active) {
            return Err(Error::InvalidOperation);
        }
        self.feedbacks.remove(&id);
        if self.current_feedback == id {
            self.current_feedback = 0;
        }
        Ok(())
    }
    pub fn is_transform_feedback(&self, id: u32) -> bool {
        id != 0 && self.feedbacks.contains_key(&id)
    }
    pub fn bind_transform_feedback(&mut self, id: u32) -> Result<()> {
        self.alive()?;
        let cur = &self.feedbacks[&self.current_feedback];
        if cur.active && !cur.paused {
            return Err(Error::InvalidOperation);
        }
        if !self.feedbacks.contains_key(&id) {
            return Err(Error::InvalidOperation);
        }
        self.current_feedback = id;
        Ok(())
    }
    pub fn begin_transform_feedback(&mut self, mode: u32) -> Result<()> {
        self.alive()?;
        if !matches!(mode, gl::POINTS | gl::LINES | gl::TRIANGLES) {
            return Err(Error::InvalidEnum);
        }
        let program = self.current_program;
        let e = self.programs.get(&program).and_then(|p| p.executable.as_ref()).ok_or(Error::InvalidOperation)?;
        let needed = if e.feedback_mode == 0x8C8D { e.feedback.len() } else { 1 };
        let empty = e.feedback.is_empty();
        let f = self.feedbacks.get_mut(&self.current_feedback).unwrap();
        if f.active || empty || (0..needed).any(|i| f.buffers[i].0 == 0) {
            return Err(Error::InvalidOperation);
        }
        f.active = true;
        f.paused = false;
        f.mode = mode;
        f.written = [0; 4];
        f.primitives = 0;
        f.program = program;
        Ok(())
    }
    pub fn end_transform_feedback(&mut self) -> Result<()> {
        self.alive()?;
        let f = self.feedbacks.get_mut(&self.current_feedback).unwrap();
        if !f.active {
            return Err(Error::InvalidOperation);
        }
        f.active = false;
        f.paused = false;
        Ok(())
    }
    pub fn pause_transform_feedback(&mut self, pause: bool) -> Result<()> {
        self.alive()?;
        let f = self.feedbacks.get_mut(&self.current_feedback).unwrap();
        if !f.active || f.paused == pause {
            return Err(Error::InvalidOperation);
        }
        f.paused = pause;
        Ok(())
    }
    pub fn feedback_primitives(&self) -> u64 {
        self.feedbacks[&self.current_feedback].primitives
    }
    pub fn enable_rasterizer_discard(&mut self, on: bool) {
        self.rasterizer_discard = on;
    }
    /// getIndexedParameter for UNIFORM_BUFFER_BINDING/START/SIZE.
    pub fn indexed_parameter(&self, pname: u32, index: u32) -> Result<f64> {
        let b = self.uniform_bindings.get(index as usize).ok_or(Error::InvalidValue)?;
        if matches!(pname, 0x8C8F | 0x8C84 | 0x8C85) {
            let f = &self.feedbacks[&self.current_feedback];
            let b = f.buffers.get(index as usize).ok_or(Error::InvalidValue)?;
            return Ok(match pname { 0x8C8F => b.0 as f64, 0x8C84 => b.1 as f64, _ => b.2 as f64 });
        }
        Ok(match pname {
            0x8A28 => b.0 as f64,
            0x8A29 => b.1 as f64,
            0x8A2A => b.2 as f64,
            _ => return Err(Error::InvalidEnum),
        })
    }
    /// Bytes visible through uniform buffer binding `index`.
    pub(crate) fn uniform_range(&self, index: u32) -> Option<Vec<u8>> {
        self.uniform_slice(index).map(<[u8]>::to_vec)
    }
    fn uniform_slice(&self, index: u32) -> Option<&[u8]> {
        let &(id, offset, size) = self.uniform_bindings.get(index as usize)?;
        let bytes = &self.buffers.get(&id)?.bytes;
        let end = if size == 0 { bytes.len() } else { (offset + size).min(bytes.len()) };
        bytes.get(offset..end)
    }
    pub fn uniform_block_index(&self, program: u32, name: &str) -> Result<u32> {
        Ok(self.executable(program)?.blocks.iter().position(|b| b.name == name).map_or(u32::MAX, |i| i as u32))
    }
    pub fn active_uniform_block_name(&self, program: u32, index: u32) -> Result<String> {
        Ok(self.executable(program)?.blocks.get(index as usize).ok_or(Error::InvalidValue)?.name.clone())
    }
    pub fn active_uniform_block_count(&self, program: u32) -> Result<u32> {
        Ok(self.executable(program)?.blocks.len() as u32)
    }
    pub fn active_uniform_block_parameter(&self, program: u32, index: u32, pname: u32) -> Result<Vec<f64>> {
        let e = self.executable(program)?;
        let b = e.blocks.get(index as usize).ok_or(Error::InvalidValue)?;
        let first = e.uniforms.len() as u32 + e.blocks[..index as usize].iter().map(|b| b.members.len() as u32).sum::<u32>();
        Ok(match pname {
            0x8A3F => vec![b.binding as f64],
            0x8A40 => vec![b.data_size as f64],
            0x8A42 => vec![b.members.len() as f64],
            0x8A43 => (0..b.members.len() as u32).map(|i| (first + i) as f64).collect(),
            0x8A44 => vec![b.vs.is_some() as u32 as f64],
            0x8A46 => vec![b.fs.is_some() as u32 as f64],
            _ => return Err(Error::InvalidEnum),
        })
    }
    pub fn uniform_block_binding(&mut self, program: u32, index: u32, binding: u32) -> Result<()> {
        self.alive()?;
        if binding >= MAX_UNIFORM_BUFFER_BINDINGS {
            return Err(Error::InvalidValue);
        }
        let e = self.programs.get_mut(&program).and_then(|p| p.executable.as_mut()).ok_or(Error::InvalidOperation)?;
        let block = e.blocks.get(index as usize).ok_or(Error::InvalidValue)?;
        if block.instances > MAX_UNIFORM_BUFFER_BINDINGS - binding {
            return Err(Error::InvalidValue);
        }
        if block.binding != binding {
            Arc::make_mut(e).blocks[index as usize].binding = binding;
        }
        Ok(())
    }
    /// getActiveUniforms for a list of indices (block members follow plain uniforms).
    pub fn active_uniforms_parameter(&self, program: u32, indices: &[u32], pname: u32) -> Result<Vec<f64>> {
        let e = self.executable(program)?;
        let plain = e.uniforms.len();
        let members: Vec<(usize, &program::BlockMember)> = e.blocks.iter().enumerate().flat_map(|(i, b)| b.members.iter().map(move |m| (i, m))).collect();
        let mut out = Vec::new();
        for &i in indices {
            let i = i as usize;
            if i >= plain + members.len() {
                return Err(Error::InvalidValue);
            }
            let v = if i < plain {
                let u = &e.uniforms[i];
                match pname {
                    0x8A37 => program::gl_kind(&u.ty) as f64,
                    0x8A38 => u.size as f64,
                    0x8A3A => -1.0,
                    0x8A3B | 0x8A3C | 0x8A3D => -1.0,
                    0x8A3E => 0.0,
                    _ => return Err(Error::InvalidEnum),
                }
            } else {
                let (b, m) = members[i - plain];
                match pname {
                    0x8A37 => program::gl_kind(&m.ty) as f64,
                    0x8A38 => m.size as f64,
                    0x8A3A => b as f64,
                    0x8A3B => m.offset as f64,
                    0x8A3C => m.array_stride as f64,
                    0x8A3D => m.matrix_stride as f64,
                    0x8A3E => m.row_major as u32 as f64,
                    _ => return Err(Error::InvalidEnum),
                }
            };
            out.push(v);
        }
        Ok(out)
    }
    pub fn uniform_indices(&self, program: u32, names: &[String]) -> Result<Vec<u32>> {
        let e = self.executable(program)?;
        let all: Vec<String> = e.uniforms.iter().map(|u| u.name.clone()).chain(e.blocks.iter().flat_map(|b| b.members.iter().map(|m| m.name.clone()))).collect();
        Ok(names
            .iter()
            .map(|n| all.iter().position(|a| a == n || a.strip_suffix("[0]") == Some(n.as_str())).map_or(u32::MAX, |i| i as u32))
            .collect())
    }
    /// copyBufferSubData (WebGL 2).
    pub fn copy_buffer_sub_data(&mut self, read: u32, write: u32, from: i64, to: i64, size: i64) -> Result<()> {
        self.alive()?;
        let (r, w) = (self.bound_buffer(read)?, self.bound_buffer(write)?);
        if from < 0 || to < 0 || size < 0 {
            return Err(Error::InvalidValue);
        }
        let (from, to, size) = (from as usize, to as usize, size as usize);
        let src_len = self.buffers[&r].bytes.len();
        let dst_len = self.buffers[&w].bytes.len();
        if from + size > src_len || to + size > dst_len {
            return Err(Error::InvalidValue);
        }
        if r == w && from < to + size && to < from + size {
            return Err(Error::InvalidValue);
        }
        let chunk = self.buffer_bytes_of(r, from..from + size)?.into_owned();
        Arc::make_mut(self.buffers.get_mut(&w).unwrap()).bytes[to..to + size].copy_from_slice(&chunk);
        self.buffer_changed(w);
        if self.remote && size > 0 {
            self.device_call(|d, cx| d.buffer(cx, w, to..to + size, false))?;
        }
        Ok(())
    }
    /// getBufferSubData (WebGL 2).
    pub fn get_buffer_sub_data(&self, target: u32, offset: i64, len: usize) -> Result<Vec<u8>> {
        let id = self.bound_buffer(target)?;
        if offset < 0 {
            return Err(Error::InvalidValue);
        }
        let off = offset as usize;
        let end = off.checked_add(len).filter(|end| *end <= self.buffers[&id].bytes.len()).ok_or(Error::InvalidValue)?;
        Ok(self.buffer_bytes_of(id, off..end)?.into_owned())
    }
    /// getFragDataLocation (WebGL 2).
    pub fn frag_data_location(&self, id: u32, name: &str) -> Result<i32> {
        let e = self.programs.get(&id).and_then(|p| p.executable.as_ref()).ok_or(Error::InvalidOperation)?;
        if e.fragment.version < 300 {
            return Ok(-1);
        }
        Ok(e.fragment.interface.iter().find(|i| i.name == name && i.storage == glsl::ast::Storage::FragOut).map_or(-1, |i| i.location.unwrap_or(0) as i32))
    }
    /// clearBuffer{fv,iv,uiv,fi} for draw buffer 0 and the depth buffer.
    /// clearBuffer{fv,iv,uiv,fi}; `kind` is the value type: 0 float, 1 int, 2 uint.
    pub fn clear_buffer(&mut self, buffer: u32, drawbuffer: i32, values: &[f64], depth: f32, kind: u8) -> Result<()> {
        self.alive()?;
        let v = [values[0], values[1], values[2], values[3]];
        match buffer {
            gl::COLOR => {
                if drawbuffer < 0 || drawbuffer as usize >= framebuffer::MAX_COLOR_ATTACHMENTS {
                    return Err(Error::InvalidValue);
                }
                let Some(target) = self.draw_buffer_kinds()[drawbuffer as usize] else { return Ok(()) };
                use framebuffer::BufferKind::*;
                if !matches!((target, kind), (Normalized | Float, 0) | (Int, 1) | (Uint, 2)) {
                    return Err(Error::InvalidOperation);
                }
                self.with_draw_framebuffer(|ctx| {
                    ctx.before_default_write();
                    ctx.clear_color_buffer(drawbuffer as usize, v, kind)
                })
            }
            gl::DEPTH | gl::STENCIL | gl::DEPTH_STENCIL => {
                if drawbuffer != 0 {
                    return Err(Error::InvalidValue);
                }
                let saved = (self.clear_depth, self.clear_stencil);
                let mut mask = 0;
                if buffer != gl::STENCIL {
                    self.clear_depth = depth;
                    mask |= gl::DEPTH_BUFFER_BIT;
                }
                if buffer != gl::DEPTH {
                    self.clear_stencil = v[0] as i32;
                    mask |= gl::STENCIL_BUFFER_BIT;
                }
                let r = self.with_draw_framebuffer(|ctx| {
                    ctx.before_default_write();
                    ctx.clear_current(mask)
                });
                (self.clear_depth, self.clear_stencil) = saved;
                r
            }
            _ => Err(Error::InvalidEnum),
        }
    }
    pub fn buffer_data(&mut self, target: u32, bytes: &[u8]) -> Result<()> {
        self.alive()?;
        self.set_buffer_data(target, bytes.len(), Some(bytes))
    }
    pub fn buffer_data_size(&mut self, target: u32, len: usize) -> Result<()> {
        self.alive()?;
        self.set_buffer_data(target, len, None)
    }
    fn set_buffer_data(&mut self, target: u32, len: usize, bytes: Option<&[u8]>) -> Result<()> {
        let id = self.bound_buffer(target)?;
        let old = self.buffers[&id].bytes.len();
        if len > MAX_BUFFER_BYTES || self.buffer_bytes - old > MAX_TOTAL_BUFFER_BYTES - len {
            return Err(Error::OutOfMemory);
        }
        let mut data = filled(len, 0)?;
        if let Some(bytes) = bytes {
            data.copy_from_slice(bytes);
        }
        let b = self.buffers.get_mut(&id).unwrap();
        match Arc::get_mut(b) {
            Some(b) => b.bytes = data,
            // A recorded draw keeps the old bytes; they need no copy.
            None => *b = Arc::new(Buffer { target: b.target, deleted: b.deleted, bytes: data, version: b.version }),
        }
        self.buffer_bytes = self.buffer_bytes - old + len;
        self.gpu_written.remove(&id);
        self.buffer_changed(id);
        if self.remote {
            self.device_call(|d, cx| d.buffer(cx, id, 0..len, true))?;
        }
        Ok(())
    }
    pub fn buffer_sub_data(&mut self, target: u32, offset: usize, bytes: &[u8]) -> Result<()> {
        self.alive()?;
        let id = self.bound_buffer(target)?;
        let b = self.buffers.get_mut(&id).unwrap();
        let end = offset.checked_add(bytes.len()).ok_or(Error::InvalidValue)?;
        if b.bytes.get(offset..end).is_none() {
            return Err(Error::InvalidValue);
        }
        Arc::make_mut(b).bytes[offset..end].copy_from_slice(bytes);
        self.buffer_changed(id);
        if self.remote && offset < end {
            self.device_call(|d, cx| d.buffer(cx, id, offset..end, false))?;
        }
        Ok(())
    }
    pub fn delete_buffer(&mut self, id: u32) -> Result<()> {
        self.alive()?;
        if id == 0 {
            return Ok(());
        }
        let b = self.buffers.get_mut(&id).ok_or(Error::InvalidValue)?;
        if !b.deleted {
            Arc::make_mut(b).deleted = true;
        }
        if self.array_buffer == id {
            self.array_buffer = 0;
        }
        if self.element_buffer == id {
            self.element_buffer = 0;
        }
        self.other_buffers.retain(|_, b| *b != id);
        for a in &mut self.attributes {
            if a.buffer == id {
                a.buffer = 0;
            }
        }
        self.collect_deleted_buffers()
    }
    pub fn vertex_attrib_pointer(
        &mut self,
        index: u32,
        size: u32,
        kind: u32,
        normalized: bool,
        stride: u32,
        offset: usize,
    ) -> Result<()> {
        self.alive()?;
        let bytes = scalar_size(kind)?;
        if self.max_glsl_version < 300 && (matches!(kind, gl::INT | gl::UNSIGNED_INT | gl::HALF_FLOAT) || packed_kind(kind)) {
            return Err(Error::InvalidEnum);
        }
        if packed_kind(kind) && size != 4 {
            return Err(Error::InvalidOperation);
        }
        if index >= MAX_VERTEX_ATTRIBS || !(1..=4).contains(&size) || stride > 255 {
            return Err(Error::InvalidValue);
        }
        // WebGL 1.0 §6.6: without a bound ARRAY_BUFFER only a zero offset is accepted.
        if stride as usize % bytes != 0 || offset % bytes != 0 || (self.array_buffer == 0 && offset != 0) {
            return Err(Error::InvalidOperation);
        }
        let a = &mut self.attributes[index as usize];
        a.buffer = self.array_buffer;
        a.size = size;
        a.kind = kind;
        a.normalized = normalized;
        a.stride = stride;
        a.offset = offset;
        a.integer = false;
        self.collect_deleted_buffers()
    }
    /// vertexAttribIPointer (WebGL 2).
    pub fn vertex_attrib_i_pointer(&mut self, index: u32, size: u32, kind: u32, stride: u32, offset: usize) -> Result<()> {
        self.alive()?;
        if self.max_glsl_version < 300 {
            return Err(Error::InvalidOperation);
        }
        if !matches!(kind, gl::BYTE | gl::UNSIGNED_BYTE | gl::SHORT | gl::UNSIGNED_SHORT | gl::INT | gl::UNSIGNED_INT) {
            return Err(Error::InvalidEnum);
        }
        self.vertex_attrib_pointer(index, size, kind, false, stride, offset)?;
        self.attributes[index as usize].integer = true;
        Ok(())
    }
    /// vertexAttribI4i / vertexAttribI4ui (WebGL 2): integer current values.
    pub fn vertex_attrib_int(&mut self, index: u32, value: [u32; 4], signed: bool) -> Result<()> {
        if index >= MAX_VERTEX_ATTRIBS {
            return Err(Error::InvalidValue);
        }
        self.attribute_int_constants[index as usize] = Some((value, signed));
        Ok(())
    }
    pub fn enable_vertex_attrib_array(&mut self, index: u32, enabled: bool) -> Result<()> {
        self.alive()?;
        self.attributes
            .get_mut(index as usize)
            .ok_or(Error::InvalidValue)?
            .enabled = enabled;
        Ok(())
    }
    pub fn vertex_attrib(&mut self, index: u32, value: [f32; 4]) -> Result<()> {
        *self
            .attribute_constants
            .get_mut(index as usize)
            .ok_or(Error::InvalidValue)? = value;
        self.attribute_int_constants[index as usize] = None;
        Ok(())
    }
    pub fn vertex_attrib_divisor(&mut self, index: u32, divisor: u32) -> Result<()> {
        self.alive()?;
        if self.context_version != 2 && !self.has_ext("ANGLE_instanced_arrays") {
            return Err(Error::InvalidOperation);
        }
        self.attributes
            .get_mut(index as usize)
            .ok_or(Error::InvalidValue)?
            .divisor = divisor;
        Ok(())
    }
    pub fn vertex_attrib_divisor_value(&self, index: u32) -> Result<u32> {
        if self.context_version != 2 && !self.has_ext("ANGLE_instanced_arrays") {
            return Err(Error::InvalidOperation);
        }
        Ok(self
            .attributes
            .get(index as usize)
            .ok_or(Error::InvalidValue)?
            .divisor)
    }
    pub fn draw_arrays_instanced(
        &mut self,
        mode: u32,
        first: u32,
        count: u32,
        instances: u32,
    ) -> Result<()> {
        self.alive()?;
        if self.context_version != 2 && !self.has_ext("ANGLE_instanced_arrays") {
            return Err(Error::InvalidOperation);
        }
        validate_mode(mode)?;
        if count > MAX_DRAW_VERTICES {
            return Err(Error::OutOfMemory);
        }
        let end = first.checked_add(count).ok_or(Error::InvalidValue)?;
        if self.remote {
            return self.draw_remote_arrays(mode, first, end, instances);
        }
        let indices: Vec<u32> = (first..end).collect();
        let call = defer::Call::ArraysInstanced { mode, first, count, instances };
        self.deferrable(call, |ctx| ctx.draw_instances(mode, &indices, instances))
    }
    pub fn draw_elements_instanced(
        &mut self,
        mode: u32,
        count: u32,
        kind: u32,
        offset: usize,
        instances: u32,
    ) -> Result<()> {
        self.alive()?;
        if self.context_version != 2 && !self.has_ext("ANGLE_instanced_arrays") {
            return Err(Error::InvalidOperation);
        }
        let call = defer::Call::ElementsInstanced { mode, count, kind, offset, instances };
        self.deferrable(call, |ctx| ctx.draw_elements_instances(mode, count, kind, offset, instances))
    }
    pub fn draw_arrays(&mut self, mode: u32, first: u32, count: u32) -> Result<()> {
        self.alive()?;
        validate_mode(mode)?;
        if count > MAX_DRAW_VERTICES {
            return Err(Error::OutOfMemory);
        }
        let end = first.checked_add(count).ok_or(Error::InvalidValue)?;
        if self.remote {
            return self.draw_remote_arrays(mode, first, end, 1);
        }
        let indices: Vec<u32> = (first..end).collect();
        let call = defer::Call::Arrays { mode, first, count };
        self.deferrable(call, |ctx| ctx.draw(mode, &indices))
    }
    pub fn draw_elements(&mut self, mode: u32, count: u32, kind: u32, offset: usize) -> Result<()> {
        self.alive()?;
        let call = defer::Call::Elements { mode, count, kind, offset };
        self.deferrable(call, |ctx| ctx.draw_elements_instances(mode, count, kind, offset, 1))
    }
    /// A draw of a remote context: `max` is the highest vertex it reads and
    /// `len` the vertices the software path would be handed.
    fn draw_remote(&mut self, mode: u32, max: Option<u32>, len: usize, call: device::DrawCall) -> Result<()> {
        self.with_draw_framebuffer(|ctx| {
            ctx.validate_stencil_faces()?;
            ctx.validate_output_types()?;
            ctx.draw_remote_current(mode, max, len, call)
        })
    }
    fn draw_remote_arrays(&mut self, mode: u32, first: u32, end: u32, instances: u32) -> Result<()> {
        let count = end - first;
        let call = device::DrawCall { mode, first, count, index: None, instances };
        self.draw_remote(mode, (count > 0).then(|| end - 1), count as usize, call)
    }
    fn draw_elements_instances(
        &mut self,
        mode: u32,
        count: u32,
        kind: u32,
        offset: usize,
        instances: u32,
    ) -> Result<()> {
        validate_mode(mode)?;
        if count > MAX_DRAW_VERTICES {
            return Err(Error::OutOfMemory);
        }
        let size = match kind {
            gl::UNSIGNED_BYTE => 1,
            gl::UNSIGNED_SHORT => 2,
            gl::UNSIGNED_INT if self.context_version == 2 || self.has_ext("OES_element_index_uint") => 4,
            _ => return Err(Error::InvalidEnum),
        };
        if offset % size != 0 {
            return Err(Error::InvalidOperation);
        }
        let id = self.bound_buffer(gl::ELEMENT_ARRAY_BUFFER)?;
        let b = &self.buffers[&id].bytes;
        let end = offset
            .checked_add(count as usize * size)
            .ok_or(Error::InvalidOperation)?;
        let src = b.get(offset..end).ok_or(Error::InvalidOperation)?;
        if self.remote {
            let found = self.index_range(mode, count, kind, offset)?;
            let call = device::DrawCall { mode, first: 0, count, index: Some((kind, offset)), instances };
            let mut base = mode;
            if self.context_version == 2 {
                self.validate_arrays_for_instances(found.max, instances)?;
                base = independent_mode(mode);
            }
            return self.draw_remote(base, found.max, found.vertices, call);
        }
        let indices: Vec<u32> = if size == 1 {
            src.iter().map(|v| *v as u32).collect()
        } else if size == 2 {
            src.chunks_exact(2)
                .map(|v| u16::from_le_bytes([v[0], v[1]]) as u32)
                .collect()
        } else {
            src.chunks_exact(4)
                .map(|v| u32::from_le_bytes(v.try_into().unwrap()))
                .collect()
        };
        if self.context_version == 2 {
            let restart = match size {
                1 => u8::MAX as u32,
                2 => u16::MAX as u32,
                _ => u32::MAX,
            };
            // Primitive restart (always on in WebGL 2, ES 3.0 §2.8.1): each
            // segment becomes independent primitives of the base mode.
            let base = independent_mode(mode);
            let mut triangles = Vec::new();
            for segment in indices.split(|index| *index == restart) {
                match mode {
                    gl::POINTS => triangles.extend_from_slice(segment),
                    gl::LINES => triangles.extend(segment.chunks_exact(2).flatten().copied()),
                    gl::LINE_STRIP | gl::LINE_LOOP => {
                        for pair in segment.windows(2) {
                            triangles.extend_from_slice(pair);
                        }
                        if mode == gl::LINE_LOOP && segment.len() > 2 {
                            triangles.extend([segment[segment.len() - 1], segment[0]]);
                        }
                    }
                    gl::TRIANGLES => triangles.extend(segment.chunks_exact(3).flatten().copied()),
                    gl::TRIANGLE_FAN => {
                        for i in 2..segment.len() {
                            triangles.extend([segment[0], segment[i - 1], segment[i]]);
                        }
                    }
                    gl::TRIANGLE_STRIP => {
                        for i in 2..segment.len() {
                            triangles.extend(if i % 2 == 0 {
                                [segment[i - 2], segment[i - 1], segment[i]]
                            } else {
                                [segment[i - 1], segment[i - 2], segment[i]]
                            });
                        }
                    }
                    _ => unreachable!(),
                }
            }
            // Check incomplete primitive references too, before any fragment writes.
            self.validate_arrays_for_instances(
                indices
                    .iter()
                    .copied()
                    .filter(|index| *index != restart)
                    .max(),
                instances,
            )?;
            self.draw_instances(base, &triangles, instances)
        } else {
            self.draw_instances(mode, &indices, instances)
        }
    }
    fn validate_arrays_for_instances(&self, max_vertex: Option<u32>, instances: u32) -> Result<()> {
        // WebGL 1.0 §6.6: only arrays the current program consumes are range checked.
        let mut consumed = [false; MAX_VERTEX_ATTRIBS as usize];
        if let Some(e) = self.programs.get(&self.current_program).and_then(|p| p.executable.as_ref()) {
            for a in &e.attributes {
                for slot in a.location..(a.location + program::attribute_slots(&a.ty)).min(MAX_VERTEX_ATTRIBS) {
                    consumed[slot as usize] = true;
                }
            }
        }
        // WebGL 2 §5.22: each active input's base type must match its array or current value.
        if self.max_glsl_version >= 300 {
            if let Some(e) = self.programs.get(&self.current_program).and_then(|p| p.executable.as_ref()) {
                for input in &e.attributes {
                    let Some(kind) = input.ty.element().scalar_kind() else { continue };
                    let want = match kind {
                        glsl::types::Scalar::Int => 1,
                        glsl::types::Scalar::Uint => 2,
                        _ => 0,
                    };
                    for slot in input.location..(input.location + program::attribute_slots(&input.ty)).min(MAX_VERTEX_ATTRIBS) {
                        let a = &self.attributes[slot as usize];
                        let have = if a.enabled {
                            if !a.integer { 0 } else if matches!(a.kind, gl::BYTE | gl::SHORT | gl::INT) { 1 } else { 2 }
                        } else {
                            match self.attribute_int_constants[slot as usize] {
                                None => 0,
                                Some((_, true)) => 1,
                                Some((_, false)) => 2,
                            }
                        };
                        if have != want {
                            return Err(Error::InvalidOperation);
                        }
                    }
                }
            }
        }
        for (index, a) in self.attributes.iter().enumerate() {
            if a.enabled {
                let b = self.buffers.get(&a.buffer).ok_or(Error::InvalidOperation)?;
                if let Some(max_vertex) = max_vertex.filter(|_| instances != 0 && consumed[index]) {
                    let max = if a.divisor == 0 {
                        max_vertex
                    } else {
                        (instances - 1) / a.divisor
                    };
                    let bytes = attribute_bytes(a.kind, a.size)?;
                    let stride = if a.stride == 0 { bytes } else { a.stride as usize };
                    let end = (max as usize)
                        .checked_mul(stride)
                        .and_then(|v| v.checked_add(a.offset))
                        .and_then(|v| v.checked_add(bytes))
                        .ok_or(Error::InvalidOperation)?;
                    if end > b.bytes.len() {
                        return Err(Error::InvalidOperation);
                    }
                }
            }
        }
        Ok(())
    }
    /// Writes a vertex input's cells (matrices read one location per column).
    fn write_attribute(&self, a: &program::Attribute, vertex: u32, instance: u32, mem: &mut [u32]) {
        let k = a.ty.scalar_kind().unwrap_or(Scalar::Float);
        let (cols, rows) = match a.ty.base {
            glsl::types::Base::Matrix(c, r) => (c as u32, r as usize),
            _ => (1, a.ty.components()),
        };
        if matches!(k, Scalar::Int | Scalar::Uint) {
            let raw = self.attribute_ints(a.location, vertex, instance);
            for r in 0..rows {
                mem[a.addr as usize + r] = raw[r];
            }
            return;
        }
        for c in 0..cols {
            let v = self.attribute_floats(a.location + c, vertex, instance);
            for r in 0..rows {
                mem[(a.addr + c * rows as u32) as usize + r] = match k {
                    Scalar::Float => v[r].to_bits(),
                    Scalar::Int => v[r] as i32 as u32,
                    Scalar::Uint => v[r] as u32,
                    Scalar::Bool => (v[r] != 0.0) as u32,
                };
            }
        }
    }
    /// Integer vertex input: raw values from an integer pointer, the integer
    /// current value, or float data converted.
    fn attribute_ints(&self, index: u32, vertex: u32, instance: u32) -> [u32; 4] {
        let a = self.attributes[index as usize];
        if a.enabled && a.integer {
            let unit = scalar_size(a.kind).unwrap();
            let stride = if a.stride == 0 { a.size as usize * unit } else { a.stride as usize };
            let element = if a.divisor == 0 { vertex } else { instance / a.divisor };
            let offset = a.offset + element as usize * stride;
            let b = &self.buffers[&a.buffer].bytes;
            let mut v = [0, 0, 0, 1];
            for (i, slot) in v.iter_mut().enumerate().take(a.size as usize) {
                let p = offset + i * unit;
                *slot = match a.kind {
                    gl::BYTE => b[p] as i8 as i32 as u32,
                    gl::UNSIGNED_BYTE => b[p] as u32,
                    gl::SHORT => i16::from_le_bytes([b[p], b[p + 1]]) as i32 as u32,
                    gl::UNSIGNED_SHORT => u16::from_le_bytes([b[p], b[p + 1]]) as u32,
                    _ => u32::from_le_bytes(b[p..p + 4].try_into().unwrap()),
                };
            }
            return v;
        }
        if !a.enabled {
            if let Some((v, _)) = self.attribute_int_constants[index as usize] {
                return v;
            }
        }
        self.attribute_floats(index, vertex, instance).map(|f| f as i32 as u32)
    }
    fn attribute_floats(&self, index: u32, vertex: u32, instance: u32) -> [f32; 4] {
        let a = self.attributes[index as usize];
        let mut v = self.attribute_constants[index as usize];
        if a.enabled {
            v = [0., 0., 0., 1.];
            let unit = scalar_size(a.kind).unwrap();
            let stride = if a.stride == 0 {
                attribute_bytes(a.kind, a.size).unwrap()
            } else {
                a.stride as usize
            };
            let element = if a.divisor == 0 {
                vertex
            } else {
                instance / a.divisor
            };
            let offset = a.offset + element as usize * stride;
            let b = &self.buffers[&a.buffer].bytes;
            if packed_kind(a.kind) {
                let word = u32::from_le_bytes(b[offset..offset + 4].try_into().unwrap());
                return unpack_2_10_10_10(word, a.kind == PACKED_INT, a.normalized);
            }
            for i in 0..a.size as usize {
                let p = offset + i * unit;
                v[i] = match a.kind {
                    gl::FLOAT => f32::from_le_bytes(b[p..p + 4].try_into().unwrap()),
                    gl::UNSIGNED_BYTE => {
                        if a.normalized {
                            b[p] as f32 / 255.
                        } else {
                            b[p] as f32
                        }
                    }
                    gl::BYTE => {
                        let n = b[p] as i8;
                        if a.normalized {
                            (n as f32 / 127.).max(-1.)
                        } else {
                            n as f32
                        }
                    }
                    gl::UNSIGNED_SHORT => {
                        let n = u16::from_le_bytes([b[p], b[p + 1]]);
                        if a.normalized {
                            n as f32 / 65535.
                        } else {
                            n as f32
                        }
                    }
                    gl::SHORT => {
                        let n = i16::from_le_bytes([b[p], b[p + 1]]);
                        if a.normalized {
                            (n as f32 / 32767.).max(-1.)
                        } else {
                            n as f32
                        }
                    }
                    gl::HALF_FLOAT => glsl::builtins::half_to_f32(u16::from_le_bytes([b[p], b[p + 1]])),
                    gl::INT => {
                        let n = i32::from_le_bytes(b[p..p + 4].try_into().unwrap());
                        if a.normalized { (n as f64 / i32::MAX as f64).max(-1.) as f32 } else { n as f32 }
                    }
                    gl::UNSIGNED_INT => {
                        let n = u32::from_le_bytes(b[p..p + 4].try_into().unwrap());
                        if a.normalized { (n as f64 / u32::MAX as f64) as f32 } else { n as f32 }
                    }
                    _ => 0.,
                };
            }
        }
        v
    }
}
/// INT_2_10_10_10_REV and UNSIGNED_INT_2_10_10_10_REV (WebGL 2): four components in one 32-bit word.
const PACKED_INT: u32 = 0x8D9F;
fn packed_kind(kind: u32) -> bool {
    matches!(kind, PACKED_INT | gl::UNSIGNED_INT_2_10_10_10_REV)
}
/// Bytes of one vertex's value of an attribute.
fn attribute_bytes(kind: u32, size: u32) -> Result<usize> {
    Ok(if packed_kind(kind) { 4 } else { size as usize * scalar_size(kind)? })
}
/// Decodes a 2_10_10_10 word into x, y, z, w (ES 3.0 §2.9 and §2.1.6).
fn unpack_2_10_10_10(word: u32, signed: bool, normalized: bool) -> [f32; 4] {
    std::array::from_fn(|i| {
        let bits = if i == 3 { 2 } else { 10 };
        let raw = (word >> (10 * i)) & ((1 << bits) - 1);
        if signed {
            let v = ((raw << (32 - bits)) as i32) >> (32 - bits);
            if normalized { (v as f32 / ((1 << (bits - 1)) - 1) as f32).max(-1.) } else { v as f32 }
        } else if normalized {
            raw as f32 / ((1 << bits) - 1) as f32
        } else {
            raw as f32
        }
    })
}
fn scalar_size(kind: u32) -> Result<usize> {
    match kind {
        gl::FLOAT => Ok(4),
        PACKED_INT | gl::UNSIGNED_INT_2_10_10_10_REV => Ok(4),
        gl::BYTE | gl::UNSIGNED_BYTE => Ok(1),
        gl::SHORT | gl::UNSIGNED_SHORT | gl::HALF_FLOAT => Ok(2),
        gl::INT | gl::UNSIGNED_INT => Ok(4),
        _ => Err(Error::InvalidEnum),
    }
}
/// The mode of the independent primitives primitive restart cuts `mode` into.
fn independent_mode(mode: u32) -> u32 {
    match mode {
        gl::TRIANGLES | gl::TRIANGLE_FAN | gl::TRIANGLE_STRIP => gl::TRIANGLES,
        gl::LINES | gl::LINE_STRIP | gl::LINE_LOOP => gl::LINES,
        _ => gl::POINTS,
    }
}
fn validate_mode(mode: u32) -> Result<()> {
    if matches!(mode, gl::POINTS | gl::LINES | gl::LINE_LOOP | gl::LINE_STRIP | gl::TRIANGLES | gl::TRIANGLE_STRIP | gl::TRIANGLE_FAN) {
        Ok(())
    } else {
        Err(Error::InvalidEnum)
    }
}

#[cfg(test)]
mod packed_attribute_tests {
    use super::unpack_2_10_10_10;
    #[test]
    fn packed_words_decode_signed_unsigned_and_normalized() {
        let word = 1023 | (512 << 10) | (1 << 20) | (3 << 30);
        assert_eq!(unpack_2_10_10_10(word, false, false), [1023., 512., 1., 3.]);
        assert_eq!(unpack_2_10_10_10(word, true, false), [-1., -512., 1., -1.]);
        assert_eq!(unpack_2_10_10_10(word, true, true), [-1. / 511., -1., 1. / 511., -1.]);
        assert_eq!(unpack_2_10_10_10(1023, false, true)[0], 1.);
    }
}
#[cfg(test)]
mod link_tests;
