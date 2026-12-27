//! OpenGL ES 3 / OpenGL backend (`glow`). It draws into whatever
//! framebuffer is bound and knows nothing about windows: the context and
//! the surface belong to the caller (`egl.rs` on Android).
//!
//! Pixels are the rasterizer's `0x00RRGGBB` `u32`s uploaded as RGBA bytes
//! (little endian: R holds blue). The fragment shader reads `.bgra`, so no
//! CPU channel swap is needed. Blending is premultiplied source-over.

use glow::HasContext;

use super::backend::{Backend, DrawCounts, IRect, Quad, TextureId};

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

// The coordinate is clamped half a texel inside the shown rectangle
// (CLAMP_TO_EDGE for a sub-rectangle of a bigger texture).
const FRAGMENT: &str = r#"
#ifdef GL_ES
precision highp sampler2D;
#endif
uniform sampler2D u_tex;
uniform vec4 u_color;
uniform vec4 u_clamp;
uniform float u_opacity;
uniform int u_mode; // 0 premultiplied texture, 1 opaque texture, 2 solid colour
in vec2 v_uv;
out vec4 o_color;
void main() {
    vec4 c;
    if (u_mode == 2) {
        c = u_color;
    } else {
        c = texture(u_tex, clamp(v_uv, u_clamp.xy, u_clamp.zw)).bgra;
        if (u_mode == 1) c.a = 1.0;
    }
    o_color = c * u_opacity;
}
"#;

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
}

unsafe fn build_program(gl: &glow::Context, header: &str) -> Result<Prog, String> {
    let program = gl.create_program()?;
    let mut shaders = Vec::new();
    for (kind, source) in [(glow::VERTEX_SHADER, VERTEX), (glow::FRAGMENT_SHADER, FRAGMENT)] {
        let shader = gl.create_shader(kind)?;
        gl.shader_source(shader, &format!("{header}{source}"));
        gl.compile_shader(shader);
        if !gl.get_shader_compile_status(shader) {
            return Err(format!("shader compile failed: {}", gl.get_shader_info_log(shader)));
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
    gl.uniform_1_i32(gl.get_uniform_location(program, "u_tex").as_ref(), 0);
    Ok(Prog {
        program,
        u_corner: loc("u_corner"),
        u_target: loc("u_target"),
        u_color: loc("u_color"),
        u_opacity: loc("u_opacity"),
        u_mode: loc("u_mode"),
        u_src: loc("u_src"),
        u_texsize: loc("u_texsize"),
        u_clamp: loc("u_clamp"),
    })
}

struct Tex {
    raw: glow::Texture,
    size: (u32, u32),
}

pub struct GlBackend {
    gl: glow::Context,
    prog: Prog,
    vao: glow::VertexArray,
    nearest: glow::Sampler,
    linear: glow::Sampler,
    smooth: Option<bool>,
    blend: Option<bool>,
    bound: Option<glow::Texture>,
    counts: DrawCounts,
    textures: Vec<Option<Tex>>,
    free: Vec<u32>,
    max_texture: u32,
    target: (u32, u32),
    scissor: Option<IRect>,
    error_logged: bool,
    /// Where frames are drawn: a framebuffer object (offscreen harness), or the window's.
    target_fbo: Option<glow::Framebuffer>,
    /// `GL_VERSION` / `GL_RENDERER`, for logs.
    pub description: String,
    /// The `#version` header the shaders were built with.
    header: &'static str,
}

impl GlBackend {
    /// `gl` must belong to the context that is current on this thread. All
    /// later calls are made on that thread with that context current. The
    /// GL objects are not deleted on drop: destroying the context frees
    /// them (a lost context cannot be touched).
    pub fn new(gl: glow::Context) -> Result<GlBackend, String> {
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
            let prog = build_program(&gl, header)?;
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
            Ok(GlBackend {
                gl,
                prog,
                vao,
                nearest,
                linear,
                smooth: None,
                blend: None,
                bound: None,
                counts: DrawCounts::default(),
                textures: Vec::new(),
                free: Vec::new(),
                max_texture,
                target: (1, 1),
                scissor: None,
                error_logged: false,
                target_fbo: None,
                description,
                header,
            })
        }
    }

    /// The GL context (for code that draws beside this backend; it must
    /// leave the state this backend assumes: texture unit 0 active and bound
    /// as it was, `UNPACK_ROW_LENGTH` 0).
    pub fn context(&self) -> &glow::Context {
        &self.gl
    }

    /// Draw the next frames into `fbo` instead of the window's framebuffer.
    pub fn set_target_framebuffer(&mut self, fbo: Option<glow::Framebuffer>) {
        self.target_fbo = fbo;
    }

    /// Where frames go (see [`GlBackend::set_target_framebuffer`]).
    pub fn target_framebuffer(&self) -> Option<glow::Framebuffer> {
        self.target_fbo
    }

    /// Somebody else has bound textures in this context.
    pub fn textures_moved(&mut self) {
        self.bound = None;
    }

    /// No GL call has failed so far, as far as [`Backend::check_error`] was asked.
    #[cfg(test)]
    pub fn clean(&self) -> bool {
        !self.error_logged
    }

    pub fn shader_header(&self) -> &'static str {
        self.header
    }

    /// The GL texture behind `id`.
    pub fn raw_texture(&self, id: TextureId) -> glow::Texture {
        self.tex(id).raw
    }

    fn tex(&self, id: TextureId) -> &Tex {
        self.textures[id as usize].as_ref().expect("live texture")
    }

    unsafe fn apply_scissor(&self) {
        match self.scissor {
            Some(r) => {
                self.gl.enable(glow::SCISSOR_TEST);
                // GL's origin is the bottom-left corner.
                self.gl.scissor(r.x, self.target.1 as i32 - (r.y + r.h), r.w.max(0), r.h.max(0));
            }
            None => self.gl.disable(glow::SCISSOR_TEST),
        }
    }

    unsafe fn set_blend(&mut self, on: bool) {
        if self.blend != Some(on) {
            if on {
                self.gl.enable(glow::BLEND);
            } else {
                self.gl.disable(glow::BLEND);
            }
            self.blend = Some(on);
        }
    }

    unsafe fn draw_corners(&mut self, corners: &[[f32; 2]; 4]) {
        let mut flat = [0f32; 8];
        for (i, c) in corners.iter().enumerate() {
            flat[i * 2] = c[0];
            flat[i * 2 + 1] = c[1];
        }
        self.gl.uniform_2_f32_slice(self.prog.u_corner.as_ref(), &flat);
        self.gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
        self.counts.draws += 1;
    }
}

impl Backend for GlBackend {
    fn max_texture_size(&self) -> u32 {
        self.max_texture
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
            self.bound = Some(raw);
            let tex = Tex { raw, size: (w, h) };
            Ok(match self.free.pop() {
                Some(i) => {
                    self.textures[i as usize] = Some(tex);
                    i
                }
                None => {
                    self.textures.push(Some(tex));
                    (self.textures.len() - 1) as u32
                }
            })
        }
    }

    fn upload(&mut self, id: TextureId, x: u32, y: u32, w: u32, h: u32, pixels: &[u32], stride: usize) {
        if w == 0 || h == 0 {
            return;
        }
        let needed = (h as usize - 1) * stride + w as usize;
        assert!(stride >= w as usize && pixels.len() >= needed, "upload outside its rows");
        // SAFETY: `pixels` is a live slice; the byte view covers exactly its first `needed` u32s.
        let bytes = unsafe { std::slice::from_raw_parts(pixels.as_ptr() as *const u8, needed * 4) };
        let raw = self.tex(id).raw;
        unsafe {
            let gl = &self.gl;
            if self.bound != Some(raw) {
                gl.bind_texture(glow::TEXTURE_2D, Some(raw));
                self.bound = Some(raw);
            }
            gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, stride as i32);
            gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, x as i32, y as i32, w as i32, h as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(bytes)));
            gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
        }
    }

    fn delete_texture(&mut self, id: TextureId) {
        if let Some(t) = self.textures.get_mut(id as usize).and_then(Option::take) {
            unsafe { self.gl.delete_texture(t.raw) };
            if self.bound == Some(t.raw) {
                self.bound = None;
            }
            self.free.push(id);
        }
    }

    fn begin_frame(&mut self, width: u32, height: u32, clear: [f32; 4]) {
        unsafe {
            self.target = (width, height);
            self.scissor = None;
            self.smooth = None;
            self.blend = None;
            let gl = &self.gl;
            gl.bind_framebuffer(glow::FRAMEBUFFER, self.target_fbo);
            gl.viewport(0, 0, width as i32, height as i32);
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::DEPTH_TEST);
            gl.clear_color(clear[0], clear[1], clear[2], clear[3]);
            gl.clear(glow::COLOR_BUFFER_BIT);
            gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
            gl.bind_vertex_array(Some(self.vao));
            gl.active_texture(glow::TEXTURE0);
            gl.use_program(Some(self.prog.program));
            gl.uniform_2_f32(self.prog.u_target.as_ref(), width as f32, height as f32);
        }
    }

    fn set_scissor(&mut self, rect: Option<IRect>) {
        self.scissor = rect;
        unsafe { self.apply_scissor() };
    }

    fn fill(&mut self, rect: IRect, rgba: [f32; 4]) {
        unsafe {
            self.set_blend(rgba[3] < 1.0);
            let p = &self.prog;
            self.gl.uniform_1_i32(p.u_mode.as_ref(), 2);
            self.gl.uniform_4_f32(p.u_color.as_ref(), rgba[0], rgba[1], rgba[2], rgba[3]);
            self.gl.uniform_1_f32(p.u_opacity.as_ref(), 1.0);
            self.draw_corners(&rect.corners());
        }
    }

    fn draw(&mut self, q: &Quad) {
        unsafe {
            let (raw, size) = {
                let t = self.tex(q.texture);
                (t.raw, t.size)
            };
            if self.bound != Some(raw) {
                self.gl.bind_texture(glow::TEXTURE_2D, Some(raw));
                self.bound = Some(raw);
                self.counts.binds += 1;
            }
            if self.smooth != Some(q.smooth) {
                self.gl.bind_sampler(0, Some(if q.smooth { self.linear } else { self.nearest }));
                self.smooth = Some(q.smooth);
            }
            // An opaque, fully opaque-opacity quad overwrites: no blending.
            self.set_blend(!(q.opaque && q.opacity >= 1.0));
            let src = q.src.unwrap_or(IRect::new(0, 0, size.0 as i32, size.1 as i32));
            let (tw, th) = (size.0 as f32, size.1 as f32);
            let p = &self.prog;
            let gl = &self.gl;
            gl.uniform_1_i32(p.u_mode.as_ref(), q.opaque as i32);
            gl.uniform_1_f32(p.u_opacity.as_ref(), q.opacity);
            gl.uniform_4_f32(p.u_src.as_ref(), src.x as f32, src.y as f32, src.w as f32, src.h as f32);
            gl.uniform_2_f32(p.u_texsize.as_ref(), tw, th);
            gl.uniform_4_f32(p.u_clamp.as_ref(), (src.x as f32 + 0.5) / tw, (src.y as f32 + 0.5) / th, (src.right() as f32 - 0.5) / tw, (src.bottom() as f32 - 0.5) / th);
            self.draw_corners(&q.corners);
        }
    }

    fn check_error(&mut self) -> Result<(), String> {
        unsafe {
            for _ in 0..8 {
                let e = self.gl.get_error();
                if e == glow::NO_ERROR {
                    return Ok(());
                }
                // OUT_OF_MEMORY and CONTEXT_LOST end the presenter; other
                // errors are logged once.
                if e == glow::OUT_OF_MEMORY || e == 0x507 {
                    return Err(format!("GL error 0x{e:x}"));
                }
                if !self.error_logged {
                    self.error_logged = true;
                    super::log(&format!("GL error 0x{e:x} (further errors not logged)"));
                }
            }
        }
        Ok(())
    }

    fn take_counts(&mut self) -> DrawCounts {
        std::mem::take(&mut self.counts)
    }
}
