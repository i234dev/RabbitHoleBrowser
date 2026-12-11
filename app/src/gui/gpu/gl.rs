//! OpenGL / OpenGL ES backend (`glow`). One GLSL source; the version
//! header is chosen at run time from the context that was created.

use glow::HasContext;

use super::backend::{Backend, Quad, TextureId};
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
out vec2 v_uv;
void main() {
    int i = gl_VertexID;
    v_uv = vec2(float(i & 1), float(i >> 1));
    vec2 p = u_corner[i];
    gl_Position = vec4(p.x / u_target.x * 2.0 - 1.0, 1.0 - p.y / u_target.y * 2.0, 0.0, 1.0);
}
"#;

// Pixels are uploaded as RGBA bytes of the little-endian u32 ARGB values
// (so the texture's r channel holds blue); `.bgra` puts them right.
const FRAGMENT: &str = r#"
uniform sampler2D u_tex;
uniform vec4 u_color;
uniform float u_opacity;
uniform int u_mode; // 0 premultiplied texture, 1 opaque texture, 2 solid colour
in vec2 v_uv;
out vec4 o_color;
void main() {
    vec4 c;
    if (u_mode == 2) {
        c = u_color;
    } else {
        c = texture(u_tex, v_uv).bgra;
        if (u_mode == 1) c.a = 1.0;
    }
    o_color = c * u_opacity;
}
"#;

struct Tex {
    raw: glow::Texture,
    smooth: bool,
}

struct Offscreen {
    fbo: glow::Framebuffer,
    tex: glow::Texture,
    size: (u32, u32),
}

pub struct GlBackend {
    gl: glow::Context,
    surface: Box<dyn SurfaceOps>,
    program: glow::Program,
    vao: glow::VertexArray,
    u_corner: Option<glow::UniformLocation>,
    u_target: Option<glow::UniformLocation>,
    u_color: Option<glow::UniformLocation>,
    u_opacity: Option<glow::UniformLocation>,
    u_mode: Option<glow::UniformLocation>,
    textures: Vec<Option<Tex>>,
    free: Vec<u32>,
    max_texture: u32,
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
            let program = gl.create_program()?;
            let mut shaders = Vec::new();
            for (kind, source) in [(glow::VERTEX_SHADER, VERTEX), (glow::FRAGMENT_SHADER, FRAGMENT)] {
                let shader = gl.create_shader(kind)?;
                gl.shader_source(shader, &format!("{header}{source}"));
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
            let vao = gl.create_vertex_array()?;
            let loc = |name: &str| gl.get_uniform_location(program, name);
            let (u_corner, u_target, u_color, u_opacity, u_mode) = (loc("u_corner"), loc("u_target"), loc("u_color"), loc("u_opacity"), loc("u_mode"));
            gl.use_program(Some(program));
            let u_tex = gl.get_uniform_location(program, "u_tex");
            gl.uniform_1_i32(u_tex.as_ref(), 0);
            let max_texture = gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE).max(1) as u32;
            Ok(GlBackend {
                gl,
                surface,
                program,
                vao,
                u_corner,
                u_target,
                u_color,
                u_opacity,
                u_mode,
                textures: Vec::new(),
                free: Vec::new(),
                max_texture,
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

    unsafe fn draw_corners(&self, corners: &[[f32; 2]; 4]) {
        let mut flat = [0f32; 8];
        for (i, c) in corners.iter().enumerate() {
            flat[i * 2] = c[0] + self.offset.0 as f32;
            flat[i * 2 + 1] = c[1] + self.offset.1 as f32;
        }
        self.gl.uniform_2_f32_slice(self.u_corner.as_ref(), &flat);
        self.gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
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
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::NEAREST as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::NEAREST as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
            gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, w as i32, h as i32, 0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(None));
            let tex = Tex { raw, smooth: false };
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
        assert!(stride >= w as usize && pixels.len() >= (h as usize - 1) * stride + w as usize, "upload outside its rows");
        let bytes = unsafe { std::slice::from_raw_parts(pixels.as_ptr() as *const u8, pixels.len() * 4) };
        unsafe {
            let gl = &self.gl;
            gl.bind_texture(glow::TEXTURE_2D, Some(self.tex(id).raw));
            gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, stride as i32);
            gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, x as i32, y as i32, w as i32, h as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(bytes)));
            gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
        }
    }

    fn delete_texture(&mut self, id: TextureId) {
        if let Some(t) = self.textures.get_mut(id as usize).and_then(Option::take) {
            unsafe { self.gl.delete_texture(t.raw) };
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
            let gl = &self.gl;
            self.bind_target();
            gl.viewport(0, 0, width as i32, height as i32);
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::DEPTH_TEST);
            gl.clear_color(clear[0], clear[1], clear[2], clear[3]);
            gl.clear(glow::COLOR_BUFFER_BIT);
            gl.enable(glow::BLEND);
            gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
            gl.use_program(Some(self.program));
            gl.bind_vertex_array(Some(self.vao));
            gl.uniform_2_f32(self.u_target.as_ref(), width as f32, height as f32);
            gl.active_texture(glow::TEXTURE0);
        }
    }

    fn set_scissor(&mut self, rect: Option<IRect>) {
        self.scissor = rect;
        unsafe { self.apply_scissor() };
    }

    fn fill(&mut self, rect: IRect, rgba: [f32; 4]) {
        let (x0, y0, x1, y1) = (rect.x as f32, rect.y as f32, rect.right() as f32, rect.bottom() as f32);
        unsafe {
            let gl = &self.gl;
            gl.uniform_1_i32(self.u_mode.as_ref(), 2);
            gl.uniform_4_f32(self.u_color.as_ref(), rgba[0], rgba[1], rgba[2], rgba[3]);
            gl.uniform_1_f32(self.u_opacity.as_ref(), 1.0);
            self.draw_corners(&[[x0, y0], [x1, y0], [x0, y1], [x1, y1]]);
        }
    }

    fn draw(&mut self, q: &Quad) {
        unsafe {
            let smooth = q.smooth;
            let tex = self.textures[q.texture as usize].as_mut().expect("live texture");
            let gl = &self.gl;
            gl.bind_texture(glow::TEXTURE_2D, Some(tex.raw));
            if tex.smooth != smooth {
                let f = if smooth { glow::LINEAR } else { glow::NEAREST } as i32;
                gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, f);
                gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, f);
                tex.smooth = smooth;
            }
            gl.uniform_1_i32(self.u_mode.as_ref(), q.opaque as i32);
            gl.uniform_1_f32(self.u_opacity.as_ref(), q.opacity);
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
                self.gl.delete_program(self.program);
            }
        }
        self.surface.release();
    }
}
