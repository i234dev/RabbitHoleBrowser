//! OpenGL / OpenGL ES backend (`glow`). One GLSL source; the version
//! header is chosen at run time from the context that was created.

use glow::HasContext;

use super::backend::{Backend, DrawCounts, Quad, TextureId};
use super::plan::IRect;

/// What the backend needs from the window system.
pub trait SurfaceOps {
    /// The window changed size.
    fn resize(&mut self, width: u32, height: u32);
    /// Swap buffers.
    fn swap(&mut self) -> Result<(), String>;
    /// Make the context current again (it must be before GL objects are
    /// deleted). Fails when the context or surface is gone.
    fn make_current(&mut self) -> Result<(), String> {
        Ok(())
    }
    /// Make the context not current and destroy the window surface, so the
    /// native window can go away (Android) or the software surface can take
    /// it over. Safe to call twice.
    fn release(&mut self) {}
}

/// Offscreen contexts have nothing to swap.
/// (The field only keeps the context alive.)
#[allow(dead_code)]
pub struct NoSurface(pub Box<dyn std::any::Any>);

impl SurfaceOps for NoSurface {
    fn resize(&mut self, _: u32, _: u32) {}
    fn swap(&mut self) -> Result<(), String> {
        Ok(())
    }
}

const VERTEX: &str = r#"
uniform vec2 u_corner[4];
uniform vec2 u_target;
uniform vec4 u_src;      // shown part of the texture: x, y, w, h in texels
uniform vec2 u_texsize;
out vec2 v_uv;
void main() {
    int i = gl_VertexID;
    v_uv = (u_src.xy + vec2(float(i & 1), float(i >> 1)) * u_src.zw) / u_texsize;
    vec2 p = u_corner[i];
    gl_Position = vec4(p.x / u_target.x * 2.0 - 1.0, 1.0 - p.y / u_target.y * 2.0, 0.0, 1.0);
}
"#;

// Pixels are uploaded as RGBA bytes of the little-endian u32 ARGB values
// (so the texture's r channel holds blue); `.bgra` puts them right. The
// coordinate is clamped to the shown rectangle (u_clamp, normalized and
// half a texel inside it), which is CLAMP_TO_EDGE for a sub-rectangle of
// an atlas or of an array layer. The array program is the same source
// with ARRAY defined.
const FRAGMENT: &str = r#"
#ifdef GL_ES
precision highp sampler2D;
precision highp sampler2DArray;
#endif
#ifdef ARRAY
uniform sampler2DArray u_tex;
#else
uniform sampler2D u_tex;
#endif
uniform vec4 u_color;
uniform vec4 u_clamp;
uniform float u_layer;
uniform float u_opacity;
uniform int u_mode; // 0 premultiplied texture, 1 opaque texture, 2 solid colour
in vec2 v_uv;
out vec4 o_color;
void main() {
    vec4 c;
    if (u_mode == 2) {
        c = u_color;
    } else {
        vec2 uv = clamp(v_uv, u_clamp.xy, u_clamp.zw);
#ifdef ARRAY
        c = texture(u_tex, vec3(uv, u_layer)).bgra;
#else
        c = texture(u_tex, uv).bgra;
#endif
        if (u_mode == 1) c.a = 1.0;
    }
    o_color = c * u_opacity;
}
"#;

/// A linked program and its uniform locations.
struct Prog {
    program: glow::Program,
    u_corner: Option<glow::UniformLocation>,
    u_target: Option<glow::UniformLocation>,
    u_color: Option<glow::UniformLocation>,
    u_opacity: Option<glow::UniformLocation>,
    u_mode: Option<glow::UniformLocation>,
    u_src: Option<glow::UniformLocation>,
    u_texsize: Option<glow::UniformLocation>,
    u_clamp: Option<glow::UniformLocation>,
    u_layer: Option<glow::UniformLocation>,
}

unsafe fn build_program(gl: &glow::Context, header: &str, defines: &str) -> Result<Prog, String> {
    let program = gl.create_program()?;
    let mut shaders = Vec::new();
    for (kind, source) in [(glow::VERTEX_SHADER, VERTEX), (glow::FRAGMENT_SHADER, FRAGMENT)] {
        let shader = gl.create_shader(kind)?;
        gl.shader_source(shader, &format!("{header}{defines}{source}"));
        gl.compile_shader(shader);
        if !gl.get_shader_compile_status(shader) {
            let log = gl.get_shader_info_log(shader);
            return Err(format!("shader compile failed: {log}"));
        }
        gl.attach_shader(program, shader);
        shaders.push(shader);
    }
    gl.link_program(program);
    if !gl.get_program_link_status(program) {
        return Err(format!("shader link failed: {}", gl.get_program_info_log(program)));
    }
    for s in shaders {
        gl.detach_shader(program, s);
        gl.delete_shader(s);
    }
    let loc = |name: &str| gl.get_uniform_location(program, name);
    gl.use_program(Some(program));
    let u_tex = gl.get_uniform_location(program, "u_tex");
    gl.uniform_1_i32(u_tex.as_ref(), 0);
    let prog = Prog {
        program,
        u_corner: loc("u_corner"),
        u_target: loc("u_target"),
        u_color: loc("u_color"),
        u_opacity: loc("u_opacity"),
        u_mode: loc("u_mode"),
        u_src: loc("u_src"),
        u_texsize: loc("u_texsize"),
        u_clamp: loc("u_clamp"),
        u_layer: loc("u_layer"),
    };
    gl.uniform_2_f32(prog.u_texsize.as_ref(), 1.0, 1.0);
    Ok(prog)
}

struct Tex {
    raw: glow::Texture,
    /// `TEXTURE_2D` or `TEXTURE_2D_ARRAY`.
    target: u32,
    size: (u32, u32),
}

struct Offscreen {
    fbo: glow::Framebuffer,
    tex: glow::Texture,
    size: (u32, u32),
}

pub struct GlBackend {
    gl: glow::Context,
    surface: Box<dyn SurfaceOps>,
    header: &'static str,
    /// The 2D program, and the array program once an array exists.
    prog: Prog,
    array_prog: Option<Prog>,
    use_array_prog: bool,
    vao: glow::VertexArray,
    nearest: glow::Sampler,
    linear: glow::Sampler,
    smooth: Option<bool>,
    bound: Option<(u32, glow::Texture)>,
    counts: DrawCounts,
    pbo: bool,
    pbos: [Option<glow::Buffer>; 2],
    pbo_next: usize,
    textures: Vec<Option<Tex>>,
    free: Vec<u32>,
    max_texture: u32,
    max_layers: u32,
    target: (u32, u32),
    offset: (i32, i32),
    scissor: Option<IRect>,
    offscreen: Option<Offscreen>,
    offscreen_wanted: Option<(u32, u32)>,
    error_logged: bool,
    /// The context or surface is gone: do not touch GL any more.
    lost: bool,
    /// `GL_VERSION` / `GL_RENDERER`, for logs.
    pub description: String,
}

impl GlBackend {
    /// `offscreen`: render into a framebuffer object of that size instead
    /// of the window's default framebuffer.
    pub fn new(gl: glow::Context, surface: Box<dyn SurfaceOps>, offscreen: Option<(u32, u32)>) -> Result<GlBackend, String> {
        unsafe {
            let v = gl.version().clone();
            let header = if v.is_embedded {
                if v.major < 3 {
                    return Err(format!("OpenGL ES {}.{} is too old (3.0 needed)", v.major, v.minor));
                }
                "#version 300 es\nprecision highp float;\nprecision highp int;\n"
            } else if (v.major, v.minor) >= (4, 1) && cfg!(target_os = "macos") {
                "#version 410 core\n"
            } else if (v.major, v.minor) >= (3, 3) {
                "#version 330 core\n"
            } else {
                return Err(format!("OpenGL {}.{} is too old (3.3 needed)", v.major, v.minor));
            };
            let description = format!("{} / {}", gl.get_parameter_string(glow::VERSION), gl.get_parameter_string(glow::RENDERER));
            let prog = build_program(&gl, header, "")?;
            let vao = gl.create_vertex_array()?;
            let mk_sampler = |filter: u32| -> Result<glow::Sampler, String> {
                let sm = gl.create_sampler()?;
                gl.sampler_parameter_i32(sm, glow::TEXTURE_MIN_FILTER, filter as i32);
                gl.sampler_parameter_i32(sm, glow::TEXTURE_MAG_FILTER, filter as i32);
                gl.sampler_parameter_i32(sm, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
                gl.sampler_parameter_i32(sm, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
                Ok(sm)
            };
            let (nearest, linear) = (mk_sampler(glow::NEAREST)?, mk_sampler(glow::LINEAR)?);
            let max_texture = gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE).max(1) as u32;
            let gl_layers = gl.get_parameter_i32(glow::MAX_ARRAY_TEXTURE_LAYERS).max(0) as u32;
            Ok(GlBackend {
                gl,
                surface,
                header,
                prog,
                array_prog: None,
                use_array_prog: false,
                vao,
                nearest,
                linear,
                smooth: None,
                bound: None,
                counts: DrawCounts::default(),
                pbo: false,
                pbos: [None, None],
                pbo_next: 0,
                textures: Vec::new(),
                free: Vec::new(),
                max_texture,
                max_layers: gl_layers,
                target: (1, 1),
                offset: (0, 0),
                scissor: None,
                offscreen: None,
                offscreen_wanted: offscreen,
                error_logged: false,
                lost: false,
                description,
            })
        }
    }

    /// The window changed size.
    pub fn resize_surface(&mut self, width: u32, height: u32) {
        self.surface.resize(width, height);
    }

    fn tex(&self, id: TextureId) -> &Tex {
        self.textures[id as usize].as_ref().expect("live texture")
    }

    unsafe fn ensure_offscreen(&mut self, w: u32, h: u32) -> Result<(), String> {
        if self.offscreen_wanted.is_none() {
            return Ok(());
        }
        if self.offscreen.as_ref().is_some_and(|o| o.size == (w, h)) {
            return Ok(());
        }
        let gl = &self.gl;
        if let Some(o) = self.offscreen.take() {
            gl.delete_framebuffer(o.fbo);
            gl.delete_texture(o.tex);
        }
        let tex = gl.create_texture()?;
        gl.bind_texture(glow::TEXTURE_2D, Some(tex));
        gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, w as i32, h as i32, 0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(None));
        let fbo = gl.create_framebuffer()?;
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
        gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(tex), 0);
        let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
        if status != glow::FRAMEBUFFER_COMPLETE {
            return Err(format!("offscreen framebuffer incomplete (0x{status:x})"));
        }
        self.offscreen = Some(Offscreen { fbo, tex, size: (w, h) });
        self.bound = None;
        Ok(())
    }

    unsafe fn bind_target(&self) {
        let fbo = self.offscreen.as_ref().map(|o| o.fbo);
        self.gl.bind_framebuffer(glow::FRAMEBUFFER, fbo);
    }

    unsafe fn apply_scissor(&self) {
        match self.scissor {
            Some(r) => {
                let (x, y) = (r.x + self.offset.0, r.y + self.offset.1);
                self.gl.enable(glow::SCISSOR_TEST);
                self.gl.scissor(x, self.target.1 as i32 - (y + r.h), r.w.max(0), r.h.max(0));
            }
            None => self.gl.disable(glow::SCISSOR_TEST),
        }
    }

    /// The program for 2D (`false`) or array (`true`) textures, selected.
    unsafe fn select_prog(&mut self, array: bool) {
        self.use_array_prog = array;
        let p = self.cur();
        self.gl.use_program(Some(p.program));
        self.gl.uniform_2_f32(p.u_target.as_ref(), self.target.0 as f32, self.target.1 as f32);
    }

    fn cur(&self) -> &Prog {
        if self.use_array_prog {
            self.array_prog.as_ref().unwrap_or(&self.prog)
        } else {
            &self.prog
        }
    }

    unsafe fn draw_corners(&mut self, corners: &[[f32; 2]; 4]) {
        let mut flat = [0f32; 8];
        for (i, c) in corners.iter().enumerate() {
            flat[i * 2] = c[0] + self.offset.0 as f32;
            flat[i * 2 + 1] = c[1] + self.offset.1 as f32;
        }
        self.gl.uniform_2_f32_slice(self.cur().u_corner.as_ref(), &flat);
        self.gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
        self.counts.draws += 1;
    }

    /// Bind `id` to unit 0 unless it already is. `true` when a bind was
    /// issued.
    unsafe fn bind(&mut self, id: TextureId) -> bool {
        let t = self.tex(id);
        let key = (t.target, t.raw);
        if self.bound == Some(key) {
            return false;
        }
        self.gl.bind_texture(key.0, Some(key.1));
        self.bound = Some(key);
        true
    }

    /// Pixel buffer to stream `len` bytes through (orphaned each time).
    unsafe fn pbo_for(&mut self) -> Result<glow::Buffer, String> {
        let i = self.pbo_next;
        self.pbo_next = (i + 1) % self.pbos.len();
        if self.pbos[i].is_none() {
            self.pbos[i] = Some(self.gl.create_buffer()?);
        }
        Ok(self.pbos[i].expect("created"))
    }

    /// Replace a limit used by the harness tests: pretend the largest
    /// texture is at most `n` px.
    pub fn limit_texture_size(&mut self, n: u32) {
        self.max_texture = self.max_texture.min(n.max(1));
    }

    fn new_texture(&mut self, tex: Tex) -> TextureId {
        match self.free.pop() {
            Some(i) => {
                self.textures[i as usize] = Some(tex);
                i
            }
            None => {
                self.textures.push(Some(tex));
                (self.textures.len() - 1) as u32
            }
        }
    }
}

impl Backend for GlBackend {
    fn max_texture_size(&self) -> u32 {
        self.max_texture
    }

    fn max_array_layers(&self) -> u32 {
        self.max_layers
    }

    fn create_texture(&mut self, w: u32, h: u32) -> Result<TextureId, String> {
        if w == 0 || h == 0 || w > self.max_texture || h > self.max_texture {
            return Err(format!("texture {w}x{h} is outside 1..={}", self.max_texture));
        }
        unsafe {
            let gl = &self.gl;
            let raw = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(raw));
            // Filtering and wrapping come from the samplers.
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::NEAREST as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::NEAREST as i32);
            gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, w as i32, h as i32, 0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(None));
            self.bound = Some((glow::TEXTURE_2D, raw));
            Ok(self.new_texture(Tex { raw, target: glow::TEXTURE_2D, size: (w, h) }))
        }
    }

    fn create_array(&mut self, w: u32, h: u32, layers: u32) -> Result<TextureId, String> {
        if w == 0 || h == 0 || layers == 0 || w > self.max_texture || h > self.max_texture || layers > self.max_layers {
            return Err(format!("texture array {w}x{h}x{layers} is outside the limits ({} px, {} layers)", self.max_texture, self.max_layers));
        }
        unsafe {
            if self.array_prog.is_none() {
                self.array_prog = Some(build_program(&self.gl, self.header, "#define ARRAY 1\n")?);
            }
            let gl = &self.gl;
            let raw = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D_ARRAY, Some(raw));
            gl.tex_parameter_i32(glow::TEXTURE_2D_ARRAY, glow::TEXTURE_MIN_FILTER, glow::NEAREST as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D_ARRAY, glow::TEXTURE_MAG_FILTER, glow::NEAREST as i32);
            gl.tex_image_3d(glow::TEXTURE_2D_ARRAY, 0, glow::RGBA8 as i32, w as i32, h as i32, layers as i32, 0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(None));
            self.bound = Some((glow::TEXTURE_2D_ARRAY, raw));
            Ok(self.new_texture(Tex { raw, target: glow::TEXTURE_2D_ARRAY, size: (w, h) }))
        }
    }

    fn upload(&mut self, id: TextureId, layer: u32, x: u32, y: u32, w: u32, h: u32, pixels: &[u32], stride: usize) {
        if w == 0 || h == 0 {
            return;
        }
        let needed = (h as usize - 1) * stride + w as usize;
        assert!(stride >= w as usize && pixels.len() >= needed, "upload outside its rows");
        // SAFETY: `pixels` is a live slice; the byte view covers exactly its first `needed` u32s.
        let bytes = unsafe { std::slice::from_raw_parts(pixels.as_ptr() as *const u8, needed * 4) };
        unsafe {
            self.bind(id);
            let (target, raw) = self.bound.expect("bound");
            let _ = raw;
            let pbo = if self.pbo {
                match self.pbo_for() {
                    Ok(buf) => Some(buf),
                    Err(e) => {
                        super::log(&format!("pixel unpack buffer unavailable ({e}), using direct uploads"));
                        self.pbo = false;
                        None
                    }
                }
            } else {
                None
            };
            let gl = &self.gl;
            if let Some(buf) = pbo {
                gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, Some(buf));
                gl.buffer_data_u8_slice(glow::PIXEL_UNPACK_BUFFER, bytes, glow::STREAM_DRAW);
            }
            let data = if pbo.is_some() { glow::PixelUnpackData::BufferOffset(0) } else { glow::PixelUnpackData::Slice(Some(bytes)) };
            gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, stride as i32);
            if target == glow::TEXTURE_2D_ARRAY {
                gl.tex_sub_image_3d(target, 0, x as i32, y as i32, layer as i32, w as i32, h as i32, 1, glow::RGBA, glow::UNSIGNED_BYTE, data);
            } else {
                gl.tex_sub_image_2d(target, 0, x as i32, y as i32, w as i32, h as i32, glow::RGBA, glow::UNSIGNED_BYTE, data);
            }
            gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
            if pbo.is_some() {
                gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, None);
            }
        }
    }

    fn delete_texture(&mut self, id: TextureId) {
        if let Some(t) = self.textures.get_mut(id as usize).and_then(Option::take) {
            unsafe { self.gl.delete_texture(t.raw) };
            if self.bound.is_some_and(|(_, r)| r == t.raw) {
                self.bound = None;
            }
            self.free.push(id);
        }
    }

    fn begin_frame(&mut self, width: u32, height: u32, offset: (i32, i32), clear: [f32; 4]) {
        unsafe {
            if let Err(e) = self.ensure_offscreen(width, height) {
                eprintln!("rh_gpu {e}");
            }
            self.target = (width, height);
            self.offset = offset;
            self.scissor = None;
            self.use_array_prog = false;
            self.smooth = None;
            let gl = &self.gl;
            self.bind_target();
            gl.viewport(0, 0, width as i32, height as i32);
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::DEPTH_TEST);
            gl.clear_color(clear[0], clear[1], clear[2], clear[3]);
            gl.clear(glow::COLOR_BUFFER_BIT);
            gl.enable(glow::BLEND);
            gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
            gl.bind_vertex_array(Some(self.vao));
            gl.active_texture(glow::TEXTURE0);
            self.select_prog(false);
        }
    }

    fn set_scissor(&mut self, rect: Option<IRect>) {
        self.scissor = rect;
        unsafe { self.apply_scissor() };
    }

    fn fill(&mut self, rect: IRect, rgba: [f32; 4]) {
        let (x0, y0, x1, y1) = (rect.x as f32, rect.y as f32, rect.right() as f32, rect.bottom() as f32);
        unsafe {
            if self.use_array_prog {
                self.select_prog(false);
            }
            let p = self.cur();
            let gl = &self.gl;
            gl.uniform_1_i32(p.u_mode.as_ref(), 2);
            gl.uniform_4_f32(p.u_color.as_ref(), rgba[0], rgba[1], rgba[2], rgba[3]);
            gl.uniform_1_f32(p.u_opacity.as_ref(), 1.0);
            self.draw_corners(&[[x0, y0], [x1, y0], [x0, y1], [x1, y1]]);
        }
    }

    fn draw(&mut self, q: &Quad) {
        unsafe {
            let (target, size) = {
                let t = self.tex(q.texture);
                (t.target, t.size)
            };
            let array = target == glow::TEXTURE_2D_ARRAY;
            if array != self.use_array_prog {
                self.select_prog(array);
            }
            if self.bind(q.texture) {
                self.counts.binds += 1;
            }
            if self.smooth != Some(q.smooth) {
                self.gl.bind_sampler(0, Some(if q.smooth { self.linear } else { self.nearest }));
                self.smooth = Some(q.smooth);
            }
            let src = q.src.unwrap_or(IRect::new(0, 0, size.0 as i32, size.1 as i32));
            let (tw, th) = (size.0 as f32, size.1 as f32);
            let p = self.cur();
            let gl = &self.gl;
            gl.uniform_1_i32(p.u_mode.as_ref(), q.opaque as i32);
            gl.uniform_1_f32(p.u_opacity.as_ref(), q.opacity);
            gl.uniform_4_f32(p.u_src.as_ref(), src.x as f32, src.y as f32, src.w as f32, src.h as f32);
            gl.uniform_2_f32(p.u_texsize.as_ref(), tw, th);
            gl.uniform_4_f32(p.u_clamp.as_ref(), (src.x as f32 + 0.5) / tw, (src.y as f32 + 0.5) / th, (src.right() as f32 - 0.5) / tw, (src.bottom() as f32 - 0.5) / th);
            if array {
                gl.uniform_1_f32(p.u_layer.as_ref(), q.layer as f32);
            }
            self.draw_corners(&q.corners);
        }
    }

    fn read_pixels(&mut self, rect: IRect) -> Vec<u32> {
        let (w, h) = (rect.w.max(0) as usize, rect.h.max(0) as usize);
        let mut raw = vec![0u8; w * h * 4];
        unsafe {
            self.bind_target();
            self.gl.pixel_store_i32(glow::PACK_ALIGNMENT, 4);
            let y = self.target.1 as i32 - (rect.y + rect.h);
            self.gl.read_pixels(rect.x, y, rect.w, rect.h, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut raw)));
        }
        let mut out = vec![0u32; w * h];
        for row in 0..h {
            // GL returns the bottom row first.
            let src = &raw[(h - 1 - row) * w * 4..(h - row) * w * 4];
            for (dst, px) in out[row * w..(row + 1) * w].iter_mut().zip(src.chunks_exact(4)) {
                *dst = (px[3] as u32) << 24 | (px[0] as u32) << 16 | (px[1] as u32) << 8 | px[2] as u32;
            }
        }
        out
    }

    fn finish(&mut self) {
        unsafe { self.gl.finish() };
    }

    fn present(&mut self) -> Result<(), String> {
        // Debug hook (`RH_GPU_FAIL` / `debug.rabbithole.gpu_fail`).
        match super::fail_kind() {
            Some(super::FailKind::Swap) => return Err("forced swap failure".to_string()),
            Some(super::FailKind::Ctx) => {
                self.lost = true;
                self.surface.release();
                return Err("forced context loss (GL error 0x507)".to_string());
            }
            _ => {}
        }
        unsafe {
            for _ in 0..8 {
                let e = self.gl.get_error();
                if e == glow::NO_ERROR {
                    break;
                }
                // OUT_OF_MEMORY and CONTEXT_LOST end the presenter; other
                // errors are logged once.
                if e == glow::OUT_OF_MEMORY || e == 0x507 {
                    self.lost = true;
                    return Err(format!("GL error 0x{e:x}"));
                }
                if !self.error_logged {
                    self.error_logged = true;
                    eprintln!("rh_gpu GL error 0x{e:x} (further errors not logged)");
                }
            }
        }
        if self.offscreen.is_some() {
            return Ok(());
        }
        self.surface.swap()
    }

    fn take_counts(&mut self) -> DrawCounts {
        std::mem::take(&mut self.counts)
    }

    fn set_pbo_uploads(&mut self, on: bool) {
        self.pbo = on;
    }

    fn pbo_uploads_enabled(&self) -> bool {
        self.pbo
    }
}

impl Drop for GlBackend {
    /// GL objects are deleted with the context current; then the context is
    /// made not current and the window surface destroyed, before the native
    /// window can go away. A lost context is not touched.
    fn drop(&mut self) {
        if !self.lost && self.surface.make_current().is_ok() {
            unsafe {
                for t in self.textures.drain(..).flatten() {
                    self.gl.delete_texture(t.raw);
                }
                if let Some(o) = self.offscreen.take() {
                    self.gl.delete_framebuffer(o.fbo);
                    self.gl.delete_texture(o.tex);
                }
                self.gl.delete_vertex_array(self.vao);
                self.gl.delete_program(self.prog.program);
                if let Some(p) = self.array_prog.take() {
                    self.gl.delete_program(p.program);
                }
                self.gl.delete_sampler(self.nearest);
                self.gl.delete_sampler(self.linear);
                for b in self.pbos.iter_mut().filter_map(Option::take) {
                    self.gl.delete_buffer(b);
                }
            }
        }
        self.surface.release();
    }
}
