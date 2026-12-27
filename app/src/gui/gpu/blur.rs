//! What lies below a box with a live `backdrop-filter`, blurred by the GPU: the scene is drawn
//! into a texture, the part below the box is reduced by halves, blurred along its rows and its
//! columns, and the scene draws the result, enlarged, where the box shows it. Nothing of it is
//! read back or uploaded, so its cost does not grow with what moves below.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use glow::HasContext;
use rabbithole_engine::layout::paint::{ColorChange, MAX_BLUR_COLORS, MAX_BLUR_WEIGHTS};

use super::scene::PlanBackdrop;

/// The driver could not do it: such boxes are left to the CPU for this session.
static FAILED: AtomicBool = AtomicBool::new(false);

/// Are live boxes blurred by the GPU? (`RH_GPU_BLUR=0`, `debug.rabbithole.gpu_blur` = 0: no.)
pub fn enabled() -> bool {
    static ASKED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| super::policy::resolve(std::env::var("RH_GPU_BLUR").ok().as_deref(), super::policy::android_property("debug.rabbithole.gpu_blur").as_deref(), true))
        && !FAILED.load(Ordering::Relaxed)
}

/// The first time a context of this session draws scenes: see [`super::blur_check`].
pub fn try_out(array: &mut super::array_backend::ArrayBackend, gl: &mut super::gl::GlBackend) {
    static TRIED: AtomicBool = AtomicBool::new(false);
    if !enabled() || TRIED.swap(true, Ordering::Relaxed) { return; }
    if let Err(e) = super::blur_check::check(array, gl) { failed(&e); }
}

// Tests: what the driver gets wrong (1: the weights, 2: it cannot make a surface).
#[cfg(test)]
rabbithole_tls::thread_local! { pub static BROKEN: std::cell::Cell<u8> = const { std::cell::Cell::new(0) }; }

const VERTEX: &str = r#"
void main() {
    vec2 p = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
    gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}
"#;

// The reduced copies hold their top row first. The scene's texture is a picture of the window:
// its rows go up.
const FRAGMENT: &str = r#"
#ifdef GL_ES
precision highp sampler2D;
#endif
uniform sampler2D u_from;
uniform int u_pass;   // 0 from the scene, 1 from a copy, 2 along the rows, 3 along the columns, 4 the scene as it is
uniform vec4 u_box;   // of the scene: x, y from the top, the width and the height it is read in
uniform vec2 u_size;  // of what is read
uniform float u_step; // pixels read to one written: 1 or 2
uniform float u_k[34];
uniform int u_n;
uniform vec3 u_m[16]; // for each change of color: three rows and what is added
uniform int u_colors;
out vec4 o_color;
int mirrored(int i, int n) {
    int m = 2 * n;
    int r = i - m * int(floor(float(i) / float(m)));
    return r < n ? r : m - 1 - r;
}
void main() {
    ivec2 at = ivec2(gl_FragCoord.xy);
    if (u_pass == 4) { o_color = vec4(texelFetch(u_from, at, 0).rgb, 1.0); return; }
    vec3 c = vec3(0.0);
    if (u_pass < 2) {
        vec2 p = min((vec2(at) + 0.5) * u_step, u_box.zw - 0.5);
        if (u_pass == 0) { p += u_box.xy; p.y = u_size.y - p.y; }
        c = textureLod(u_from, p / u_size, 0.0).rgb;
    } else {
        ivec2 way = u_pass == 2 ? ivec2(1, 0) : ivec2(0, 1);
        ivec2 n = ivec2(u_size);
        c = texelFetch(u_from, at, 0).rgb * u_k[0];
        for (int i = 1; i < u_n; i++) {
            ivec2 a = at - way * i, b = at + way * i;
            a = ivec2(mirrored(a.x, n.x), mirrored(a.y, n.y));
            b = ivec2(mirrored(b.x, n.x), mirrored(b.y, n.y));
            c += (texelFetch(u_from, a, 0).rgb + texelFetch(u_from, b, 0).rgb) * u_k[i];
        }
    }
    for (int i = 0; i < u_colors; i++) {
        c = clamp(vec3(dot(u_m[i * 4], c), dot(u_m[i * 4 + 1], c), dot(u_m[i * 4 + 2], c)) + u_m[i * 4 + 3], 0.0, 1.0);
    }
    o_color = vec4(c, 1.0);
}
"#;

/// A texture that can be drawn into.
struct Surface {
    texture: glow::Texture,
    fbo: glow::Framebuffer,
    size: (u32, u32),
}

impl Surface {
    /// SAFETY of all of this file: the caller's context is current on this thread, and every
    /// object is one of that context.
    unsafe fn new(gl: &glow::Context, size: (u32, u32), format: u32) -> Result<Surface, String> {
        let (kind, wrap) = if format == glow::RGB10_A2 { (glow::UNSIGNED_INT_2_10_10_10_REV, glow::MIRRORED_REPEAT) } else { (glow::UNSIGNED_BYTE, glow::CLAMP_TO_EDGE) };
        #[cfg(test)]
        if BROKEN.get() == 2 && format == glow::RGB10_A2 { return Err("a surface the test refuses".into()); }
        let texture = gl.create_texture()?;
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        for (name, value) in [(glow::TEXTURE_MIN_FILTER, glow::LINEAR), (glow::TEXTURE_MAG_FILTER, glow::LINEAR), (glow::TEXTURE_WRAP_S, wrap), (glow::TEXTURE_WRAP_T, wrap)] {
            gl.tex_parameter_i32(glow::TEXTURE_2D, name, value as i32);
        }
        gl.tex_image_2d(glow::TEXTURE_2D, 0, format as i32, size.0 as i32, size.1 as i32, 0, glow::RGBA, kind, glow::PixelUnpackData::Slice(None));
        let fbo = gl.create_framebuffer()?;
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
        gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(texture), 0);
        let made = Surface { texture, fbo, size };
        let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
        if status != glow::FRAMEBUFFER_COMPLETE {
            made.delete(gl);
            return Err(format!("a {}x{} surface cannot be drawn into (0x{status:x})", size.0, size.1));
        }
        Ok(made)
    }

    unsafe fn delete(&self, gl: &glow::Context) {
        gl.delete_framebuffer(self.fbo);
        gl.delete_texture(self.texture);
    }
}

/// The copies of one box, the biggest first; the last two are of one size.
#[derive(Default)]
struct Copies(Vec<Surface>);

struct Uniforms {
    pass: Option<glow::UniformLocation>,
    of: Option<glow::UniformLocation>,
    size: Option<glow::UniformLocation>,
    step: Option<glow::UniformLocation>,
    k: Option<glow::UniformLocation>,
    n: Option<glow::UniformLocation>,
    m: Option<glow::UniformLocation>,
    colors: Option<glow::UniformLocation>,
}

pub struct Blur {
    program: glow::Program,
    vao: glow::VertexArray,
    at: Uniforms,
    scene: Option<Surface>,
    boxes: Vec<Copies>,
    used: Instant,
}

/// Texture unit of what a pass reads (0 stays the compositor's).
pub const UNIT: u32 = 5;

impl Blur {
    pub fn new(gl: &glow::Context, header: &str) -> Result<Blur, String> {
        // SAFETY: see `Surface::new`.
        unsafe {
            let program = gl.create_program()?;
            for (kind, source) in [(glow::VERTEX_SHADER, VERTEX), (glow::FRAGMENT_SHADER, FRAGMENT)] {
                let sh = gl.create_shader(kind)?;
                gl.shader_source(sh, &format!("{header}{source}"));
                gl.compile_shader(sh);
                if !gl.get_shader_compile_status(sh) {
                    return Err(format!("blur shader compile failed: {}", gl.get_shader_info_log(sh)));
                }
                gl.attach_shader(program, sh);
                gl.delete_shader(sh);
            }
            gl.link_program(program);
            if !gl.get_program_link_status(program) {
                return Err(format!("blur shader link failed: {}", gl.get_program_info_log(program)));
            }
            gl.use_program(Some(program));
            gl.uniform_1_i32(gl.get_uniform_location(program, "u_from").as_ref(), UNIT as i32);
            let loc = |name: &str| gl.get_uniform_location(program, name);
            let at = Uniforms { pass: loc("u_pass"), of: loc("u_box"), size: loc("u_size"), step: loc("u_step"), k: loc("u_k"), n: loc("u_n"), m: loc("u_m"), colors: loc("u_colors") };
            Ok(Blur { program, vao: gl.create_vertex_array()?, at, scene: None, boxes: Vec::new(), used: Instant::now() })
        }
    }

    /// The scene is drawn into a texture of `size` from here on.
    pub fn begin(&mut self, gl: &glow::Context, size: (u32, u32)) -> Result<(), String> {
        self.used = Instant::now();
        // SAFETY: see `Surface::new`.
        unsafe {
            gl.active_texture(glow::TEXTURE0 + UNIT);
            if self.scene.as_ref().is_none_or(|s| s.size != size) {
                if let Some(old) = self.scene.take() { old.delete(gl); }
                self.scene = Some(Surface::new(gl, size, glow::RGBA8)?);
            }
            gl.active_texture(glow::TEXTURE0);
            gl.bind_framebuffer(glow::FRAMEBUFFER, self.scene.as_ref().map(|s| s.fbo));
            gl.clear_color(0.0, 0.0, 0.0, 1.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
        }
        Ok(())
    }

    /// The texture the scene is drawn into.
    pub fn scene(&self) -> Option<glow::Texture> {
        self.scene.as_ref().map(|s| s.texture)
    }

    unsafe fn pass(&self, gl: &glow::Context, pass: i32, from: &Surface, to: &Surface, step: f32) {
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(to.fbo));
        gl.viewport(0, 0, to.size.0 as i32, to.size.1 as i32);
        gl.bind_texture(glow::TEXTURE_2D, Some(from.texture));
        gl.uniform_1_i32(self.at.pass.as_ref(), pass);
        gl.uniform_1_f32(self.at.step.as_ref(), step);
        gl.uniform_2_f32(self.at.size.as_ref(), from.size.0 as f32, from.size.1 as f32);
        if pass > 0 { gl.uniform_4_f32(self.at.of.as_ref(), 0.0, 0.0, from.size.0 as f32, from.size.1 as f32); }
        gl.draw_arrays(glow::TRIANGLES, 0, 3);
    }

    unsafe fn colors(&self, gl: &glow::Context, changes: &[ColorChange]) {
        let mut m = [0f32; MAX_BLUR_COLORS * 12];
        let n = changes.len().min(MAX_BLUR_COLORS);
        for (to, c) in m.chunks_exact_mut(12).zip(changes) {
            to[..9].copy_from_slice(&c[..9]);
            to[9..].fill(c[9]);
        }
        gl.uniform_1_i32(self.at.colors.as_ref(), n as i32);
        if n > 0 { gl.uniform_3_f32_slice(self.at.m.as_ref(), &m); }
    }

    /// Blur what the scene shows below box `i`, for a canvas whose corner is at `origin` of the
    /// surface. Gives the texture and its size; the scene is drawn into again after it. The caller
    /// sets its own program, vertex array and blending again.
    pub fn blur(&mut self, gl: &glow::Context, i: usize, b: &PlanBackdrop, origin: (i32, i32)) -> Result<(glow::Texture, (u32, u32)), String> {
        let half = |s: (u32, u32)| (s.0.div_ceil(2), s.1.div_ceil(2));
        let (w, h) = (b.dest.w.max(1) as u32, b.dest.h.max(1) as u32);
        let mut sizes = vec![if b.blur.reduce > 1 { half((w, h)) } else { (w, h) }];
        for _ in 2..=b.blur.reduce.trailing_zeros() { sizes.push(half(sizes[sizes.len() - 1])); }
        sizes.push(sizes[sizes.len() - 1]);
        if self.boxes.len() <= i { self.boxes.resize_with(i + 1, Copies::default); }
        // SAFETY: see `Surface::new`.
        unsafe {
            gl.active_texture(glow::TEXTURE0 + UNIT);
            if !self.boxes[i].0.iter().map(|s| s.size).eq(sizes.iter().copied()) {
                self.boxes[i].0.drain(..).for_each(|s| s.delete(gl));
                // (Two more bits than a screen has: what is enlarged shows no steps.)
                for size in sizes { let s = Surface::new(gl, size, glow::RGB10_A2)?; self.boxes[i].0.push(s); }
            }
            let copies = &self.boxes[i].0;
            let scene = self.scene.as_ref().ok_or("no scene to blur")?;
            gl.disable(glow::BLEND);
            gl.use_program(Some(self.program));
            gl.bind_vertex_array(Some(self.vao));
            let last = copies.len() - 2;
            for (n, to) in copies[..=last].iter().enumerate() {
                self.colors(gl, if n == last { &b.blur.before } else { &[] });
                if n == 0 {
                    gl.uniform_4_f32(self.at.of.as_ref(), (b.dest.x + origin.0) as f32, (b.dest.y + origin.1) as f32, w as f32, h as f32);
                    self.pass(gl, 0, scene, to, if b.blur.reduce > 1 { 2.0 } else { 1.0 });
                } else {
                    self.pass(gl, 1, &copies[n - 1], to, 2.0);
                }
            }
            let mut k = [0f32; MAX_BLUR_WEIGHTS];
            k.iter_mut().zip(&b.blur.weights).for_each(|(to, w)| *to = *w);
            #[cfg(test)]
            if BROKEN.get() == 1 { k.iter_mut().for_each(|w| *w *= 0.8); }
            gl.uniform_1_f32_slice(self.at.k.as_ref(), &k);
            gl.uniform_1_i32(self.at.n.as_ref(), b.blur.weights.len().min(MAX_BLUR_WEIGHTS) as i32);
            self.colors(gl, &[]);
            self.pass(gl, 2, &copies[last], &copies[last + 1], 1.0);
            self.colors(gl, &b.blur.after);
            self.pass(gl, 3, &copies[last + 1], &copies[last], 1.0);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(scene.fbo));
            gl.viewport(0, 0, scene.size.0 as i32, scene.size.1 as i32);
            Ok((copies[last].texture, copies[last].size))
        }
    }

    /// A blur failed half way: the scene is drawn into again.
    pub fn resume(&self, gl: &glow::Context) {
        let Some(scene) = &self.scene else { return };
        // SAFETY: see `Surface::new`.
        unsafe {
            gl.active_texture(glow::TEXTURE0);
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(scene.fbo));
            gl.viewport(0, 0, scene.size.0 as i32, scene.size.1 as i32);
        }
    }

    /// Show the scene in `target`: the canvas of `size` at `origin` of the surface.
    pub fn end(&mut self, gl: &glow::Context, target: Option<glow::Framebuffer>, origin: (i32, i32), size: (u32, u32)) {
        let Some(scene) = &self.scene else { return };
        // SAFETY: see `Surface::new`.
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, target);
            gl.viewport(origin.0, scene.size.1 as i32 - origin.1 - size.1 as i32, size.0 as i32, size.1 as i32);
            gl.disable(glow::BLEND);
            gl.use_program(Some(self.program));
            gl.bind_vertex_array(Some(self.vao));
            gl.active_texture(glow::TEXTURE0 + UNIT);
            gl.bind_texture(glow::TEXTURE_2D, Some(scene.texture));
            gl.uniform_1_i32(self.at.pass.as_ref(), 4);
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            gl.active_texture(glow::TEXTURE0);
            gl.viewport(0, 0, scene.size.0 as i32, scene.size.1 as i32);
        }
    }

    /// Give the textures back when no box was shown for a while.
    pub fn rest(&mut self, gl: &glow::Context) {
        if self.scene.is_none() || self.used.elapsed() < Duration::from_secs(3) { return; }
        // SAFETY: see `Surface::new`.
        unsafe {
            if let Some(s) = self.scene.take() { s.delete(gl); }
            for c in self.boxes.drain(..) { c.0.iter().for_each(|s| s.delete(gl)); }
        }
    }
}

/// Leave the boxes to the CPU from here on.
pub fn failed(why: &str) {
    if !FAILED.swap(true, Ordering::Relaxed) { super::log(&format!("live boxes go to the CPU: {why}")); }
}
