//! The GL side of the scene plan: one `GL_TEXTURE_2D_ARRAY` of 256 x 256
//! slices (tiles, layer cells, sprites), instanced rectangles drawn with
//! `texelFetch` (no filtering: every rectangle is 1:1 at whole pixels), and
//! the window texture of the compositor for the chrome strips. It borrows the
//! context of [`GlBackend`] and leaves that backend's state as it expects it.
//!
//! Pixels are the rasterizer's `u32`s uploaded as RGBA bytes (red holds
//! blue), the shader reads `.bgra`. A slice holds `0x00RRGGBB` for base tiles
//! (drawn with the alpha forced to 1) and premultiplied ARGB for layers.

use glow::HasContext;

use super::exec::{Batch, Instance, SceneBackend, Target};
use super::gl::GlBackend;
use super::blur::{self, Blur};
use super::scene::{Blend, PlanBackdrop};
use super::tile_cache::{CacheConfig, TileCache};

const VERTEX: &str = r#"
uniform vec2 u_target;   // the surface
uniform vec2 u_offset;   // where the canvas starts in the surface
in vec4 a_rect;          // dest x, y, w, h (canvas px)
in vec4 a_src;           // src x, y, slot (negative: none), fade 0..1
in vec4 a_color;
in vec4 a_x0;            // animated: ia, ib, ic, id
in vec4 a_x1;            // ie, if, base x, base y
in vec4 a_x2;            // ink origin x, y, cell x, y
flat out vec4 v_color;
flat out int v_slot;
flat out float v_fade;
flat out vec4 v_x0;
flat out vec4 v_x1;
flat out vec4 v_x2;
out vec2 v_texel;
out vec2 v_px;
void main() {
    vec2 corner = vec2(float(gl_VertexID & 1), float(gl_VertexID >> 1));
    vec2 p = a_rect.xy + corner * a_rect.zw;
    v_texel = a_src.xy + corner * a_rect.zw;
    v_color = a_color;
    v_fade = a_src.w;
    v_x0 = a_x0; v_x1 = a_x1; v_x2 = a_x2;
    v_px = p;
    v_slot = int(a_src.z + 0.5);
    vec2 s = p + u_offset;
    gl_Position = vec4(s.x / u_target.x * 2.0 - 1.0, 1.0 - s.y / u_target.y * 2.0, 0.0, 1.0);
}
"#;

const FRAGMENT: &str = r#"
#ifdef GL_ES
precision highp sampler2D;
precision highp sampler2DArray;
#endif
uniform sampler2DArray u_array;
uniform sampler2D u_window;
uniform sampler2D u_blur;
uniform vec4 u_box;  // the blurred box: x, y, and device px to its texture's width and height
uniform sampler2D u_page;
uniform vec2 u_target;
uniform vec2 u_offset;
// 0 array texel, 1 array texel (alpha forced to 1), 2 colour, 3 window texel, 4 resampled animated cell, 5 the blurred box,
// 6 magnified page, 7 resampled opaque tile
uniform int u_mode;
flat in vec4 v_color;
flat in int v_slot;
flat in float v_fade;
flat in vec4 v_x0;
flat in vec4 v_x1;
flat in vec4 v_x2;
in vec2 v_texel;
in vec2 v_px;
out vec4 o_color;
void main() {
    if (u_mode == 2) { o_color = v_color * v_fade; return; }
    if (u_mode == 5) {
        // (The texture repeats mirrored: so does what the blur read at the edges.)
        o_color = vec4(textureLod(u_blur, (v_px - u_box.xy) / u_box.zw, 0.0).rgb, 1.0) * v_fade;
        return;
    }
    if (u_mode == 6) {
        // v_x0: picture px per window px, then the picture px at window px v_x1.zw, held inside v_x2 (the page area).
        vec2 p = clamp((v_px - v_x1.zw) * v_x0.x + v_x1.xy, v_x2.xy + 0.5, v_x2.zw - 0.5) + u_offset;
        // (Drawn by this shader: right colours, the first row at the bottom.)
        o_color = vec4(texture(u_page, vec2(p.x, u_target.y - p.y) / u_target).rgb, 1.0);
        return;
    }
    if (u_mode == 7) {
        // An opaque tile at another scale; past its edge its last pixels go on.
        vec2 r = (v_px - v_x1.zw) * vec2(v_x0.x, v_x0.w) + v_x1.xy - 0.5;
        vec2 f0 = floor(r);
        vec2 tt = r - f0;
        ivec2 i0 = clamp(ivec2(f0), ivec2(0), ivec2(255));
        ivec2 i1 = clamp(ivec2(f0) + 1, ivec2(0), ivec2(255));
        vec4 c00 = texelFetch(u_array, ivec3(i0, v_slot), 0);
        vec4 c10 = texelFetch(u_array, ivec3(i1.x, i0.y, v_slot), 0);
        vec4 c01 = texelFetch(u_array, ivec3(i0.x, i1.y, v_slot), 0);
        vec4 c11 = texelFetch(u_array, ivec3(i1, v_slot), 0);
        o_color = vec4(mix(mix(c00, c10, tt.x), mix(c01, c11, tt.x), tt.y).bgr, 1.0);
        return;
    }
    if (u_mode == 4) {
        // As animated::blend_with_props: the pixel's centre on the grid, then at rest.
        vec2 g = v_px - v_x1.zw;
        vec2 r = vec2(v_x0.x * g.x + v_x0.z * g.y + v_x1.x - v_x2.x - 0.5, v_x0.y * g.x + v_x0.w * g.y + v_x1.y - v_x2.y - 0.5);
        vec2 f0 = floor(r);
        vec2 tt = r - f0;
        ivec2 i0 = ivec2(f0) - ivec2(v_x2.zw);
        if (i0.x < 0 || i0.y < 0 || i0.x >= 254 || i0.y >= 254) discard;
        vec4 c00 = texelFetch(u_array, ivec3(i0, v_slot), 0);
        vec4 c10 = texelFetch(u_array, ivec3(i0 + ivec2(1, 0), v_slot), 0);
        vec4 c01 = texelFetch(u_array, ivec3(i0 + ivec2(0, 1), v_slot), 0);
        vec4 c11 = texelFetch(u_array, ivec3(i0 + ivec2(1, 1), v_slot), 0);
        vec4 c = mix(mix(c00, c10, tt.x), mix(c01, c11, tt.x), tt.y).bgra;
        if (c.a <= 0.0) discard;
        o_color = c * v_fade;
        return;
    }
    ivec2 t = ivec2(floor(v_texel));
    vec4 c;
    if (u_mode == 3) c = texelFetch(u_window, t, 0).bgra;
    else c = texelFetch(u_array, ivec3(t, v_slot), 0).bgra;
    if (u_mode != 0) c.a = 1.0;
    o_color = c * v_fade;
}
"#;

const FLOATS_PER_INSTANCE: usize = 24;
const ATTRIBS: u32 = 6;

pub struct ArrayBackend {
    program: glow::Program,
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    array: glow::Texture,
    window: glow::Texture,
    /// What a zoomed page is drawn into before it is shown magnified: only
    /// there while pages are zoomed.
    page: Option<PageTarget>,
    slots: u32,
    capacity: u32,
    u_target: Option<glow::UniformLocation>,
    u_offset: Option<glow::UniformLocation>,
    u_mode: Option<glow::UniformLocation>,
    target: (u32, u32),
    origin: (i32, i32),
    scratch: Vec<f32>,
    blur: Option<Blur>,
    /// This frame is drawn into the texture of `blur`.
    reads: bool,
    /// What went wrong with it.
    error: Option<String>,
    u_box: Option<glow::UniformLocation>,
    pub draws: u32,
    pub binds: u32,
}

/// Set once when this driver cannot draw into a texture: zoomed pages are
/// then left to the CPU.
pub static NO_PAGE_TARGET: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A texture the size of the surface to draw into.
struct PageTarget {
    fbo: glow::Framebuffer,
    texture: glow::Texture,
    size: (u32, u32),
}

impl PageTarget {
    /// `None` when the driver cannot draw into such a texture.
    fn new(ctx: &glow::Context, size: (u32, u32)) -> Option<PageTarget> {
        // SAFETY: the context is current on this thread; no client memory is read.
        unsafe {
            let texture = ctx.create_texture().ok()?;
            ctx.active_texture(glow::TEXTURE0 + UNIT_PAGE);
            ctx.bind_texture(glow::TEXTURE_2D, Some(texture));
            for (name, value) in [(glow::TEXTURE_MIN_FILTER, glow::LINEAR), (glow::TEXTURE_MAG_FILTER, glow::LINEAR), (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE), (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE)] {
                ctx.tex_parameter_i32(glow::TEXTURE_2D, name, value as i32);
            }
            ctx.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, size.0 as i32, size.1 as i32, 0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(None));
            ctx.active_texture(glow::TEXTURE0);
            let Ok(fbo) = ctx.create_framebuffer() else {
                ctx.delete_texture(texture);
                return None;
            };
            ctx.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            ctx.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(texture), 0);
            let target = PageTarget { fbo, texture, size };
            if ctx.check_framebuffer_status(glow::FRAMEBUFFER) != glow::FRAMEBUFFER_COMPLETE {
                target.delete(ctx);
                return None;
            }
            Some(target)
        }
    }

    fn delete(self, ctx: &glow::Context) {
        // SAFETY: as above; nothing uses them any more.
        unsafe {
            ctx.delete_framebuffer(self.fbo);
            ctx.delete_texture(self.texture);
        }
    }
}

/// Texture units of this backend (unit 0 stays the compositor's).
const UNIT_ARRAY: u32 = 3;
const UNIT_WINDOW: u32 = 4;
const UNIT_PAGE: u32 = 6;

/// Allocate the tile storage using the same limits and format on the
/// first frame and on later resizes. Unit 0 belongs to the compositor.
fn define_array(ctx: &glow::Context, array: glow::Texture, slots: usize) -> Result<(), String> {
    // SAFETY: the present thread owns the current context and the array.
    // The uploads come later, so there is no client pixel buffer.
    unsafe {
        let max = ctx.get_parameter_i32(glow::MAX_ARRAY_TEXTURE_LAYERS).max(0) as usize;
        if !(1..=max).contains(&slots) {
            return Err(format!("invalid tile array size {slots} (limit {max})"));
        }
        let target = glow::TEXTURE_2D_ARRAY;
        ctx.active_texture(glow::TEXTURE0 + UNIT_ARRAY);
        ctx.bind_texture(target, Some(array));
        ctx.tex_parameter_i32(target, glow::TEXTURE_MIN_FILTER, glow::NEAREST as i32);
        ctx.tex_parameter_i32(target, glow::TEXTURE_MAG_FILTER, glow::NEAREST as i32);
        ctx.tex_parameter_i32(target, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
        ctx.tex_parameter_i32(target, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
        ctx.tex_image_3d(target, 0, glow::RGBA8 as i32, 256, 256, slots as i32, 0,
            glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(None));
        ctx.active_texture(glow::TEXTURE0);
    }
    Ok(())
}

impl ArrayBackend {
    /// `capacity` slices are allocated at once. The context of `gl` must be
    /// current.
    pub fn new(gl: &GlBackend, capacity: u32) -> Result<ArrayBackend, String> {
        let ctx = gl.context();
        unsafe {
            let header = gl.shader_header();
            let program = ctx.create_program()?;
            let mut shaders = Vec::new();
            for (kind, source) in [(glow::VERTEX_SHADER, VERTEX), (glow::FRAGMENT_SHADER, FRAGMENT)] {
                let sh = ctx.create_shader(kind)?;
                ctx.shader_source(sh, &format!("{header}{source}"));
                ctx.compile_shader(sh);
                if !ctx.get_shader_compile_status(sh) {
                    return Err(format!("array shader compile failed: {}", ctx.get_shader_info_log(sh)));
                }
                ctx.attach_shader(program, sh);
                shaders.push(sh);
            }
            ctx.bind_attrib_location(program, 0, "a_rect");
            ctx.bind_attrib_location(program, 1, "a_src");
            ctx.bind_attrib_location(program, 2, "a_color");
            ctx.bind_attrib_location(program, 3, "a_x0");
            ctx.bind_attrib_location(program, 4, "a_x1");
            ctx.bind_attrib_location(program, 5, "a_x2");
            ctx.link_program(program);
            if !ctx.get_program_link_status(program) {
                return Err(format!("array shader link failed: {}", ctx.get_program_info_log(program)));
            }
            for s in shaders {
                ctx.detach_shader(program, s);
                ctx.delete_shader(s);
            }
            ctx.use_program(Some(program));
            ctx.uniform_1_i32(ctx.get_uniform_location(program, "u_array").as_ref(), UNIT_ARRAY as i32);
            ctx.uniform_1_i32(ctx.get_uniform_location(program, "u_window").as_ref(), UNIT_WINDOW as i32);
            ctx.uniform_1_i32(ctx.get_uniform_location(program, "u_blur").as_ref(), blur::UNIT as i32);
            ctx.uniform_1_i32(ctx.get_uniform_location(program, "u_page").as_ref(), UNIT_PAGE as i32);
            let vao = ctx.create_vertex_array()?;
            let vbo = ctx.create_buffer()?;
            ctx.bind_vertex_array(Some(vao));
            ctx.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            let stride = (FLOATS_PER_INSTANCE * 4) as i32;
            for i in 0..ATTRIBS {
                ctx.enable_vertex_attrib_array(i);
                ctx.vertex_attrib_pointer_f32(i, 4, glow::FLOAT, false, stride, (i * 16) as i32);
                ctx.vertex_attrib_divisor(i, 1);
            }
            let array = ctx.create_texture()?;
            let layers = capacity.max(1);
            define_array(ctx, array, layers as usize)?;
            let ab = ArrayBackend {
                program,
                vao,
                vbo,
                array,
                window: array,
                page: None,
                slots: 0,
                capacity: layers,
                u_target: ctx.get_uniform_location(program, "u_target"),
                u_offset: ctx.get_uniform_location(program, "u_offset"),
                u_mode: ctx.get_uniform_location(program, "u_mode"),
                target: (1, 1),
                origin: (0, 0),
                scratch: Vec::new(),
                blur: None,
                reads: false,
                error: None,
                u_box: ctx.get_uniform_location(program, "u_box"),
                draws: 0,
                binds: 0,
            };
            Ok(ab)
        }
    }

    /// Redefining the texture discards every slice. Reset its cache at
    /// the same time so a reused generation still gets a full upload.
    pub fn resize(&mut self, gl: &GlBackend, cache: &mut TileCache, slots: usize) -> Result<(), String> {
        if slots == self.capacity as usize {
            return Ok(());
        }
        define_array(gl.context(), self.array, slots)?;
        self.capacity = slots as u32;
        self.slots = 0;
        *cache = TileCache::new(CacheConfig { capacity_slots: slots, ..cache.config() });
        Ok(())
    }

    /// Prepare one frame: the surface size, where the canvas sits in it, and
    /// the window texture (the compositor's) the strips read.
    pub fn frame<'a>(&'a mut self, gl: &'a GlBackend, surface: (u32, u32), origin: (i32, i32), window: Option<glow::Texture>) -> Pass<'a> {
        if let Some(w) = window {
            self.window = w;
        }
        self.draws = 0;
        self.binds = 0;
        Pass { be: self, gl, surface, origin, has_window: window.is_some() }
    }
}

/// An [`ArrayBackend`] drawing one frame into the bound framebuffer.
pub struct Pass<'a> {
    be: &'a mut ArrayBackend,
    gl: &'a GlBackend,
    surface: (u32, u32),
    origin: (i32, i32),
    has_window: bool,
}

fn rgba(color: u32, blend: Blend) -> [f32; 4] {
    let c = |s: u32| ((color >> s) & 255) as f32 / 255.0;
    match blend {
        Blend::Opaque => [c(16), c(8), c(0), 1.0],
        Blend::Over => [c(16), c(8), c(0), c(24)],
    }
}

impl Pass<'_> {
    /// SAFETY: the present thread owns the current context; the objects are this backend's.
    unsafe fn program(&self) {
        let ctx = self.gl.context();
        ctx.use_program(Some(self.be.program));
        ctx.bind_vertex_array(Some(self.be.vao));
        ctx.bind_buffer(glow::ARRAY_BUFFER, Some(self.be.vbo));
    }

    /// Did the blur of a box fail? (Then the frame is not whole.)
    pub fn take_error(&mut self) -> Option<String> {
        self.be.error.take()
    }
}

impl SceneBackend for Pass<'_> {
    fn reserve_slots(&mut self, n: u32) {
        self.be.slots = self.be.slots.max(n.min(self.be.capacity));
    }

    fn upload(&mut self, slot: u32, x: u32, y: u32, w: u32, h: u32, pixels: &[u32], stride: usize) {
        if w == 0 || h == 0 || slot >= self.be.capacity || x.saturating_add(w) > 256 || y.saturating_add(h) > 256 {
            return;
        }
        let needed = (h as usize - 1) * stride + w as usize;
        if stride < w as usize || pixels.len() < needed {
            return;
        }
        // SAFETY: `pixels` is a live slice; the byte view covers exactly its first `needed` u32s.
        let bytes = unsafe { std::slice::from_raw_parts(pixels.as_ptr() as *const u8, needed * 4) };
        let ctx = self.gl.context();
        unsafe {
            ctx.active_texture(glow::TEXTURE0 + UNIT_ARRAY);
            ctx.bind_texture(glow::TEXTURE_2D_ARRAY, Some(self.be.array));
            ctx.pixel_store_i32(glow::UNPACK_ROW_LENGTH, stride as i32);
            ctx.tex_sub_image_3d(glow::TEXTURE_2D_ARRAY, 0, x as i32, y as i32, slot as i32, w as i32, h as i32, 1, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(bytes)));
            ctx.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
            ctx.active_texture(glow::TEXTURE0);
        }
    }

    fn backdrop(&mut self, n: u16, b: &PlanBackdrop) {
        let ctx = self.gl.context();
        let Some(blur) = self.be.blur.as_mut().filter(|_| self.be.reads) else { return };
        match blur.blur(ctx, n as usize, b, self.origin) {
            // SAFETY: the present thread owns the current context; the objects are this backend's.
            Ok((texture, size)) => unsafe {
                self.program();
                ctx.active_texture(glow::TEXTURE0 + blur::UNIT);
                ctx.bind_texture(glow::TEXTURE_2D, Some(texture));
                ctx.active_texture(glow::TEXTURE0);
                let f = b.blur.reduce as f32;
                ctx.uniform_4_f32(self.be.u_box.as_ref(), b.dest.x as f32, b.dest.y as f32, size.0 as f32 * f, size.1 as f32 * f);
            },
            // SAFETY: as above.
            Err(e) => unsafe {
                blur.resume(ctx);
                self.program();
                self.be.error = Some(e);
            },
        }
    }

    fn begin(&mut self, target: (u32, u32), reads: bool, page: bool) {
        self.be.target = target;
        self.be.origin = self.origin;
        let ctx = self.gl.context();
        self.be.reads = false;
        self.be.error = None;
        if reads {
            if self.be.blur.is_none() {
                match Blur::new(ctx, self.gl.shader_header()) {
                    Ok(b) => self.be.blur = Some(b),
                    Err(e) => self.be.error = Some(e),
                }
            }
            if let Some(b) = self.be.blur.as_mut() {
                match b.begin(ctx, self.surface) {
                    Ok(()) => self.be.reads = true,
                    Err(e) => self.be.error = Some(e),
                }
            }
        } else if let Some(b) = self.be.blur.as_mut() {
            b.rest(ctx);
        }
        // (The texture the blur reads is one to magnify, too.)
        let own = page && !self.be.reads;
        let size = self.surface;
        if !own || self.be.page.as_ref().is_some_and(|p| p.size != size) {
            if let Some(old) = self.be.page.take() {
                old.delete(ctx);
            }
        }
        if own && self.be.page.is_none() {
            self.be.page = PageTarget::new(ctx, size);
            if self.be.page.is_none() {
                NO_PAGE_TARGET.store(true, std::sync::atomic::Ordering::Relaxed);
                super::log("no page target: the CPU draws zoomed pages");
            }
        }
        // SAFETY: the present thread owns the current context; the objects are this backend's.
        unsafe {
            if !self.be.reads {
                ctx.bind_framebuffer(glow::FRAMEBUFFER, self.be.page.as_ref().map(|p| p.fbo).or(self.gl.target_framebuffer()));
            }
            self.program();
            ctx.disable(glow::SCISSOR_TEST);
            ctx.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
            ctx.uniform_2_f32(self.be.u_target.as_ref(), self.surface.0 as f32, self.surface.1 as f32);
            ctx.uniform_2_f32(self.be.u_offset.as_ref(), self.origin.0 as f32, self.origin.1 as f32);
            ctx.active_texture(glow::TEXTURE0 + UNIT_ARRAY);
            ctx.bind_texture(glow::TEXTURE_2D_ARRAY, Some(self.be.array));
            if self.has_window {
                ctx.active_texture(glow::TEXTURE0 + UNIT_WINDOW);
                ctx.bind_texture(glow::TEXTURE_2D, Some(self.be.window));
            }
            ctx.active_texture(glow::TEXTURE0);
        }
    }

    fn magnify(&mut self, m: &crate::gui::magnify::Magnify) {
        let ctx = self.gl.context();
        let read = self.be.blur.as_ref().filter(|_| std::mem::take(&mut self.be.reads)).and_then(Blur::scene);
        let Some(texture) = read.or(self.be.page.as_ref().map(|p| p.texture)) else { return };
        let (a, r) = (m.area, |v: i32| v as f32);
        let mut data = vec![r(a.x), r(a.y), r(a.w), r(a.h)];
        data.extend([0.0; 8]);
        data.extend([1.0 / m.k, 0.0, 0.0, 0.0, r(a.x) + m.at.0, r(a.y) + m.at.1, r(a.x), r(a.y), r(a.x), r(a.y), r(a.right()), r(a.bottom())]);
        // SAFETY: the byte view covers the floats just written; the context is current.
        unsafe {
            let bytes = std::slice::from_raw_parts(data.as_ptr() as *const u8, data.len() * 4);
            ctx.bind_framebuffer(glow::FRAMEBUFFER, self.gl.target_framebuffer());
            ctx.active_texture(glow::TEXTURE0 + UNIT_PAGE);
            ctx.bind_texture(glow::TEXTURE_2D, Some(texture));
            ctx.active_texture(glow::TEXTURE0);
            ctx.disable(glow::BLEND);
            ctx.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes, glow::STREAM_DRAW);
            for i in 0..ATTRIBS {
                ctx.vertex_attrib_pointer_f32(i, 4, glow::FLOAT, false, (FLOATS_PER_INSTANCE * 4) as i32, (i * 16) as i32);
            }
            ctx.uniform_1_i32(self.be.u_mode.as_ref(), 6);
            ctx.draw_arrays_instanced(glow::TRIANGLE_STRIP, 0, 4, 1);
        }
        self.be.draws += 1;
    }

    fn draw(&mut self, b: &Batch) {
        if b.instances.is_empty() || (b.target == Target::Window && !self.has_window) || (matches!(b.target, Target::Backdrop(_)) && self.be.error.is_some()) {
            return;
        }
        let ctx = self.gl.context();
        let s = &mut self.be.scratch;
        s.clear();
        for i in b.instances {
            let c = if i.slot < 0 && b.target == Target::Array { rgba(i.color, b.blend) } else { [0.0; 4] };
            let fade = i.fade as f32 / 255.0;
            let x = i.xf.map_or([0.0; 12], |x| [x.inv[0], x.inv[1], x.inv[2], x.inv[3], x.inv[4], x.inv[5], x.base.0 as f32, x.base.1 as f32, x.origin.0 as f32, x.origin.1 as f32, x.cell.0 as f32, x.cell.1 as f32]);
            s.extend_from_slice(&[i.dest.x as f32, i.dest.y as f32, i.dest.w as f32, i.dest.h as f32, i.src.0 as f32, i.src.1 as f32, i.slot as f32, fade, c[0], c[1], c[2], c[3]]);
            s.extend_from_slice(&x);
        }
        // SAFETY: the byte view covers the floats just written.
        let bytes = unsafe { std::slice::from_raw_parts(s.as_ptr() as *const u8, s.len() * 4) };
        unsafe {
            match b.blend {
                Blend::Opaque => ctx.disable(glow::BLEND),
                Blend::Over => ctx.enable(glow::BLEND),
            }
            let mode = |i: &Instance| match (b.target, i.slot < 0, b.blend) {
                (Target::Window, _, _) => 3,
                (Target::Backdrop(_), _, _) => 5,
                (Target::Array, true, _) => 2,
                (Target::Array, false, Blend::Opaque) if i.xf.is_some() => 7,
                (Target::Array, false, _) if i.xf.is_some() => 4,
                (Target::Array, false, Blend::Opaque) => 1,
                (Target::Array, false, Blend::Over) => 0,
            };
            // A batch is one blend; solids and textures differ by mode, so
            // split runs of one mode (colours are usually few and grouped).
            ctx.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes, glow::STREAM_DRAW);
            let stride = (FLOATS_PER_INSTANCE * 4) as i32;
            let (mut start, n) = (0usize, b.instances.len());
            while start < n {
                let m = mode(&b.instances[start]);
                let mut end = start + 1;
                while end < n && mode(&b.instances[end]) == m {
                    end += 1;
                }
                ctx.uniform_1_i32(self.be.u_mode.as_ref(), m);
                for a in 0..ATTRIBS {
                    ctx.vertex_attrib_pointer_f32(a, 4, glow::FLOAT, false, stride, start as i32 * stride + (a * 16) as i32);
                }
                ctx.draw_arrays_instanced(glow::TRIANGLE_STRIP, 0, 4, (end - start) as i32);
                self.be.draws += 1;
                start = end;
            }
            self.be.binds += 1;
        }
    }

    fn end(&mut self) {
        let ctx = self.gl.context();
        if let Some(b) = self.be.blur.as_mut().filter(|_| self.be.reads) {
            b.end(ctx, self.gl.target_framebuffer(), self.origin, self.be.target);
        }
        unsafe {
            ctx.disable(glow::BLEND);
            ctx.active_texture(glow::TEXTURE0);
            ctx.bind_buffer(glow::ARRAY_BUFFER, None);
        }
    }
}
