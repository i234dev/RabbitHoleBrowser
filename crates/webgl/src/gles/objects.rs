//! The GL objects standing for a context's objects, found by the context's ids
//! (which are never reused), and the pure parts of making and using them.
use std::collections::{hash_map::Entry, HashMap};

use glow::HasContext;

use crate::device::{DeviceResult, Lost, Resource};
use crate::format::{self, Format, Kind};
use crate::framebuffer::Attach;
use crate::glsl::emit::sampler_state;
use crate::glsl::types::{Base, SamplerDim, Scalar};
use crate::program::{Executable, Memory, UniformSlot};
use crate::texture::Params;
use crate::{gl, Context};

const TEXTURE_MAX_ANISOTROPY: u32 = 0x84FE;
const DEPTH_STENCIL_RENDERBUFFER: u32 = gl::DEPTH24_STENCIL8;
const COLOR: u32 = 0x1800;
/// Cached framebuffer objects; the oldest goes first.
const MAX_FRAMEBUFFERS: usize = 32;
/// No single level is larger: the context's texture budget at 16 bytes a texel.
const MAX_LEVEL_BYTES: usize = 256 * 1024 * 1024;

pub(crate) fn zeros(len: usize) -> DeviceResult<Vec<u8>> {
    if len > MAX_LEVEL_BYTES {
        return Err(Lost::Memory);
    }
    let mut out = Vec::new();
    out.try_reserve_exact(len).map_err(|_| Lost::Memory)?;
    out.resize(len, 0);
    Ok(out)
}

/// Bytes of a tightly packed client image (alignment 1).
pub(crate) fn image_bytes(size: [u32; 3], format: u32, ty: u32) -> Option<usize> {
    size.iter().try_fold(format::pixel_bytes(format, ty), |n, &s| n.checked_mul(s as usize))
}

/// What a sampler reads, as far as GL's type rules go.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Class {
    Float,
    Int,
    Uint,
    Shadow,
}

/// (binding slot as the context numbers them, class) of a sampler type.
pub(crate) fn sampler_kind(base: &Base) -> Option<(usize, Class)> {
    let Base::Sampler { dim, shadow, result } = base else { return None };
    let slot = match dim {
        SamplerDim::D2 => 0,
        SamplerDim::Cube => 1,
        SamplerDim::D3 => 2,
        SamplerDim::D2Array => 3,
    };
    let class = match (shadow, result) {
        (true, _) => Class::Shadow,
        (false, Scalar::Int) => Class::Int,
        (false, Scalar::Uint) => Class::Uint,
        _ => Class::Float,
    };
    Some((slot, class))
}

/// Whether sampling a texture of `kind` with a sampler of `class` is defined.
pub(crate) fn class_matches(class: Class, kind: Kind, compare: bool) -> bool {
    match class {
        Class::Float => kind == Kind::Float || (kind == Kind::Depth && !compare),
        Class::Int => kind == Kind::Int,
        Class::Uint => kind == Kind::Uint,
        Class::Shadow => kind == Kind::Depth && compare,
    }
}

/// Device units for the samplers of a draw: each pair of (page's unit, kind)
/// gets one of its own, since the page may read textures of several kinds
/// through one unit and GL allows a unit only one sampler type. Returns the
/// device unit of every use and the pair behind every device unit.
pub(crate) fn assign_units<K: PartialEq + Copy>(uses: &[(u32, K)]) -> (Vec<i32>, Vec<(u32, K)>) {
    let mut units: Vec<(u32, K)> = Vec::new();
    let of = uses
        .iter()
        .map(|u| {
            units.iter().position(|x| x == u).unwrap_or_else(|| {
                units.push(*u);
                units.len() - 1
            }) as i32
        })
        .collect();
    (of, units)
}

/// The cells holding a uniform's current value (both stages hold the same).
pub(crate) fn uniform_cells<'a>(slot: &UniformSlot, memory: &'a Memory) -> Option<&'a [u32]> {
    let len = (slot.size as usize).checked_mul(slot.ty.cells())?;
    let (cells, at) = match (slot.vs, slot.fs) {
        (Some(a), _) => (&memory.vs, a as usize),
        (None, Some(a)) => (&memory.fs, a as usize),
        _ => return None,
    };
    cells.get(at..at.checked_add(len)?)
}

/// Sampling parameters as words, to tell whether a sampler object needs setting.
pub(crate) fn params_key(p: &Params) -> [u32; 10] {
    [p.min, p.mag, p.wrap_s, p.wrap_t, p.wrap_r, p.min_lod.to_bits(), p.max_lod.to_bits(), p.compare_mode, p.compare_func, p.anisotropy.to_bits()]
}

/// WebGL 1 allows LINEAR on a depth texture, where GLES 3.0 calls the texture
/// incomplete; it then reads the nearest texel.
fn device_params(p: &Params, kind: Kind) -> Params {
    if kind == Kind::Depth && p.compare_mode != gl::COMPARE_REF_TO_TEXTURE {
        // (Such a texture has no mipmaps to choose from.)
        return Params { min: if matches!(p.min, gl::NEAREST | gl::LINEAR) { gl::NEAREST } else { p.min }, mag: gl::NEAREST, ..*p };
    }
    *p
}

const IDENTITY: [u32; 4] = [gl::RED, glow::GREEN, glow::BLUE, gl::ALPHA];

/// WebGL 1 legacy float images use R or RG storage. Byte images have
/// native luminance and alpha formats, with the default channel mapping.
fn swizzle(fmt: &Format) -> [u32; 4] {
    use format::Layout;
    match (fmt.float, fmt.layout) {
        (true, Layout::Luminance) => [gl::RED, gl::RED, gl::RED, gl::ONE],
        (true, Layout::Alpha) => [gl::ZERO, gl::ZERO, gl::ZERO, gl::RED],
        (true, Layout::LuminanceAlpha) => [gl::RED, gl::RED, gl::RED, glow::GREEN],
        _ => IDENTITY,
    }
}

pub(crate) struct Tex {
    pub tex: glow::Texture,
    pub target: u32,
    levels: (u32, u32),
    swizzle: [u32; 4],
}

pub(crate) struct Buf {
    pub buffer: glow::Buffer,
    pub len: usize,
}

pub(crate) struct Rb {
    pub rb: glow::Renderbuffer,
}

/// Attachments of a framebuffer object: four colours, depth, stencil.
pub(crate) type Attachments = [Attach; 6];

pub(crate) struct Block {
    /// GL block index of every instance.
    indices: Vec<u32>,
    pub index: usize,
    bound: Vec<u32>,
}

/// Locations and last uploads for one page uniform. Sampler state can
/// change without the page assigning a new texture unit to the sampler.
pub(crate) struct Uniform {
    pub index: usize,
    pub location: Option<glow::UniformLocation>,
    pub shadow: Vec<u32>,
    pub state: Option<glow::UniformLocation>,
    pub state_shadow: Vec<f32>,
}

pub(crate) struct Program {
    pub program: glow::Program,
    pub uniforms: Vec<Uniform>,
    pub blocks: Vec<Block>,
}

impl Program {
    /// Gives every instance of every block the binding point the page chose.
    pub unsafe fn bind_blocks(&mut self, g: &glow::Context, e: &Executable) {
        for block in &mut self.blocks {
            let Some(b) = e.blocks.get(block.index) else { continue };
            for (i, (&at, bound)) in block.indices.iter().zip(&mut block.bound).enumerate() {
                let binding = b.binding + i as u32;
                if *bound != binding {
                    g.uniform_block_binding(self.program, at, binding);
                    *bound = binding;
                }
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct Objects {
    pub buffers: HashMap<u32, Buf>,
    pub textures: HashMap<u32, Tex>,
    pub renderbuffers: HashMap<u32, Rb>,
    framebuffers: Vec<(Attachments, glow::Framebuffer)>,
    // A relink releases the previous entry. Uniform block rebindings
    // change the executable's Arc but keep the same program and locations.
    programs: HashMap<u32, Program>,
    dummies: HashMap<(usize, Class), glow::Texture>,
    samplers: Vec<Option<(glow::Sampler, [u32; 10])>>,
    /// Largest anisotropy the device filters with; 1 without the extension.
    pub anisotropy: f32,
}

pub(crate) unsafe fn compile(g: &glow::Context, kind: u32, source: &str) -> Result<glow::Shader, String> {
    let shader = g.create_shader(kind)?;
    g.shader_source(shader, source);
    g.compile_shader(shader);
    if !g.get_shader_compile_status(shader) {
        let log = g.get_shader_info_log(shader);
        g.delete_shader(shader);
        return Err(log);
    }
    Ok(shader)
}

pub(crate) unsafe fn link(g: &glow::Context, vertex: &str, fragment: &str, feedback: &[String], mode: u32) -> Result<glow::Program, String> {
    let vs = compile(g, gl::VERTEX_SHADER, vertex).map_err(|e| format!("vertex: {e}"))?;
    let fs = compile(g, gl::FRAGMENT_SHADER, fragment).map_err(|e| format!("fragment: {e}"));
    let fs = match fs {
        Ok(fs) => fs,
        Err(e) => {
            g.delete_shader(vs);
            return Err(e);
        }
    };
    let program = g.create_program();
    let result = program.and_then(|program| {
        g.attach_shader(program, vs);
        g.attach_shader(program, fs);
        if !feedback.is_empty() {
            let names: Vec<&str> = feedback.iter().map(String::as_str).collect();
            g.transform_feedback_varyings(program, &names, mode);
        }
        g.link_program(program);
        if g.get_program_link_status(program) {
            Ok(program)
        } else {
            let log = g.get_program_info_log(program);
            g.delete_program(program);
            Err(format!("link: {log}"))
        }
    });
    // The program keeps them for as long as it needs them.
    g.delete_shader(vs);
    g.delete_shader(fs);
    result
}

impl Objects {
    /// The buffer object, holding the context's bytes if it is new or its size
    /// changed. A buffer kept up to date is not uploaded again: transform
    /// feedback may have written what the context has not read back.
    pub unsafe fn buffer(&mut self, g: &glow::Context, cx: &Context, id: u32) -> DeviceResult<glow::Buffer> {
        let bytes = &cx.buffers.get(&id).ok_or(Lost::Refused)?.bytes;
        if let Some(b) = self.buffers.get(&id) {
            if b.len == bytes.len() {
                return Ok(b.buffer);
            }
        }
        self.upload(g, cx, id, 0..bytes.len(), true)
    }

    pub unsafe fn upload(&mut self, g: &glow::Context, cx: &Context, id: u32, range: std::ops::Range<usize>, resized: bool) -> DeviceResult<glow::Buffer> {
        let bytes = &cx.buffers.get(&id).ok_or(Lost::Refused)?.bytes;
        if i32::try_from(bytes.len()).is_err() {
            return Err(Lost::Memory);
        }
        let b = match self.buffers.entry(id) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let buffer = g.create_buffer().map_err(|_| Lost::Memory)?;
                entry.insert(Buf { buffer, len: usize::MAX })
            }
        };
        // A target that is not vertex array state.
        g.bind_buffer(glow::COPY_WRITE_BUFFER, Some(b.buffer));
        if resized || b.len != bytes.len() {
            g.buffer_data_u8_slice(glow::COPY_WRITE_BUFFER, bytes, glow::DYNAMIC_DRAW);
            b.len = bytes.len();
        } else {
            let data = bytes.get(range.clone()).ok_or(Lost::Refused)?;
            if !data.is_empty() {
                g.buffer_sub_data_u8_slice(glow::COPY_WRITE_BUFFER, range.start as i32, data);
            }
        }
        g.bind_buffer(glow::COPY_WRITE_BUFFER, None);
        Ok(b.buffer)
    }

    /// The texture object of the context's texture, made if need be.
    pub unsafe fn texture(&mut self, g: &glow::Context, cx: &Context, id: u32) -> DeviceResult<(glow::Texture, u32)> {
        let target = cx.textures.get(&id).ok_or(Lost::Refused)?.target;
        if let Some(t) = self.textures.get(&id) {
            return Ok((t.tex, t.target));
        }
        let tex = g.create_texture().map_err(|_| Lost::Memory)?;
        self.textures.insert(id, Tex { tex, target, levels: (0, 1000), swizzle: IDENTITY });
        Ok((tex, target))
    }

    /// Also restore the default mapping when an upload replaces a legacy image.
    pub unsafe fn set_swizzle(&mut self, g: &glow::Context, id: u32, fmt: &Format) -> DeviceResult {
        let t = self.textures.get_mut(&id).ok_or(Lost::Refused)?;
        let wanted = swizzle(fmt);
        if t.swizzle != wanted {
            let names = [glow::TEXTURE_SWIZZLE_R, glow::TEXTURE_SWIZZLE_G, glow::TEXTURE_SWIZZLE_B, glow::TEXTURE_SWIZZLE_A];
            for (i, name) in names.into_iter().enumerate() {
                if t.swizzle[i] != wanted[i] {
                    g.tex_parameter_i32(t.target, name, wanted[i] as i32);
                }
            }
            t.swizzle = wanted;
        }
        Ok(())
    }

    /// Sets the levels a mipmapped lookup of the bound texture may use.
    pub unsafe fn levels(&mut self, g: &glow::Context, id: u32, base: u32, max: u32) {
        let Some(t) = self.textures.get_mut(&id) else { return };
        let wanted = (base, max);
        if t.levels != wanted {
            g.tex_parameter_i32(t.target, gl::TEXTURE_BASE_LEVEL, wanted.0 as i32);
            g.tex_parameter_i32(t.target, gl::TEXTURE_MAX_LEVEL, wanted.1 as i32);
            t.levels = wanted;
        }
    }

    /// Makes (or remakes) a renderbuffer and clears it: colour zero (GL reads
    /// a missing alpha as one), depth 1, stencil 0. Changes raster state.
    pub unsafe fn renderbuffer(&mut self, g: &glow::Context, cx: &Context, id: u32, max_size: u32) -> DeviceResult {
        let r = cx.renderbuffers.get(&id).ok_or(Lost::Refused)?;
        if r.width > max_size || r.height > max_size {
            return Err(Lost::Refused);
        }
        let rb = match self.renderbuffers.get(&id) {
            Some(r) => r.rb,
            None => {
                let rb = g.create_renderbuffer().map_err(|_| Lost::Memory)?;
                self.renderbuffers.insert(id, Rb { rb });
                rb
            }
        };
        let internal = if r.format == gl::DEPTH_STENCIL { DEPTH_STENCIL_RENDERBUFFER } else { r.format };
        g.bind_renderbuffer(gl::RENDERBUFFER, Some(rb));
        // One sample whatever the page asked for, as the software path keeps.
        g.renderbuffer_storage(gl::RENDERBUFFER, internal, r.width as i32, r.height as i32);
        if r.width == 0 || r.height == 0 {
            return Ok(());
        }
        let (kind, point) = match internal {
            gl::DEPTH24_STENCIL8 | gl::DEPTH32F_STENCIL8 => (Kind::Depth, gl::DEPTH_STENCIL_ATTACHMENT),
            gl::STENCIL_INDEX8 => (Kind::Depth, gl::STENCIL_ATTACHMENT),
            gl::DEPTH_COMPONENT16 | gl::DEPTH_COMPONENT24 | gl::DEPTH_COMPONENT32F => (Kind::Depth, gl::DEPTH_ATTACHMENT),
            _ => (format::sized(internal).map_or(Kind::Float, |f| f.kind), gl::COLOR_ATTACHMENT0),
        };
        let fbo = g.create_framebuffer().map_err(|_| Lost::Memory)?;
        g.bind_framebuffer(gl::DRAW_FRAMEBUFFER, Some(fbo));
        g.framebuffer_renderbuffer(gl::DRAW_FRAMEBUFFER, point, gl::RENDERBUFFER, Some(rb));
        let complete = g.check_framebuffer_status(gl::DRAW_FRAMEBUFFER) == gl::FRAMEBUFFER_COMPLETE;
        if complete {
            g.disable(0x0C11); // scissor test
            g.disable(0x8C89); // rasterizer discard
            g.color_mask(true, true, true, true);
            g.depth_mask(true);
            g.stencil_mask(u32::MAX);
            match kind {
                Kind::Depth => {
                    g.clear_depth_f32(1.0);
                    g.clear_stencil(0);
                    g.clear(gl::DEPTH_BUFFER_BIT | gl::STENCIL_BUFFER_BIT);
                }
                Kind::Int => g.clear_buffer_i32_slice(COLOR, 0, &[0; 4]),
                Kind::Uint => g.clear_buffer_u32_slice(COLOR, 0, &[0; 4]),
                Kind::Float => g.clear_buffer_f32_slice(COLOR, 0, &[0.0; 4]),
            }
        }
        g.delete_framebuffer(fbo);
        if complete {
            Ok(())
        } else {
            Err(Lost::Refused)
        }
    }

    /// Drops the cached framebuffers that use an attachment matching `gone`.
    unsafe fn forget(&mut self, g: &glow::Context, gone: impl Fn(Attach) -> bool) {
        self.framebuffers.retain(|(key, fbo)| {
            let keep = !key.iter().any(|&a| gone(a));
            if !keep {
                g.delete_framebuffer(*fbo);
            }
            keep
        });
    }

    /// Binds to `target` the framebuffer object with these attachments.
    pub unsafe fn framebuffer(&mut self, g: &glow::Context, target: u32, key: Attachments) -> DeviceResult {
        if let Some(&(_, fbo)) = self.framebuffers.iter().find(|f| f.0 == key) {
            g.bind_framebuffer(target, Some(fbo));
            return Ok(());
        }
        if self.framebuffers.len() >= MAX_FRAMEBUFFERS {
            let (_, old) = self.framebuffers.remove(0);
            g.delete_framebuffer(old);
        }
        let fbo = g.create_framebuffer().map_err(|_| Lost::Memory)?;
        g.bind_framebuffer(target, Some(fbo));
        let points = [0, 1, 2, 3].map(|i| gl::COLOR_ATTACHMENT0 + i).into_iter().chain([gl::DEPTH_ATTACHMENT, gl::STENCIL_ATTACHMENT]);
        let mut result = Ok(());
        for (point, &a) in points.zip(&key) {
            match a {
                Attach::None => {}
                Attach::Renderbuffer(id) => match self.renderbuffers.get(&id) {
                    Some(r) => g.framebuffer_renderbuffer(target, point, gl::RENDERBUFFER, Some(r.rb)),
                    None => result = Err(Lost::Refused),
                },
                Attach::Texture { id, face, level, layer } => match self.textures.get(&id) {
                    Some(t) if matches!(t.target, gl::TEXTURE_3D | gl::TEXTURE_2D_ARRAY) => {
                        g.framebuffer_texture_layer(target, point, Some(t.tex), level as i32, layer as i32)
                    }
                    Some(t) => {
                        let face = if t.target == gl::TEXTURE_CUBE_MAP { gl::TEXTURE_CUBE_MAP_POSITIVE_X + face.min(5) as u32 } else { gl::TEXTURE_2D };
                        g.framebuffer_texture_2d(target, point, face, Some(t.tex), level as i32)
                    }
                    None => result = Err(Lost::Refused),
                },
            }
        }
        if result.is_ok() && g.check_framebuffer_status(target) != gl::FRAMEBUFFER_COMPLETE {
            result = Err(Lost::Refused);
        }
        if result.is_ok() {
            self.framebuffers.push((key, fbo));
        } else {
            g.delete_framebuffer(fbo);
        }
        result
    }

    /// The program for an executable, compiled and looked up once.
    /// `failed` receives the driver's log.
    pub unsafe fn program(&mut self, g: &glow::Context, id: u32, e: &Executable, failed: &mut String) -> DeviceResult<&mut Program> {
        let vacant = match self.programs.entry(id) {
            Entry::Occupied(p) => return Ok(p.into_mut()),
            Entry::Vacant(p) => p,
        };
        let text = e.emitted.as_deref().ok_or(Lost::Refused)?;
        if text.uniforms.iter().any(|(_, i)| *i >= e.uniforms.len()) || text.blocks.iter().any(|(_, i)| *i >= e.blocks.len()) {
            return Err(Lost::Refused);
        }
        let program = link(g, &text.vertex, &text.fragment, &text.feedback, e.feedback_mode).map_err(|log| {
            *failed = log;
            Lost::Refused
        })?;
        let mut uniforms = Vec::new();
        for (name, index) in &text.uniforms {
            let index = *index;
            let location = g.get_uniform_location(program, name);
            let state = if e.uniforms[index].ty.is_sampler() {
                g.get_uniform_location(program, &sampler_state(name))
            } else {
                None
            };
            if location.is_some() || state.is_some() {
                uniforms.push(Uniform { index, location, shadow: Vec::new(), state, state_shadow: Vec::new() });
            }
        }
        let mut blocks = Vec::new();
        for (name, index) in &text.blocks {
            let instances = e.blocks[*index].instances;
            let mut indices = Vec::new();
            for i in 0..instances {
                let found = if instances == 1 {
                    g.get_uniform_block_index(program, name).or_else(|| g.get_uniform_block_index(program, &format!("{name}[0]")))
                } else {
                    g.get_uniform_block_index(program, &format!("{name}[{i}]"))
                };
                indices.extend(found);
            }
            if indices.len() == instances as usize {
                blocks.push(Block { bound: vec![u32::MAX; indices.len()], indices, index: *index });
            }
        }
        Ok(vacant.insert(Program { program, uniforms, blocks }))
    }

    /// The black (for integers, 0 0 0 1; for shadows, never passing) texture a
    /// sampler reads when the page's texture is missing, incomplete or of
    /// another kind. Leaves it bound to the active unit.
    pub unsafe fn bind_dummy(&mut self, g: &glow::Context, slot: usize, class: Class) -> DeviceResult {
        let target = [gl::TEXTURE_2D, gl::TEXTURE_CUBE_MAP, gl::TEXTURE_3D, gl::TEXTURE_2D_ARRAY][slot.min(3)];
        if let Some(&t) = self.dummies.get(&(slot, class)) {
            g.bind_texture(target, Some(t));
            return Ok(());
        }
        let tex = g.create_texture().map_err(|_| Lost::Memory)?;
        g.bind_texture(target, Some(tex));
        let (internal, format, ty, texel): (u32, u32, u32, &[u8]) = match class {
            Class::Float => (gl::RGBA8, gl::RGBA, gl::UNSIGNED_BYTE, &[0, 0, 0, 255]),
            Class::Int => (gl::RGBA8I, gl::RGBA_INTEGER, gl::BYTE, &[0, 0, 0, 1]),
            Class::Uint => (gl::RGBA8UI, gl::RGBA_INTEGER, gl::UNSIGNED_BYTE, &[0, 0, 0, 1]),
            Class::Shadow => (gl::DEPTH_COMPONENT16, gl::DEPTH_COMPONENT, gl::UNSIGNED_SHORT, &[0, 0]),
        };
        let data = glow::PixelUnpackData::Slice(Some(texel));
        match target {
            gl::TEXTURE_3D | gl::TEXTURE_2D_ARRAY => g.tex_image_3d(target, 0, internal as i32, 1, 1, 1, 0, format, ty, data),
            gl::TEXTURE_CUBE_MAP => {
                for face in 0..6 {
                    g.tex_image_2d(gl::TEXTURE_CUBE_MAP_POSITIVE_X + face, 0, internal as i32, 1, 1, 0, format, ty, glow::PixelUnpackData::Slice(Some(texel)));
                }
            }
            _ => g.tex_image_2d(target, 0, internal as i32, 1, 1, 0, format, ty, data),
        }
        g.tex_parameter_i32(target, gl::TEXTURE_MIN_FILTER, gl::NEAREST as i32);
        g.tex_parameter_i32(target, gl::TEXTURE_MAG_FILTER, gl::NEAREST as i32);
        g.tex_parameter_i32(target, gl::TEXTURE_MAX_LEVEL, 0);
        if class == Class::Shadow {
            g.tex_parameter_i32(target, gl::TEXTURE_COMPARE_MODE, gl::COMPARE_REF_TO_TEXTURE as i32);
            g.tex_parameter_i32(target, gl::TEXTURE_COMPARE_FUNC, gl::NEVER as i32);
        }
        self.dummies.insert((slot, class), tex);
        Ok(())
    }

    /// Binds a sampler object holding `p` to a device unit.
    pub unsafe fn sampler(&mut self, g: &glow::Context, unit: u32, p: &Params, kind: Kind) -> DeviceResult {
        let p = &device_params(p, kind);
        let i = unit as usize;
        if self.samplers.len() <= i {
            self.samplers.resize(i + 1, None);
        }
        let key = params_key(p);
        let (sampler, old) = match self.samplers[i] {
            Some(s) => (s.0, Some(s.1)),
            None => (g.create_sampler().map_err(|_| Lost::Memory)?, None),
        };
        if old != Some(key) {
            for (name, value) in [
                (gl::TEXTURE_MIN_FILTER, p.min),
                (gl::TEXTURE_MAG_FILTER, p.mag),
                (gl::TEXTURE_WRAP_S, p.wrap_s),
                (gl::TEXTURE_WRAP_T, p.wrap_t),
                (gl::TEXTURE_WRAP_R, p.wrap_r),
                (gl::TEXTURE_COMPARE_MODE, p.compare_mode),
                (gl::TEXTURE_COMPARE_FUNC, p.compare_func),
            ] {
                g.sampler_parameter_i32(sampler, name, value as i32);
            }
            // For the lookups whose level the driver chooses; the shader has
            // clamped the others already.
            g.sampler_parameter_f32(sampler, gl::TEXTURE_MIN_LOD, p.min_lod);
            g.sampler_parameter_f32(sampler, gl::TEXTURE_MAX_LOD, p.max_lod);
            if self.anisotropy > 1.0 {
                g.sampler_parameter_f32(sampler, TEXTURE_MAX_ANISOTROPY, p.anisotropy.clamp(1.0, self.anisotropy));
            }
            self.samplers[i] = Some((sampler, key));
        }
        g.bind_sampler(unit, Some(sampler));
        Ok(())
    }

    /// Drop dependent framebuffers first. GL may keep a deleted attachment
    /// alive for as long as an unbound framebuffer references it.
    pub unsafe fn release(&mut self, g: &glow::Context, resource: Resource) {
        match resource {
            Resource::Buffer(id) => {
                if let Some(b) = self.buffers.remove(&id) {
                    g.delete_buffer(b.buffer);
                }
            }
            Resource::Texture(id) => {
                if let Some(t) = self.textures.remove(&id) {
                    self.forget(g, |a| matches!(a, Attach::Texture { id: of, .. } if of == id));
                    g.delete_texture(t.tex);
                }
            }
            Resource::Renderbuffer(id) => {
                if let Some(r) = self.renderbuffers.remove(&id) {
                    self.forget(g, |a| a == Attach::Renderbuffer(id));
                    g.delete_renderbuffer(r.rb);
                }
            }
            Resource::Program(id) => {
                if let Some(p) = self.programs.remove(&id) {
                    // A deleted current program lives until unbound. Every
                    // draw binds its program before uploading uniforms.
                    g.use_program(None);
                    g.delete_program(p.program);
                }
            }
        }
    }

    /// End-of-frame backstop, also for preserved drawing buffers.
    pub unsafe fn sweep(&mut self, g: &glow::Context, cx: &Context) {
        let mut dead = Vec::new();
        dead.extend(self.buffers.keys().filter(|&id| !cx.buffers.contains_key(id)).copied().map(Resource::Buffer));
        dead.extend(self.textures.keys().filter(|&id| !cx.textures.contains_key(id)).copied().map(Resource::Texture));
        dead.extend(self.renderbuffers.keys().filter(|&id| !cx.renderbuffers.contains_key(id)).copied().map(Resource::Renderbuffer));
        dead.extend(self.programs.keys().filter(|&id| cx.programs.get(id).is_none_or(|p| p.executable.is_none())).copied().map(Resource::Program));
        for resource in dead {
            self.release(g, resource);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::storage;
    use crate::glsl::types::Type;

    #[test]
    fn legacy_float_images_sample_the_channels_of_the_base_image() {
        let mut c = Context::new(1, 1).unwrap();
        c.enable_extension("OES_texture_float");
        c.enable_extension("OES_texture_half_float");
        let t = c.create_texture();
        c.bind_texture(gl::TEXTURE_2D, t).unwrap();
        for ty in [gl::FLOAT, gl::HALF_FLOAT_OES] {
            for (format, channels, rgba) in [
                (gl::LUMINANCE, gl::RED, [0.25, 0.25, 0.25, 1.0]),
                (gl::ALPHA, gl::RED, [0.0, 0.0, 0.0, 0.25]),
                (gl::LUMINANCE_ALPHA, gl::RG, [0.25, 0.25, 0.25, 0.75]),
            ] {
                let data: Vec<u8> = if ty == gl::FLOAT {
                    [0.25f32, 0.75].into_iter().flat_map(f32::to_le_bytes).collect()
                } else {
                    [0x3400u16, 0x3a00].into_iter().flat_map(u16::to_le_bytes).collect()
                };
                c.tex_image_2d(gl::TEXTURE_2D, 0, format, 1, 1, 0, format, ty, Some(&data)).unwrap();
                let level = c.textures[&t].level(0, 0).unwrap();
                assert_eq!(storage(&level.fmt).1, channels);
                let sampled = swizzle(&level.fmt).map(|src| match src {
                    gl::ZERO => 0.0,
                    gl::ONE => 1.0,
                    gl::RED => 0.25,
                    glow::GREEN if channels == gl::RG => 0.75,
                    _ => panic!("unexpected source {src:#x}"),
                });
                assert_eq!(sampled, rgba);
                assert_eq!(level.texels[0].map(f32::from_bits), rgba);
                c.tex_image_2d(gl::TEXTURE_2D, 0, format, 1, 1, 0, format, gl::UNSIGNED_BYTE, None).unwrap();
                assert_eq!(swizzle(&c.textures[&t].level(0, 0).unwrap().fmt), IDENTITY);
            }
        }
        assert_eq!(swizzle(&format::sized(gl::RG16F).unwrap()), IDENTITY);
        assert_eq!(swizzle(&format::sized(gl::RGBA32F).unwrap()), IDENTITY);
    }

    #[test]
    fn every_sized_format_has_an_upload_the_context_accepts() {
        for internal in 0x8000..0x9000u32 {
            let Some(f) = format::sized(internal) else { continue };
            let (i, format, ty) = storage(&f);
            assert_eq!(format::resolve(i, format, ty, true).map(|r| r.internal), Ok(internal), "{internal:#x}");
        }
        for (format, ty) in [(gl::RGB, gl::UNSIGNED_SHORT_5_6_5), (gl::RGBA, gl::UNSIGNED_SHORT_4_4_4_4), (gl::ALPHA, gl::UNSIGNED_BYTE)] {
            assert_eq!(storage(&format::resolve(format, format, ty, false).unwrap()), (format, format, ty));
        }
    }

    #[test]
    fn a_sampler_follows_its_level_clamps_and_anisotropy() {
        let p = Params::default();
        for other in [Params { min_lod: 2.0, ..p }, Params { max_lod: 3.0, ..p }, Params { anisotropy: 8.0, ..p }, Params { min: gl::NEAREST, ..p }] {
            assert_ne!(params_key(&p), params_key(&other));
        }
    }

    #[test]
    fn samplers_of_two_kinds_on_one_unit_get_two_device_units() {
        let uses = [(0, (0, Class::Float)), (0, (1, Class::Float)), (0, (0, Class::Float)), (3, (0, Class::Float)), (0, (0, Class::Int))];
        let (of, units) = assign_units(&uses);
        assert_eq!(of, [0, 1, 0, 2, 3]);
        assert_eq!(units.len(), 4);
    }

    #[test]
    fn uniform_values_are_read_from_the_stage_that_has_them() {
        let memory = Memory { vs: vec![1, 2, 3, 4, 5], fs: vec![9, 8, 7, 6] };
        let mut slot = UniformSlot { name: "a[0]".into(), base_name: "a".into(), ty: Type::matrix(2, 2), size: 1, vs: Some(1), fs: None, first: 0 };
        assert_eq!(uniform_cells(&slot, &memory), Some(&[2, 3, 4, 5][..]));
        slot.size = 2;
        assert_eq!(uniform_cells(&slot, &memory), None);
        (slot.size, slot.vs, slot.fs) = (1, None, Some(0));
        assert_eq!(uniform_cells(&slot, &memory), Some(&[9, 8, 7, 6][..]));
    }

    #[test]
    fn image_sizes_do_not_overflow_and_sampler_classes_follow_gl() {
        assert_eq!(image_bytes([3, 2, 1], gl::RGB, gl::UNSIGNED_BYTE), Some(18));
        assert_eq!(image_bytes([u32::MAX, u32::MAX, u32::MAX], gl::RGBA, gl::FLOAT), None);
        assert!(zeros(MAX_LEVEL_BYTES + 1).is_err());
        let linear = Params { min: gl::LINEAR, mag: gl::LINEAR, ..Params::default() };
        let asked = |kind, compare_mode| device_params(&Params { compare_mode, ..linear }, kind);
        assert_eq!((asked(Kind::Depth, gl::NONE).min, asked(Kind::Depth, gl::NONE).mag), (gl::NEAREST, gl::NEAREST));
        assert_eq!(asked(Kind::Depth, gl::COMPARE_REF_TO_TEXTURE).mag, gl::LINEAR);
        assert_eq!(asked(Kind::Float, gl::NONE).min, gl::LINEAR);
        assert!(class_matches(Class::Float, Kind::Depth, false));
        assert!(!class_matches(Class::Float, Kind::Depth, true));
        assert!(!class_matches(Class::Shadow, Kind::Depth, false));
        assert!(!class_matches(Class::Int, Kind::Uint, false));
    }
}
