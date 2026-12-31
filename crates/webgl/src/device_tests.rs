//! A remote context against a fake device that records what it is given: the
//! same answers as the software path to the same commands, and uploads that
//! decode to the software path's texels.
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use super::*;
use crate::device::{Device, DeviceResult, DrawCall, Image, Lost, Pixels, Resource};
use crate::format::{self, Format, Layout};
use crate::gl::*;

#[derive(Debug, Default)]
struct Seen {
    draws: usize,
    blits: usize,
    copies: usize,
    clears: usize,
    reads: usize,
    uploads: usize,
    released: Vec<Resource>,
    mipmaps: usize,
    /// Draws refused by the one intended difference (`gles_feedback_draw_rule`).
    refused_in_feedback: usize,
    /// Draws made while transform feedback was capturing.
    captures: usize,
    /// Says it wants no upload bytes.
    no_data: bool,
    no_float_linear: bool,
    /// `Feedback::written` as the last draw saw it.
    written_at_draw: [usize; 4],
    drawing_buffers: usize,
    /// The last upload.
    pixels: Option<Pixels>,
    /// Transform feedback results, as the software context holds them.
    feedback: BTreeMap<u32, Vec<u8>>,
    /// Device calls still to succeed.
    fail_after: Option<usize>,
}

#[derive(Debug, Default, Clone)]
pub(crate) struct Fake(Arc<Mutex<Seen>>);

impl Fake {
    /// A device like those of phones that cannot filter or blend 32-bit floats.
    pub(crate) fn without_float_extras() -> Self {
        let fake = Self::default();
        fake.seen().no_float_linear = true;
        fake
    }
    fn seen(&self) -> std::sync::MutexGuard<'_, Seen> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    fn step(&self, count: impl FnOnce(&mut Seen)) -> DeviceResult {
        let mut s = self.seen();
        if let Some(n) = s.fail_after.as_mut() {
            if *n == 0 {
                return Err(Lost::Reset);
            }
            *n -= 1;
        }
        count(&mut s);
        Ok(())
    }
}

fn level_of(cx: &Context, at: Image) -> &texture::Level {
    cx.textures[&at.texture].level(at.face as usize, at.level).expect("the level is allocated")
}
/// An upload is tightly packed, in a pair GLES takes for the level.
fn check_pixels(fmt: &Format, data: &Pixels, texels: usize) {
    if data.bytes.is_empty() {
        return;
    }
    assert_eq!(data.bytes.len(), texels * format::pixel_bytes(data.format, data.ty), "{fmt:?} {:#x} {:#x}", data.format, data.ty);
    let (internal, store, ty) = device::storage(fmt);
    let unsized_ = device::unsized_format(fmt.internal);
    let valid = (data.format, data.ty) == (store, ty) || (!unsized_ && format::resolve(internal, data.format, data.ty, true).is_ok());
    assert!(valid, "{fmt:?} {:#x} {:#x}", data.format, data.ty);
}

impl Device for Fake {
    fn float_linear(&self) -> bool {
        !self.seen().no_float_linear
    }
    fn float_blend(&self) -> bool {
        !self.seen().no_float_linear
    }
    fn wants_data(&self) -> bool {
        !self.seen().no_data
    }
    fn drawing_buffer(&mut self, _: &Context) -> DeviceResult {
        self.step(|s| s.drawing_buffers += 1)
    }
    fn tex_level(&mut self, cx: &Context, at: Image, data: Option<Pixels>) -> DeviceResult {
        let l = level_of(cx, at);
        assert!(l.texels.is_empty());
        if let Some(data) = &data {
            check_pixels(&l.fmt, data, (l.w * l.h * l.d) as usize);
        }
        self.step(|s| {
            s.uploads += 1;
            s.pixels = data;
        })
    }
    fn tex_storage(&mut self, cx: &Context, texture: u32) -> DeviceResult {
        assert!(cx.textures[&texture].immutable_levels > 0);
        self.step(|s| s.uploads += 1)
    }
    fn tex_region(&mut self, cx: &Context, at: Image, offset: [u32; 3], size: [u32; 3], data: Pixels) -> DeviceResult {
        let l = level_of(cx, at);
        assert!(offset[0] + size[0] <= l.w && offset[1] + size[1] <= l.h && offset[2] + size[2] <= l.d);
        check_pixels(&l.fmt, &data, (size[0] * size[1] * size[2]) as usize);
        self.step(|s| {
            s.uploads += 1;
            s.pixels = Some(data);
        })
    }
    fn tex_copy(&mut self, cx: &Context, at: Image, offset: [u32; 3], source: [i32; 4]) -> DeviceResult {
        let l = level_of(cx, at);
        assert_eq!(cx.framebuffer_status(cx.read_framebuffer), FRAMEBUFFER_COMPLETE);
        assert!(offset[0] as i64 + source[2] as i64 <= l.w as i64 && offset[1] as i64 + source[3] as i64 <= l.h as i64 && offset[2] < l.d);
        self.step(|s| s.copies += 1)
    }
    fn mipmap(&mut self, cx: &Context, texture: u32) -> DeviceResult {
        assert!(cx.textures.contains_key(&texture));
        self.step(|s| s.mipmaps += 1)
    }
    fn renderbuffer(&mut self, cx: &Context, id: u32) -> DeviceResult {
        assert!(cx.renderbuffers.contains_key(&id));
        self.step(|_| {})
    }
    fn buffer(&mut self, cx: &Context, id: u32, range: std::ops::Range<usize>, _: bool) -> DeviceResult {
        assert!(range.end <= cx.buffers[&id].bytes.len());
        self.step(|_| {})
    }
    fn clear(&mut self, cx: &Context, _: u32) -> DeviceResult {
        assert_eq!(cx.framebuffer_status(cx.draw_framebuffer), FRAMEBUFFER_COMPLETE);
        self.step(|s| s.clears += 1)
    }
    fn clear_color(&mut self, cx: &Context, index: usize, _: [f64; 4], _: u8) -> DeviceResult {
        assert_eq!(cx.framebuffer_status(cx.draw_framebuffer), FRAMEBUFFER_COMPLETE);
        assert!(index < framebuffer::MAX_COLOR_ATTACHMENTS);
        self.step(|s| s.clears += 1)
    }
    fn draw(&mut self, cx: &Context, call: &DrawCall) -> DeviceResult {
        assert_eq!(cx.framebuffer_status(cx.draw_framebuffer), FRAMEBUFFER_COMPLETE);
        assert!(cx.programs[&cx.current_program].executable.is_some());
        if let Some((kind, offset)) = call.index {
            let size = match kind {
                UNSIGNED_BYTE => 1,
                UNSIGNED_SHORT => 2,
                _ => 4,
            };
            assert!(offset + call.count as usize * size <= cx.buffers[&cx.element_buffer].bytes.len());
        }
        let feedback = &cx.feedbacks[&cx.current_feedback];
        let (written, capturing) = (feedback.written, feedback.active && !feedback.paused);
        self.step(|s| {
            s.draws += 1;
            s.captures += usize::from(capturing);
            s.written_at_draw = written;
        })
    }
    fn blit(&mut self, cx: &Context, _: [i32; 4], _: [i32; 4], mask: u32, _: u32) -> DeviceResult {
        assert!(mask != 0);
        assert_eq!(cx.framebuffer_status(cx.draw_framebuffer), FRAMEBUFFER_COMPLETE);
        assert_eq!(cx.framebuffer_status(cx.read_framebuffer), FRAMEBUFFER_COMPLETE);
        self.step(|s| s.blits += 1)
    }
    fn read(&mut self, cx: &Context, rect: [i32; 4], wide: bool) -> DeviceResult<Vec<u8>> {
        assert_eq!(cx.framebuffer_status(cx.read_framebuffer), FRAMEBUFFER_COMPLETE);
        self.step(|s| s.reads += 1)?;
        Ok(vec![0; rect[2] as usize * rect[3] as usize * if wide { 16 } else { 4 }])
    }
    fn picture(&mut self, cx: &Context) -> DeviceResult<Vec<u8>> {
        self.step(|s| s.reads += 1)?;
        let (w, h) = cx.dimensions();
        Ok(vec![0; w as usize * h as usize * 4])
    }
    fn feedback(&mut self, cx: &Context, buffer: u32, range: std::ops::Range<usize>) -> DeviceResult<Vec<u8>> {
        assert!(range.end <= cx.buffers[&buffer].bytes.len());
        self.step(|_| {})?;
        Ok(self.seen().feedback[&buffer][range].to_vec())
    }
    fn samples_passed(&mut self) -> DeviceResult<u64> {
        self.step(|_| {})?;
        Ok(1)
    }
    fn release(&mut self, resource: Resource) -> DeviceResult {
        self.step(|s| s.released.push(resource))
    }
    fn sweep(&mut self, _: &Context) {}
}

// ---------------------------------------------------------------- differential

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
    fn pick<T: Copy>(&mut self, of: &[T]) -> T {
        of[self.below(of.len())]
    }
    /// Mostly one of the first `good` entries, sometimes any.
    fn lean<T: Copy>(&mut self, of: &[T], good: usize) -> T {
        if self.chance(85) {
            of[self.below(good)]
        } else {
            self.pick(of)
        }
    }
    fn small(&mut self) -> i32 {
        self.lean(&[0, 1, 2, 3, 4, 8, 16, -1, -5, 5000, i32::MAX, i32::MIN], 7)
    }
    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next() as u8).collect()
    }
}

const TARGETS: [u32; 5] = [TEXTURE_2D, TEXTURE_CUBE_MAP, TEXTURE_3D, TEXTURE_2D_ARRAY, 7];
const IMAGE_TARGETS: [u32; 7] = [TEXTURE_2D, 0x8515, 0x8516, 0x851A, TEXTURE_3D, TEXTURE_2D_ARRAY, TEXTURE_CUBE_MAP];
const BUFFER_TARGETS: [u32; 9] = [ARRAY_BUFFER, ELEMENT_ARRAY_BUFFER, 0x8F36, 0x8F37, 0x8A11, 0x8C8E, 0x88EB, 0x88EC, 3];
const FB_TARGETS: [u32; 4] = [FRAMEBUFFER, DRAW_FRAMEBUFFER, READ_FRAMEBUFFER, 5];
const ATTACHMENTS: [u32; 9] = [COLOR_ATTACHMENT0, DEPTH_ATTACHMENT, STENCIL_ATTACHMENT, DEPTH_STENCIL_ATTACHMENT, 0x8CE1, 0x8CE2, 0x8CE3, 0x8CE4, 9];
/// (internal, format, type) of uploads; the first eight are WebGL 1 too.
const UPLOADS: [(u32, u32, u32); 22] = [
    (RGBA, RGBA, UNSIGNED_BYTE),
    (RGB, RGB, UNSIGNED_BYTE),
    (RGBA, RGBA, UNSIGNED_SHORT_4_4_4_4),
    (RGB, RGB, UNSIGNED_SHORT_5_6_5),
    (LUMINANCE, LUMINANCE, UNSIGNED_BYTE),
    (ALPHA, ALPHA, UNSIGNED_BYTE),
    (RGBA, RGBA, FLOAT),
    (RGBA, RGBA, HALF_FLOAT_OES),
    (RGBA8, RGBA, UNSIGNED_BYTE),
    (SRGB8_ALPHA8, RGBA, UNSIGNED_BYTE),
    (RGB565, RGB, UNSIGNED_BYTE),
    (RGBA16F, RGBA, HALF_FLOAT),
    (RGBA32F, RGBA, FLOAT),
    (R11F_G11F_B10F, RGB, FLOAT),
    (RGBA8UI, RGBA_INTEGER, UNSIGNED_BYTE),
    (RGBA32I, RGBA_INTEGER, INT),
    (R8, RED, UNSIGNED_BYTE),
    (DEPTH_COMPONENT16, DEPTH_COMPONENT, UNSIGNED_SHORT),
    (DEPTH24_STENCIL8, DEPTH_STENCIL, UNSIGNED_INT_24_8),
    (RGB10_A2, RGBA, UNSIGNED_INT_2_10_10_10_REV),
    (RGBA8_SNORM, RGBA, BYTE),
    (7, RGBA, UNSIGNED_BYTE),
];
const STORAGE: [u32; 16] = [RGBA8, RGB8, RGBA4, RGB565, RGB5_A1, DEPTH_COMPONENT16, STENCIL_INDEX8, DEPTH_STENCIL, DEPTH24_STENCIL8, DEPTH_COMPONENT24, RGBA8UI, RGBA32I, RGBA16F, SRGB8_ALPHA8, R8, 7];

const SHADERS: [(&str, &str); 7] = [
    (
        "attribute vec2 a; attribute vec4 b; uniform mat2 m; varying vec4 v; void main(){ v=b; gl_Position=vec4(m*a+a,0.0,1.0); gl_PointSize=2.0; }",
        "precision mediump float; varying vec4 v; uniform vec4 u; uniform sampler2D s; void main(){ gl_FragColor=v+u+texture2D(s,v.xy); }",
    ),
    (
        "attribute vec2 a; void main(){ gl_Position=vec4(a,0.0,1.0); }",
        "precision mediump float; uniform samplerCube c; uniform int n; void main(){ gl_FragColor=textureCube(c,vec3(float(n),0.0,1.0)); }",
    ),
    (
        "#version 300 es\nlayout(location=0) in vec2 a; in vec4 b; out vec4 v; void main(){ v=b+a.xyxy; gl_Position=vec4(a,0.0,1.0); gl_PointSize=1.0; }",
        "#version 300 es\nprecision mediump float; in vec4 v; uniform U { vec4 k; vec4 l; }; out vec4 o; void main(){ o=v+k+l; }",
    ),
    (
        "#version 300 es\nin vec2 a; in ivec2 i; flat out ivec2 q; void main(){ q=i; gl_Position=vec4(a,0.0,1.0); }",
        "#version 300 es\nprecision highp int; flat in ivec2 q; out ivec4 o; void main(){ o=ivec4(q,0,1); }",
    ),
    (
        "#version 300 es\nin vec2 a; void main(){ gl_Position=vec4(a,0.0,1.0); }",
        "#version 300 es\nprecision highp int; uniform uvec4 w; out uvec4 o; void main(){ o=w; }",
    ),
    (
        "#version 300 es\nin vec2 a; void main(){ gl_Position=vec4(a,0.0,1.0); }",
        "#version 300 es\nprecision mediump float; precision mediump sampler3D; uniform sampler3D t; layout(location=0) out vec4 o0; layout(location=1) out vec4 o1; void main(){ o0=texture(t,vec3(0.5)); o1=o0; }",
    ),
    ("broken", "void main(){"),
];

/// The two contexts and what the generator knows of the objects in them.
struct Pair {
    soft: Context,
    remote: Context,
    fake: Fake,
    rng: Rng,
    seed: u64,
    step: usize,
    webgl2: bool,
    shaders: Vec<u32>,
    programs: Vec<u32>,
    buffers: Vec<u32>,
    textures: Vec<u32>,
    renderbuffers: Vec<u32>,
    framebuffers: Vec<u32>,
    vaos: Vec<u32>,
    samplers: Vec<u32>,
    feedbacks: Vec<u32>,
    locations: Vec<i32>,
    last: String,
}

/// An existing object most of the time.
fn some(rng: &mut Rng, ids: &[u32]) -> u32 {
    if ids.is_empty() || rng.chance(6) {
        rng.pick(&[0, 1, 2, 999])
    } else {
        // The newest are the likeliest to still be alive.
        let n = ids.len().min(if rng.chance(75) { 4 } else { ids.len() });
        ids[ids.len() - 1 - rng.below(n)]
    }
}

impl Pair {
    fn new(seed: u64, mut rng: Rng) -> Self {
        let webgl2 = rng.chance(65);
        let (w, h) = rng.pick(&[(8, 8), (8, 8), (8, 4), (4, 4), (1, 1), (0, 3)]);
        let fake = Fake::default();
        let mut soft = if webgl2 { Context::new_webgl2(w, h) } else { Context::new(w, h) }.unwrap();
        let mut remote = Context::new_remote(w, h, webgl2, Box::new(fake.clone())).unwrap();
        for e in ["OES_texture_float", "OES_texture_half_float", "OES_texture_float_linear", "WEBGL_draw_buffers", "ANGLE_instanced_arrays", "OES_element_index_uint", "EXT_color_buffer_float", "EXT_blend_minmax", "WEBGL_depth_texture", "WEBGL_color_buffer_float", "EXT_color_buffer_half_float", "OES_vertex_array_object"] {
            if rng.chance(70) {
                soft.enable_extension(e);
                remote.enable_extension(e);
            }
        }
        Pair { soft, remote, fake, rng, seed, step: 0, webgl2, shaders: Vec::new(), programs: Vec::new(), buffers: Vec::new(), textures: Vec::new(), renderbuffers: Vec::new(), framebuffers: Vec::new(), vaos: vec![0], samplers: Vec::new(), feedbacks: vec![0], locations: vec![-1, 999], last: String::new() }
    }
    /// The same command on both: the answers must be the same.
    fn both<T: std::fmt::Debug>(&mut self, what: &str, f: impl Fn(&mut Context) -> T) -> T {
        let soft = f(&mut self.soft);
        self.mirror_feedback();
        let remote = f(&mut self.remote);
        let (a, b) = (format!("{soft:?}"), format!("{remote:?}"));
        assert_eq!(a, b, "seed {} step {} webgl2 {} {what}; before: {}", self.seed, self.step, self.webgl2, self.last);
        self.last = format!("{what} -> {a:.80}");
        soft
    }

    /// generateMipmap, but for the float images of WebGL 1: software takes them
    /// and a device does not, which
    /// `mipmaps_check_the_base_format_before_defining_levels` checks.
    fn mipmap(&mut self, target: u32) {
        let base = self.soft.bound_texture(target).ok().and_then(|(id, _)| {
            let t = self.soft.textures.get(&id)?;
            Some(t.level(0, t.base_level)?.fmt)
        });
        if self.webgl2 || !base.is_some_and(|f| f.float && f.filterable) {
            let _ = self.both("mipmap", |c| c.generate_mipmap(target));
        }
    }

    fn make_program(&mut self) {
        let choice = if self.webgl2 { self.rng.below(SHADERS.len()) } else { self.rng.lean(&[0, 1, 6, 2], 2) };
        let (vs, fs) = SHADERS[choice];
        let p = self.both("program", |c| c.create_program());
        for (kind, source) in [(VERTEX_SHADER, vs), (FRAGMENT_SHADER, fs)] {
            let Ok(s) = self.both("shader", |c| c.create_shader(kind)) else { return };
            self.shaders.push(s);
            let _ = self.both("source", |c| c.shader_source(s, source));
            let _ = self.both("compile", |c| c.compile_shader(s));
            drop(self.both("status", |c| (c.shader_compile_status(s), c.shader_info_log(s).map(str::to_string))));
            let _ = self.both("attach", |c| c.attach_shader(p, s));
        }
        if self.webgl2 && choice == 2 && self.rng.chance(45) {
            let (names, mode): (&[&str], u32) = self.rng.pick::<(&[&str], u32)>(&[(&["v"], 0x8C8C), (&["v", "gl_Position"], 0x8C8D), (&["gl_Position", "v"], 0x8C8C), (&["zz"], 0x8C8C)]);
            let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
            let _ = self.both("varyings", |c| c.transform_feedback_varyings(p, names.clone(), mode));
        }
        let _ = self.both("link", |c| c.link_program(p));
        drop(self.both("linked", |c| (c.program_link_status(p), c.program_info_log(p).map(str::to_string))));
        self.programs.push(p);
        let _ = self.both("use", |c| c.use_program(p));
        for name in ["m", "u", "s", "c", "n", "w", "t", "k"] {
            if let Ok(Some(at)) = self.both("location", |c| c.get_uniform_location(p, name)) {
                self.locations.push(at);
            }
        }
    }
    fn buffer_bytes(&mut self) -> Vec<u8> {
        let n = self.rng.pick(&[0usize, 8, 24, 48, 64, 96, 192, 256]);
        match self.rng.below(3) {
            // Small indices, some of them restarts.
            0 => (0..n).map(|_| if self.rng.chance(8) { 0xFF } else { self.rng.below(6) as u8 }).collect(),
            1 => (0..n / 2).flat_map(|_| if self.rng.chance(8) { [0xFF, 0xFF] } else { [self.rng.below(5) as u8, 0] }).collect(),
            _ => (0..n / 4).flat_map(|_| (self.rng.below(5) as f32 * 0.5 - 1.0).to_le_bytes()).collect(),
        }
    }
    fn make_arrays(&mut self) {
        let b = self.both("buffer", |c| c.create_buffer());
        self.buffers.push(b);
        let _ = self.both("bind", |c| c.bind_buffer(ARRAY_BUFFER, b));
        let data = self.buffer_bytes();
        let _ = self.both("data", |c| c.buffer_data(ARRAY_BUFFER, &data));
        for index in 0..self.rng.below(3) as u32 {
            let size = self.rng.lean(&[2u32, 4, 1, 3, 5], 2);
            let kind = self.rng.lean(&[FLOAT, UNSIGNED_BYTE, SHORT, INT], 1);
            if kind == INT {
                let _ = self.both("ipointer", |c| c.vertex_attrib_i_pointer(index, size, kind, 0, 0));
            } else {
                let _ = self.both("pointer", |c| c.vertex_attrib_pointer(index, size, kind, false, 0, 0));
            }
            let _ = self.both("enable", |c| c.enable_vertex_attrib_array(index, true));
        }
        if self.rng.chance(50) {
            let e = self.both("buffer", |c| c.create_buffer());
            self.buffers.push(e);
            let _ = self.both("bind", |c| c.bind_buffer(ELEMENT_ARRAY_BUFFER, e));
            let data = self.buffer_bytes();
            let _ = self.both("data", |c| c.buffer_data(ELEMENT_ARRAY_BUFFER, &data));
        }
        // Somewhere for uniform blocks and transform feedback to go.
        if self.webgl2 && self.rng.chance(40) {
            let target = self.rng.pick(&[0x8A11, 0x8C8E]);
            for index in 0..self.rng.below(3) as u32 {
                let u = self.both("buffer", |c| c.create_buffer());
                self.buffers.push(u);
                let _ = self.both("base", |c| c.bind_buffer_range(target, index, u, 0, 0));
                let len = self.rng.pick(&[16usize, 32, 256, 1024]);
                let _ = self.both("size", |c| c.buffer_data_size(target, len));
            }
        }
    }
    fn unpack(&mut self) -> Unpack {
        let mut u = Unpack { alignment: self.rng.pick(&[1, 4, 2, 8]), flip_y: self.rng.chance(20), premultiply: self.rng.chance(20), ..Unpack::default() };
        if self.rng.chance(8) {
            u.row_length = self.rng.pick(&[4, 9, 17]);
            u.skip_pixels = self.rng.below(2) as u32;
            u.skip_rows = self.rng.below(2) as u32;
        }
        u
    }
    fn image(&mut self, target: u32, level: i32, size: i32) {
        let which = if self.webgl2 { self.rng.below(UPLOADS.len()) } else { self.rng.lean(&[0, 1, 2, 3, 4, 5, 6, 7, 8], 8) };
        let (internal, format, ty) = UPLOADS[which];
        let depth: i32 = if matches!(target, TEXTURE_3D | TEXTURE_2D_ARRAY) { self.rng.lean(&[1, 2, 4, 0], 2) } else { 1 };
        let data = self.rng.chance(60).then(|| self.rng.bytes((size.clamp(0, 16) * size.clamp(0, 16) * depth) as usize * 16));
        let unpack = self.unpack();
        let _ = self.both("texImage", |c| c.tex_image(target, level, internal, size, size, depth, 0, format, ty, data.as_deref(), &unpack));
    }
    fn make_texture(&mut self) {
        let target = self.rng.lean(&[TEXTURE_2D, TEXTURE_CUBE_MAP, TEXTURE_3D, TEXTURE_2D_ARRAY], if self.webgl2 { 4 } else { 2 });
        let t = self.both("texture", |c| c.create_texture());
        self.textures.push(t);
        let _ = self.both("bindTexture", |c| c.bind_texture(target, t));
        let size = self.rng.lean(&[4, 8, 2, 1, 3], 2);
        if self.webgl2 && self.rng.chance(30) {
            let internal = self.rng.lean(&[RGBA8, RGBA8UI, DEPTH_COMPONENT16, RGB565, RGBA16F, DEPTH24_STENCIL8, 7], 3);
            let levels = self.rng.lean(&[1, 2, 3, 0, 9], 3);
            let _ = self.both("texStorage", |c| c.tex_storage(target, levels, internal, size, size, 2));
        } else {
            let faces = if target == TEXTURE_CUBE_MAP { vec![0x8515, 0x8516, 0x8517, 0x8518, 0x8519, 0x851A] } else { vec![target] };
            let which = if self.webgl2 { self.rng.lean(&[0, 8, 3, 14, 17, 11], 2) } else { self.rng.lean(&[0, 3], 1) };
            let (internal, format, ty) = UPLOADS[which];
            for face in faces {
                let data = self.rng.chance(50).then(|| self.rng.bytes(8 * 8 * 4 * 16));
                let depth = if matches!(face, TEXTURE_3D | TEXTURE_2D_ARRAY) { 2 } else { 1 };
                let _ = self.both("texImage", |c| c.tex_image(face, 0, internal, size, size, depth, 0, format, ty, data.as_deref(), &Unpack::default()));
            }
        }
        if self.rng.chance(70) {
            for pname in [TEXTURE_MIN_FILTER, TEXTURE_MAG_FILTER] {
                let _ = self.both("filter", |c| c.tex_parameter_i(target, pname, NEAREST as i32));
            }
        }
        if self.rng.chance(30) {
            self.mipmap(target);
        }
    }
    fn make_framebuffer(&mut self) {
        let f = self.both("framebuffer", |c| c.create_framebuffer());
        self.framebuffers.push(f);
        let target = self.rng.lean(&[FRAMEBUFFER, DRAW_FRAMEBUFFER, READ_FRAMEBUFFER], if self.webgl2 { 3 } else { 1 });
        let _ = self.both("bindFramebuffer", |c| c.bind_framebuffer(target, f));
        let size = self.rng.lean(&[4u32, 8, 0, 2], 2);
        let attachments: &[u32] = match self.rng.below(5) {
            0 => &[COLOR_ATTACHMENT0, DEPTH_ATTACHMENT],
            1 => &[COLOR_ATTACHMENT0, DEPTH_STENCIL_ATTACHMENT],
            2 => &[COLOR_ATTACHMENT0, 0x8CE1],
            3 => &[DEPTH_ATTACHMENT],
            _ => &[COLOR_ATTACHMENT0],
        };
        for &attachment in attachments {
            let color = (COLOR_ATTACHMENT0..0x8CE4).contains(&attachment);
            if color && self.rng.chance(50) {
                let t = self.both("texture", |c| c.create_texture());
                self.textures.push(t);
                let _ = self.both("bindTexture", |c| c.bind_texture(TEXTURE_2D, t));
                let which = if self.webgl2 { self.rng.lean(&[0, 8, 11, 14, 15, 9], 2) } else { self.rng.lean(&[0, 1, 6], 1) };
                let (internal, format, ty) = UPLOADS[which];
                let _ = self.both("texImage", |c| c.tex_image(TEXTURE_2D, 0, internal, size as i32, size as i32, 1, 0, format, ty, None, &Unpack::default()));
                let _ = self.both("attachTexture", |c| c.framebuffer_texture_2d(target, attachment, TEXTURE_2D, t, 0));
            } else {
                let rb = self.both("renderbuffer", |c| c.create_renderbuffer());
                self.renderbuffers.push(rb);
                let _ = self.both("bindRenderbuffer", |c| c.bind_renderbuffer(RENDERBUFFER, rb));
                let format = match attachment {
                    DEPTH_ATTACHMENT => self.rng.lean(&[DEPTH_COMPONENT16, DEPTH_COMPONENT24, RGBA4], 1),
                    DEPTH_STENCIL_ATTACHMENT => self.rng.lean(&[DEPTH_STENCIL, DEPTH24_STENCIL8], 1),
                    _ if self.webgl2 => self.rng.lean(&[RGBA8, RGBA4, RGBA8UI, RGBA32I, RGBA16F, SRGB8_ALPHA8, DEPTH_COMPONENT16], 2),
                    _ => self.rng.lean(&[RGBA4, RGB565, DEPTH_COMPONENT16], 2),
                };
                let _ = self.both("storage", |c| c.renderbuffer_storage(RENDERBUFFER, format, size, size));
                let _ = self.both("attachRenderbuffer", |c| c.framebuffer_renderbuffer(target, attachment, RENDERBUFFER, rb));
            }
        }
        if attachments.get(1) == Some(&0x8CE1) {
            let _ = self.both("drawBuffers", |c| c.draw_buffers(&[COLOR_ATTACHMENT0, 0x8CE1]));
        }
        let _ = self.both("checkStatus", |c| c.check_framebuffer_status(target));
    }

    fn draw(&mut self) {
        let mode = self.rng.lean(&[TRIANGLES, TRIANGLE_STRIP, POINTS, LINES, TRIANGLE_FAN, LINE_STRIP, LINE_LOOP, 9], 3);
        let count = self.rng.lean(&[3u32, 6, 4, 1, 0, 2, 12, 100, 5_000_000, u32::MAX], 4);
        let first = self.rng.lean(&[0u32, 1, 3, u32::MAX], 2);
        let instances = self.rng.lean(&[1u32, 2, 3, 0, 2_000_000], 2);
        let kind = self.rng.lean(&[UNSIGNED_BYTE, UNSIGNED_SHORT, UNSIGNED_INT, FLOAT], 2);
        let offset = self.rng.lean(&[0usize, 2, 4, 1, 1000, usize::MAX - 3], 2);
        let which = self.rng.below(4);
        let call = move |c: &mut Context| match which {
            0 => c.draw_arrays(mode, first, count),
            1 => c.draw_elements(mode, count, kind, offset),
            2 => c.draw_arrays_instanced(mode, first, count, instances),
            _ => c.draw_elements_instanced(mode, count, kind, offset, instances),
        };
        let what = ["drawArrays", "drawElements", "drawArraysInstanced", "drawElementsInstanced"][which];
        if self.gles_feedback_draw_rule(which % 2 == 1, mode) {
            // The one intended difference: the remote context may refuse what
            // the software path draws, so the latter does not run it. A refusal
            // changes nothing; anything else must agree.
            self.mirror_feedback();
            match call(&mut self.remote) {
                Err(Error::InvalidOperation) => self.fake.seen().refused_in_feedback += 1,
                other => assert_eq!(call(&mut self.soft), other, "seed {} step {} {what}", self.seed, self.step),
            }
            return;
        }
        let _ = self.both(what, call);
    }
    /// Whether GLES refuses this draw for the transform feedback that is active.
    fn gles_feedback_draw_rule(&self, indexed: bool, mode: u32) -> bool {
        let c = &self.remote;
        let f = &c.feedbacks[&c.current_feedback];
        f.active && !f.paused && (indexed || mode != f.mode || f.program != c.current_program)
    }
    /// What the device would hold after the software path's draws.
    fn mirror_feedback(&mut self) {
        for id in &self.remote.gpu_written {
            if let Some(b) = self.soft.buffers.get(id) {
                self.fake.seen().feedback.insert(*id, b.bytes.clone());
            }
        }
    }

    /// A program with varyings capturing into buffers, then draws, many of
    /// which the capture accepts.
    fn capture(&mut self) {
        let p = self.both("program", |c| c.create_program());
        let (vs, fs) = SHADERS[2];
        for (kind, source) in [(VERTEX_SHADER, vs), (FRAGMENT_SHADER, fs)] {
            let Ok(s) = self.both("shader", |c| c.create_shader(kind)) else { return };
            self.shaders.push(s);
            let _ = self.both("source", |c| c.shader_source(s, source));
            let _ = self.both("compile", |c| c.compile_shader(s));
            let _ = self.both("attach", |c| c.attach_shader(p, s));
        }
        let separate = self.rng.chance(40);
        let names = vec!["v".to_string(), "gl_Position".to_string()];
        let _ = self.both("varyings", |c| c.transform_feedback_varyings(p, names.clone(), if separate { 0x8C8D } else { 0x8C8C }));
        let _ = self.both("link", |c| c.link_program(p));
        self.programs.push(p);
        let _ = self.both("use", |c| c.use_program(p));
        // Constant attributes and the default framebuffer: nothing else in
        // the way of the draws.
        let _ = self.both("endFeedback", |c| c.end_transform_feedback());
        let _ = self.both("defaultFramebuffer", |c| c.bind_framebuffer(FRAMEBUFFER, 0));
        for i in 0..4 {
            let _ = self.both("disable", |c| c.enable_vertex_attrib_array(i, false));
        }
        for (target, count, len) in [(0x8A11, 1, 32), (0x8C8E, if separate { 2 } else { 1 }, self.rng.pick(&[96usize, 256, 4096]))] {
            for index in 0..count {
                let b = self.both("buffer", |c| c.create_buffer());
                self.buffers.push(b);
                let _ = self.both("base", |c| c.bind_buffer_range(target, index, b, 0, 0));
                let _ = self.both("size", |c| c.buffer_data_size(target, len));
            }
        }
        let mode = self.rng.pick(&[TRIANGLES, POINTS, LINES]);
        let _ = self.both("beginFeedback", |c| c.begin_transform_feedback(mode));
        for _ in 0..1 + self.rng.below(4) {
            let count = self.rng.pick(&[3u32, 6, 2, 1]);
            if self.rng.chance(80) {
                let _ = self.both("drawArrays", |c| c.draw_arrays(mode, 0, count));
            } else {
                self.draw();
            }
        }
        // (Left active now and then, for the calls it forbids.)
        if self.rng.chance(92) {
            let _ = self.both("endFeedback", |c| c.end_transform_feedback());
            let _ = self.both("bindBuffer", |c| c.bind_buffer(0x8C8E, 0));
            if let Some(&b) = self.buffers.last() {
                let _ = self.both("bind", |c| c.bind_buffer(0x8F36, b));
                drop(self.both("getBuffer", |c| c.get_buffer_sub_data(0x8F36, 0, 16)));
            }
        }
    }

    /// Any one call of the API.
    fn call(&mut self) {
        let group = self.rng.below(8);
        let r = self.rng.next();
        let on = r & 1 == 0;
        let (x, y, w, h) = (self.rng.small(), self.rng.small(), self.rng.small(), self.rng.small());
        // Read rectangles and copies stay small enough to allocate.
        let (cw, ch) = (w.clamp(-1, 32), h.clamp(-1, 32));
        let level = self.rng.lean(&[0, 1, 2, -1, 12, 13, 40], 3);
        let target = self.rng.lean(&TARGETS, if self.webgl2 { 4 } else { 2 });
        let image = self.rng.lean(&IMAGE_TARGETS, if self.webgl2 { 6 } else { 4 });
        let buffer_target = self.rng.lean(&BUFFER_TARGETS, if self.webgl2 { 8 } else { 2 });
        let fb_target = self.rng.lean(&FB_TARGETS, if self.webgl2 { 3 } else { 1 });
        let attachment = self.rng.lean(&ATTACHMENTS, 4);
        let unit = self.rng.below(3) as u32;
        let p = some(&mut self.rng, &self.programs);
        let s = some(&mut self.rng, &self.shaders);
        let b = some(&mut self.rng, &self.buffers);
        let t = some(&mut self.rng, &self.textures);
        let rb = some(&mut self.rng, &self.renderbuffers);
        let fb = some(&mut self.rng, &self.framebuffers);
        let vao = some(&mut self.rng, &self.vaos);
        let smp = some(&mut self.rng, &self.samplers);
        let tf = some(&mut self.rng, &self.feedbacks);
        let location = self.locations[self.rng.below(self.locations.len())];
        let factor = self.rng.pick(&[ZERO, ONE, SRC_ALPHA, CONSTANT_COLOR, CONSTANT_ALPHA, SRC_ALPHA_SATURATE, 5]);
        let func = self.rng.lean(&[LESS, ALWAYS, LEQUAL, NEVER, 4], 4);
        let value = self.rng.lean(&[NEAREST, LINEAR, CLAMP_TO_EDGE, REPEAT, NEAREST_MIPMAP_NEAREST, COMPARE_REF_TO_TEXTURE, 0, 1, 2, 0xFFFF_FFFF], 6) as i32;
        let pname = self.rng.pick(&[TEXTURE_MIN_FILTER, TEXTURE_MAG_FILTER, TEXTURE_WRAP_S, TEXTURE_WRAP_T, TEXTURE_WRAP_R, TEXTURE_BASE_LEVEL, TEXTURE_MAX_LEVEL, TEXTURE_MIN_LOD, TEXTURE_COMPARE_MODE, TEXTURE_COMPARE_FUNC, TEXTURE_IMMUTABLE_LEVELS, 0x84FE, 3]);
        match group {
            // Global state.
            0 => match self.rng.below(16) {
                0 => drop(self.both("viewport", |c| c.viewport(x, y, w as u32, h as u32))),
                1 => drop(self.both("scissor", |c| c.scissor(x, y, w as u32, h as u32))),
                2 => self.both("enableScissor", |c| c.enable_scissor(on && r & 6 == 0)),
                3 => self.both("masks", |c| {
                    c.color_mask([on, true, true, r & 2 == 0]);
                    c.depth_mask(r & 4 == 0);
                }),
                4 => self.both("clearValues", |c| {
                    c.clear_color([0.5, 2.0, -1.0, 1.0]);
                    c.clear_depth(0.5);
                    c.clear_stencil_value(x);
                }),
                5 => self.both("tests", |c| {
                    c.enable_depth_test(on);
                    c.enable_stencil(r & 2 == 0);
                    c.enable_cull_face(r & 4 == 0);
                    c.enable_blend(r & 8 == 0);
                    c.enable_polygon_offset(r & 16 == 0);
                }),
                6 => drop(self.both("faces", |c| (c.cull_face(if on { BACK } else { x as u32 }), c.front_face(if r & 2 == 0 { CW } else { func }), c.depth_func(func), c.depth_range(x as f32, 0.5)))),
                7 => self.both("stencilState", |c| c.stencil_state([[ALWAYS, r as u32 & 1, 255, KEEP, KEEP, INCR, 255], [ALWAYS, (r >> 1) as u32 & (r >> 2) as u32 & 1, 255, KEEP, KEEP, DECR, 255]])),
                8 => drop(self.both("blend", |c| (c.blend_func(factor, ONE), c.blend_func_separate(ONE, factor, ZERO, ONE), c.blend_equation(if on { FUNC_ADD } else { 0x8007 }), c.blend_color([0.5; 4])))),
                9 => self.both("discard", |c| c.enable_rasterizer_discard(on && r & 6 == 0)),
                10 if r % 8 == 0 => self.both("channels", |c| {
                    c.set_alpha_channel(r & 16 == 0);
                    c.set_depth_channel(r & 32 == 0);
                    c.set_stencil_channel(r & 64 == 0);
                }),
                11 if r % 16 == 0 => drop(self.both("resize", |c| c.resize(cw as u32, ch as u32))),
                12 => self.both("present", |c| {
                    c.set_defer_draws(on);
                    c.present_drawing_buffer();
                    c.set_defer_draws(false);
                    c.flush_deferred();
                }),
                13 => drop(self.both("picture", |c| c.picture().map(|p| p.len()))),
                14 if r % 4 == 0 => self.both("reset", |c| c.reset_drawing_buffer()),
                _ => drop(self.both("limits", |c| (c.viewport_rect(), c.scissor_rect(), c.dimensions(), c.blend_functions(), c.blend_equations(), c.blend_enabled(), c.context_version()))),
            },
            // Clears, reads, copies and blits.
            1 => match self.rng.below(12) {
                0 | 1 => drop(self.both("clear", |c| c.clear(if r % 16 == 0 { x as u32 } else { r as u32 & 0x4500 }))),
                2 => {
                    let which = self.rng.lean(&[COLOR, DEPTH, STENCIL, DEPTH_STENCIL, 3], 4);
                    let index = self.rng.lean(&[0, 1, -1, 4], 2);
                    let kind = self.rng.below(3) as u8;
                    drop(self.both("clearBuffer", |c| c.clear_buffer(which, index, &[0.5, 1.0, 2.0, 3.0], 0.5, kind)))
                }
                3 => drop(self.both("readPixels", |c| c.read_pixels(x, y, cw as u32, ch as u32).map(|p| p.len()))),
                4 => drop(self.both("readWide", |c| c.read_pixels_wide(x, y, cw as u32, ch as u32).map(|p| p.len()))),
                5 => {
                    let internal = self.rng.lean(&[RGBA, RGB, LUMINANCE, ALPHA, RGBA8, RGB8, RGBA8UI, RGBA32I, RGBA16F, DEPTH_COMPONENT16, 7], 2);
                    drop(self.both("copyTexImage", |c| c.copy_tex_image_2d(image, level, internal, x, y, cw, ch, i32::from(r % 32 == 0))))
                }
                6 | 7 => {
                    let xo = self.rng.lean(&[0, 1, -1, 4], 2);
                    let yo = self.rng.lean(&[0, 1, -1, 4], 2);
                    let zo = self.rng.lean(&[0, 1, -1, 4], 1);
                    drop(self.both("copyTexSubImage", |c| c.copy_tex_sub_image(image, level, xo, yo, zo, x, y, cw.min(4), ch.min(4))))
                }
                _ => {
                    let rects = [[0, 0, 8, 8], [0, 0, 4, 4], [8, 0, 0, 8], [1, 1, 1, 5], [x, y, w, h]];
                    let (from, to) = (rects[self.rng.below(5)], rects[self.rng.below(5)]);
                    let mask = self.rng.lean(&[COLOR_BUFFER_BIT, DEPTH_BUFFER_BIT, 0x4500, STENCIL_BUFFER_BIT, 0, 1], 3);
                    let filter = self.rng.lean(&[NEAREST, LINEAR, 6], 1);
                    drop(self.both("blit", |c| c.blit_framebuffer(from, to, mask, filter)))
                }
            },
            // Textures and samplers.
            2 => match self.rng.below(14) {
                0 => drop(self.both("activeTexture", |c| c.active_texture(TEXTURE0 + if r % 16 == 0 { x as u32 & 63 } else { unit }))),
                1 => drop(self.both("bindTexture", |c| c.bind_texture(target, t))),
                2 => {
                    let size = self.rng.lean(&[4, 2, 1, 8, 3, 0, -1, 5000], 4);
                    self.image(image, level.min(14), size)
                }
                3 | 4 => {
                    let which = self.rng.below(UPLOADS.len());
                    let (_, format, ty) = UPLOADS[which];
                    let data = self.rng.bytes(if r % 8 == 0 { 3 } else { 4 * 4 * 4 * 16 });
                    let zo = self.rng.lean(&[0, 1, -1], 1);
                    let (xo, yo) = (x.clamp(-1, 4), y.clamp(-1, 4));
                    let unpack = self.unpack();
                    drop(self.both("texSubImage", |c| c.tex_sub_image(image, level, xo, yo, zo, cw.min(4), ch.min(4), 1, format, ty, &data, &unpack)))
                }
                5 => {
                    let size = self.rng.lean(&[2u32, 4, 1, 0, 3], 2);
                    let d = if image == TEXTURE_3D { 2 } else { 1 };
                    let (internal, format, ty) = UPLOADS[self.rng.lean(&[0, 1, 8, 2, 3, 4, 5, 6, 7, 14, 17], 3)];
                    let data = self.rng.bytes(if r % 8 == 0 { 3 } else { (size * size * d * 4) as usize });
                    drop(self.both("domImage", |c| c.tex_image_rgba8(image, level, internal, format, ty, size, size, d, &data, on, r & 2 == 0)))
                }
                6 => {
                    let (_, format, ty) = UPLOADS[self.rng.lean(&[0, 1, 2, 3, 4, 5, 6, 14], 2)];
                    let data = self.rng.bytes(if r % 8 == 0 { 3 } else { 16 });
                    drop(self.both("domSubImage", |c| c.tex_sub_image_rgba8(image, level, x, y, 0, 2, 2, 1, format, ty, &data, on, r & 2 == 0)))
                }
                7 => drop(self.both("texParameter", |c| c.tex_parameter_i(target, pname, value))),
                8 => drop(self.both("getTexParameter", |c| (c.texture_parameter_value(target, pname), c.texture_dimensions(t)))),
                9 => self.mipmap(target),
                10 => {
                    let internal = self.rng.pick(&STORAGE);
                    drop(self.both("texStorage", |c| c.tex_storage(target, level.saturating_add(1), internal, cw, cw, 2)))
                }
                11 if r % 4 == 0 => drop(self.both("deleteTexture", |c| c.delete_texture(t))),
                12 => {
                    let n = self.both("sampler", |c| c.create_sampler());
                    self.samplers.push(n);
                    drop(self.both("bindSampler", |c| c.bind_sampler(unit, n)))
                }
                _ => drop(self.both("samplerState", |c| {
                    let a = (c.sampler_parameter(smp, pname, value as f32, value), c.sampler_parameter_value(smp, pname), c.bind_sampler(unit * 7, smp), c.is_sampler(smp));
                    if r % 32 == 0 {
                        c.delete_sampler(smp);
                    }
                    a
                })),
            },
            // Framebuffers and renderbuffers.
            3 => match self.rng.below(12) {
                0 => drop(self.both("bindFramebuffer", |c| c.bind_framebuffer(fb_target, if r % 3 == 0 { 0 } else { fb }))),
                1 => drop(self.both("attachTexture", |c| c.framebuffer_texture_2d(fb_target, attachment, image, t, level))),
                2 => drop(self.both("attachLayer", |c| c.framebuffer_texture_layer(fb_target, attachment, t, level, x.clamp(-1, 5)))),
                3 => drop(self.both("attachRenderbuffer", |c| c.framebuffer_renderbuffer(fb_target, attachment, RENDERBUFFER, rb))),
                4 => {
                    let format = self.rng.pick(&STORAGE);
                    let samples = self.rng.lean(&[0, 1, 4, 5], 1);
                    let size = self.rng.lean(&[4, 8, 0, 1, 4097], 2);
                    drop(self.both("bindStorage", |c| (c.bind_renderbuffer(RENDERBUFFER, rb), c.renderbuffer_storage_multisample(RENDERBUFFER, samples, format, size, size))))
                }
                5 => drop(self.both("renderbufferParameter", |c| [0x8D42, 0x8D43, 0x8D44, 0x8D50, 0x8D53, 0x8D54, 0x8D55, 0x8CAB, 5].map(|p| c.renderbuffer_parameter(RENDERBUFFER, p)))),
                6 => drop(self.both("attachmentParameter", |c| [attachment, BACK, DEPTH, STENCIL].map(|a| [0x8CD0, 0x8CD1, 0x8CD2, 0x8CD3, 0x8CD4, 0x8210, 0x8211, 0x8215, 0x8216, 0x8217].map(|p| c.framebuffer_attachment_parameter(fb_target, a, p))))),
                7 => drop(self.both("status", |c| (c.check_framebuffer_status(fb_target), c.read_dimensions(), c.read_buffer_selection(), c.draw_buffer_selection(), c.framebuffer_binding(fb_target), c.reads_default_framebuffer(), c.read_buffer_kind_code(), [0x0D52, 0x0D55, 0x0D56, 0x0D57].map(|p| c.framebuffer_bits(p))))),
                8 => {
                    let lists: [&[u32]; 6] = [&[BACK], &[NONE], &[COLOR_ATTACHMENT0], &[NONE, 0x8CE1], &[COLOR_ATTACHMENT0, 0x8CE1, 0x8CE2], &[7]];
                    let list = lists[self.rng.below(6)];
                    drop(self.both("drawBuffers", |c| c.draw_buffers(list)))
                }
                9 => {
                    let selection = self.rng.pick(&[BACK, NONE, COLOR_ATTACHMENT0, 0x8CE1, 7]);
                    drop(self.both("readBuffer", |c| c.read_buffer_select(selection)))
                }
                10 if r % 4 == 0 => drop(self.both("deleteRenderbuffer", |c| c.delete_renderbuffer(rb))),
                11 if r % 4 == 0 => drop(self.both("deleteFramebuffer", |c| c.delete_framebuffer(fb))),
                _ => {}
            },
            // Buffers and vertex state.
            4 => match self.rng.below(14) {
                0 => drop(self.both("bindBuffer", |c| c.bind_buffer(buffer_target, b))),
                1 => {
                    let data = self.buffer_bytes();
                    drop(self.both("bufferData", |c| c.buffer_data(buffer_target, &data)))
                }
                2 => {
                    let data = self.buffer_bytes();
                    let at = self.rng.lean(&[0usize, 4, 16, 1000, usize::MAX], 3);
                    drop(self.both("bufferSubData", |c| c.buffer_sub_data(buffer_target, at, &data[..data.len().min(16)])))
                }
                3 => {
                    let other = self.rng.lean(&BUFFER_TARGETS, 8);
                    drop(self.both("copyBuffer", |c| c.copy_buffer_sub_data(buffer_target, other, x as i64, y as i64, w as i64)))
                }
                4 => {
                    let len = self.rng.lean(&[4usize, 0, 16, 64, usize::MAX], 4);
                    drop(self.both("getBuffer", |c| c.get_buffer_sub_data(buffer_target, x as i64, len)))
                }
                5 if r % 4 == 0 => drop(self.both("deleteBuffer", |c| c.delete_buffer(b))),
                6 => drop(self.both("pointer", |c| c.vertex_attrib_pointer(unit, 1 + (r % 4) as u32, if on { FLOAT } else { func }, r & 2 == 0, (r % 3) as u32 * 4, (r % 5) as usize * 4))),
                7 => drop(self.both("enableAttrib", |c| c.enable_vertex_attrib_array(if r % 32 == 0 { 16 } else { unit }, on))),
                8 => drop(self.both("attrib", |c| (c.vertex_attrib(unit, [0.5; 4]), if r % 3 == 0 { c.vertex_attrib_int(unit, [1; 4], on) } else { Ok(()) }))),
                9 => drop(self.both("divisor", |c| (c.vertex_attrib_divisor(unit, (r % 4) as u32), c.vertex_attrib_divisor_value(unit)))),
                10 => {
                    if let Ok(v) = self.both("createVao", |c| c.create_vertex_array()) {
                        self.vaos.push(v);
                    }
                }
                11 => drop(self.both("bindVao", |c| (c.bind_vertex_array(vao), c.vertex_array_binding(), c.is_vertex_array(vao)))),
                12 if r % 4 == 0 => drop(self.both("deleteVao", |c| c.delete_vertex_array(vao))),
                _ => {
                    let index = self.rng.lean(&[0u32, 1, 3, 24], 3);
                    let offset = self.rng.lean(&[0i64, 256, 4, -1], 1);
                    let size = self.rng.lean(&[0i64, 16, 64, 3], 2);
                    drop(self.both("bindRange", |c| (c.bind_buffer_range(buffer_target, index, b, offset, size), c.indexed_parameter(0x8A28, index), c.indexed_parameter(0x8C8F, index))))
                }
            },
            // Programs and uniforms.
            5 => match self.rng.below(10) {
                0 => drop(self.both("useProgram", |c| c.use_program(p))),
                1 => drop(self.both("uniform", |c| {
                    let kind = [FLOAT, INT, UNSIGNED_INT][(r % 3) as usize];
                    let n = 1 + (r >> 8) as u32 % 4;
                    let values = vec![((r >> 16) % 3) as f64; (n as usize) * (1 + (r >> 24) as usize % 2)];
                    (c.uniform_values(location, n, kind, &values), c.uniform_f32(location, &[0.5; 4]), c.uniform_i32(location, &[x]))
                })),
                2 => drop(self.both("matrix", |c| (c.uniform_matrix2fv(location, on, &[1., 0., 0., 1.]), c.uniform_matrix4fv(location, on, &[0.; 16])))),
                3 => drop(self.both("reflect", |c| (c.active_attributes(p), c.active_uniforms(p), c.get_uniform_numbers(p, location), c.get_uniform_kind(p, location), c.get_attrib_location(p, "a"), c.frag_data_location(p, "o")))),
                4 => drop(self.both("blocks", |c| (c.uniform_block_index(p, "U"), c.active_uniform_block_name(p, 0), c.active_uniform_block_count(p), c.active_uniform_block_parameter(p, 0, 0x8A40), c.uniform_block_binding(p, r as u32 % 2, (r >> 8) as u32 % 3), c.active_uniforms_parameter(p, &[0, 1], 0x8A37), c.uniform_indices(p, &["k".into(), "u".into()])))),
                5 => drop(self.both("validate", |c| (c.validate_program(p), c.program_validation_status(p), c.program_info_log(p).map(str::to_string)))),
                6 => drop(self.both("shaderCalls", |c| (c.detach_shader(p, s), c.attach_shader(p, s), c.shader_source_text(s).map(str::to_string), c.bind_attrib_location(p, unit, "a")))),
                7 if r % 4 == 0 => drop(self.both("delete", |c| (c.delete_program(p), c.delete_shader(s)))),
                8 => drop(self.both("varying", |c| (c.transform_feedback_varying(p, unit), c.transform_feedback_varying_count(p)))),
                _ => drop(self.both("link", |c| c.link_program(p))),
            },
            // Transform feedback.
            6 if self.webgl2 => match self.rng.below(7) {
                0 => {
                    let n = self.both("createFeedback", |c| c.create_transform_feedback());
                    self.feedbacks.push(n);
                }
                1 => drop(self.both("bindFeedback", |c| (c.bind_transform_feedback(tf), c.is_transform_feedback(tf)))),
                2 | 3 => {
                    let mode = self.rng.lean(&[TRIANGLES, POINTS, LINES, 9], 3);
                    drop(self.both("beginFeedback", |c| c.begin_transform_feedback(mode)))
                }
                4 => drop(self.both("endFeedback", |c| c.end_transform_feedback())),
                5 => drop(self.both("pauseFeedback", |c| (c.pause_transform_feedback(on), c.feedback_primitives()))),
                _ if r % 4 == 0 => drop(self.both("deleteFeedback", |c| c.delete_transform_feedback(tf))),
                _ => {}
            },
            _ => self.draw(),
        }
    }

    /// What the two hold must agree.
    fn check_state(&mut self) {
        let (a, b) = (&self.soft, &self.remote);
        let what = format!("seed {} step {} after {}", self.seed, self.step, self.last);
        assert_eq!((a.texture_bytes, a.renderbuffer_bytes, a.buffer_bytes), (b.texture_bytes, b.renderbuffer_bytes, b.buffer_bytes), "{what}");
        assert_eq!(a.feedback_primitives(), b.feedback_primitives(), "{what}");
        assert!(b.rgba.is_empty() && b.depth.is_empty() && b.stencil.is_empty() && b.extra_colors.iter().all(Option::is_none), "{what}");
        for t in b.textures.values() {
            assert!(t.pixels.is_empty() && t.faces.iter().flatten().flatten().all(|l| l.texels.is_empty()), "{what}");
        }
        assert!(!b.is_lost(), "{what}");
        for &id in &self.framebuffers {
            if a.framebuffers.contains_key(&id) {
                assert_eq!(a.framebuffer_status(id), b.framebuffer_status(id), "{what}");
            }
        }
        for (id, buffer) in &a.buffers {
            if !b.gpu_written.contains(id) {
                assert_eq!(buffer.bytes, b.buffers[id].bytes, "{what}");
            }
        }
    }
}

#[test]
fn a_remote_context_answers_as_the_software_one() {
    const COMMANDS: usize = 220_000;
    let start = std::time::Instant::now();
    let seed: u64 = std::env::var("RH_SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(0x5eed_1e55);
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut total = Seen::default();
    let (mut commands, mut scenes) = (0, 0);
    while commands < COMMANDS {
        let mut pair = Pair::new(seed, rng);
        scenes += 1;
        let life = 300 + pair.rng.below(900);
        for step in 0..life {
            pair.step = step;
            match pair.rng.below(100) {
                0..=2 => pair.make_program(),
                3..=6 => pair.make_arrays(),
                7..=9 => pair.make_texture(),
                10..=14 => pair.make_framebuffer(),
                15..=19 => {
                    let p = some(&mut pair.rng, &pair.programs);
                    let _ = pair.both("useProgram", |c| c.use_program(p));
                }
                20..=23 => {
                    let _ = pair.both("defaultFramebuffer", |c| c.bind_framebuffer(FRAMEBUFFER, 0));
                }
                24..=33 => pair.draw(),
                34 if pair.webgl2 => pair.capture(),
                _ => pair.call(),
            }
            commands += 1;
            if step % 50 == 49 {
                pair.check_state();
            }
        }
        pair.check_state();
        let seen = pair.fake.seen();
        total.draws += seen.draws;
        total.blits += seen.blits;
        total.copies += seen.copies;
        total.clears += seen.clears;
        total.reads += seen.reads;
        total.uploads += seen.uploads;
        total.mipmaps += seen.mipmaps;
        total.captures += seen.captures;
        total.refused_in_feedback += seen.refused_in_feedback;
        drop(seen);
        rng = pair.rng;
    }
    eprintln!(
        "seed {seed}: {commands} commands in {scenes} contexts; device saw {} draws, {} blits, {} copies, {} clears, {} reads, {} uploads, {} mipmaps; {} draws refused by gles_feedback_draw_rule; {} draws captured by feedback; {:?}",
        total.draws, total.blits, total.copies, total.clears, total.reads, total.uploads, total.mipmaps, total.refused_in_feedback, total.captures, start.elapsed()
    );
    assert!(total.captures > 100, "transform feedback is hardly reached");
    assert!(total.draws > 1500 && total.blits > 100 && total.copies > 100 && total.clears > 1000 && total.uploads > 1000, "the generator reaches too little");
}

#[test]
fn a_failed_device_loses_the_context_for_good() {
    let fake = Fake::default();
    let mut c = Context::new_remote(4, 4, true, Box::new(fake.clone())).unwrap();
    c.clear(COLOR_BUFFER_BIT).unwrap();
    fake.seen().fail_after = Some(0);
    assert!(!c.is_lost());
    assert_eq!(c.clear(COLOR_BUFFER_BIT), Err(Error::ContextLost));
    assert!(c.is_lost());
    fake.seen().fail_after = None;
    assert_eq!(c.clear(COLOR_BUFFER_BIT), Err(Error::ContextLost));
    assert_eq!(c.viewport(0, 0, 1, 1), Err(Error::ContextLost));
    assert_eq!(c.read_pixels(0, 0, 1, 1), Err(Error::ContextLost));
    assert_eq!(c.picture(), Err(Error::ContextLost));
    assert_eq!(Error::ContextLost.code(), 0x9242);
    let seen = Fake::default();
    seen.seen().fail_after = Some(0);
    assert_eq!(Context::new_remote(4, 4, false, Box::new(seen)).err(), Some(Error::ContextLost));
}

// ------------------------------------------- panics the generator found first

#[test]
fn hostile_state_does_not_panic_the_software_path() {
    let mut c = Context::new_webgl2(4, 4).unwrap();
    // The default transform feedback object cannot be deleted.
    c.delete_transform_feedback(0).unwrap();
    assert_eq!(c.feedback_primitives(), 0);
    // An sRGB renderbuffer is cleared in sRGB.
    let fb = c.create_framebuffer();
    c.bind_framebuffer(FRAMEBUFFER, fb).unwrap();
    let rb = c.create_renderbuffer();
    c.bind_renderbuffer(RENDERBUFFER, rb).unwrap();
    c.renderbuffer_storage(RENDERBUFFER, SRGB8_ALPHA8, 2, 2).unwrap();
    c.framebuffer_renderbuffer(FRAMEBUFFER, COLOR_ATTACHMENT0, RENDERBUFFER, rb).unwrap();
    c.clear_color([0.5, 0., 1., 1.]);
    c.clear(COLOR_BUFFER_BIT).unwrap();
    assert_eq!(c.read_pixels(0, 0, 1, 1).unwrap(), [188, 0, 255, 255]);
}

#[test]
fn translation_refusal_is_a_recoverable_link_failure() {
    glsl::on_service_stack(check_translation_refusal);
}

fn check_translation_refusal() {
    let deep = format!("precision highp float; uniform float u; void main(){{ gl_FragColor = vec4({}u{}); }}", "abs(".repeat(250), ")".repeat(250));
    let mut calls = String::from("precision highp float; uniform float u; float f0(){return u;}");
    for i in 1..=30 {
        calls.push_str(&format!("float f{i}(){{return f{}()+f{}();}}", i - 1, i - 1));
    }
    calls.push_str("void main(){ gl_FragColor = vec4(f30()); }");
    let sum = format!("precision highp float; uniform float u; void main(){{ gl_FragColor = vec4(u{}); }}", "+u".repeat(250));
    for proxy in [false, true] {
        let fake = Fake::default();
        fake.seen().no_data = proxy;
        let mut c = Context::new_remote(4, 4, false, Box::new(fake.clone())).unwrap();
        let p = c.create_program();
        let v = c.create_shader(VERTEX_SHADER).unwrap();
        let f = c.create_shader(FRAGMENT_SHADER).unwrap();
        c.shader_source(v, "void main(){ gl_Position=vec4(0.,0.,0.,1.); gl_PointSize=1.; }").unwrap();
        c.compile_shader(v).unwrap();
        c.attach_shader(p, v).unwrap();
        c.attach_shader(p, f).unwrap();
        for (fs, reason) in [(&deep, "deeply"), (&calls, "expand"), (&sum, "")] {
            c.shader_source(f, fs).unwrap();
            c.compile_shader(f).unwrap();
            assert_eq!(c.shader_compile_status(f), Ok(true), "{:?}", c.shader_info_log(f));
            c.link_program(p).unwrap();
            assert_eq!(c.program_link_status(p), Ok(reason.is_empty()), "{:?}", c.program_info_log(p));
            assert!(c.program_info_log(p).unwrap().contains(reason));
            assert!(!c.is_lost());
        }
        assert_eq!(fake.seen().draws, 0);
        let e = c.executable(p).unwrap();
        assert_eq!(e.emitted.is_some(), !proxy);
        assert!(e.vertex.tree.is_none() && e.fragment.tree.is_none());
        c.use_program(p).unwrap();
        c.draw_arrays(POINTS, 0, 1).unwrap();
        assert_eq!(fake.seen().draws, 1);
    }
}

#[test]
fn empty_names_cannot_delay_device_deletion_until_present() {
    let fake = Fake::default();
    let mut c = Context::new_remote(4, 4, true, Box::new(fake.clone())).unwrap();
    // More live WebGL names than native objects at every step. The fake
    // stores metadata only, even for the large allocations.
    for _ in 0..4000 {
        assert_ne!(c.create_texture(), 0);
    }
    for _ in 0..32 {
        assert_ne!(c.create_buffer(), 0);
        assert_ne!(c.create_renderbuffer(), 0);
    }
    for _ in 0..16 {
        let t = c.create_texture();
        c.bind_texture(TEXTURE_2D, t).unwrap();
        c.tex_image_2d(TEXTURE_2D, 0, RGBA, 2048, 2048, 0, RGBA, UNSIGNED_BYTE, None).unwrap();
        c.delete_texture(t).unwrap();
        let r = c.create_renderbuffer();
        c.bind_renderbuffer(RENDERBUFFER, r).unwrap();
        c.renderbuffer_storage(RENDERBUFFER, RGBA8, 8, 8).unwrap();
        c.delete_renderbuffer(r).unwrap();
        let b = c.create_buffer();
        c.bind_buffer(ARRAY_BUFFER, b).unwrap();
        c.buffer_data_size(ARRAY_BUFFER, 256).unwrap();
        c.delete_buffer(b).unwrap();
        assert_eq!(fake.seen().released, [Resource::Texture(t), Resource::Renderbuffer(r), Resource::Buffer(b)]);
        fake.seen().released.clear();
        assert_eq!((c.texture_bytes, c.renderbuffer_bytes, c.buffer_bytes), (0, 0, 0));
    }
}

#[test]
fn unbound_framebuffers_and_arrays_keep_their_attachments_until_detach() {
    let fake = Fake::default();
    let mut c = Context::new_remote(4, 4, true, Box::new(fake.clone())).unwrap();
    let fb = c.create_framebuffer();
    c.bind_framebuffer(FRAMEBUFFER, fb).unwrap();
    let t = c.create_texture();
    c.bind_texture(TEXTURE_2D, t).unwrap();
    c.tex_image_2d(TEXTURE_2D, 0, RGBA, 2, 2, 0, RGBA, UNSIGNED_BYTE, None).unwrap();
    c.framebuffer_texture_2d(FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, t, 0).unwrap();
    let r = c.create_renderbuffer();
    c.bind_renderbuffer(RENDERBUFFER, r).unwrap();
    c.renderbuffer_storage(RENDERBUFFER, DEPTH_COMPONENT16, 2, 2).unwrap();
    c.framebuffer_renderbuffer(FRAMEBUFFER, DEPTH_ATTACHMENT, RENDERBUFFER, r).unwrap();
    c.bind_framebuffer(FRAMEBUFFER, 0).unwrap();
    c.delete_texture(t).unwrap();
    c.delete_renderbuffer(r).unwrap();
    let vao = c.create_vertex_array().unwrap();
    c.bind_vertex_array(vao).unwrap();
    let b = c.create_buffer();
    c.bind_buffer(ELEMENT_ARRAY_BUFFER, b).unwrap();
    c.buffer_data_size(ELEMENT_ARRAY_BUFFER, 16).unwrap();
    c.bind_vertex_array(0).unwrap();
    c.delete_buffer(b).unwrap();
    c.sweep_device();
    assert!(fake.seen().released.is_empty());
    assert!(c.textures.contains_key(&t) && c.renderbuffers.contains_key(&r) && c.buffers.contains_key(&b));
    c.bind_framebuffer(FRAMEBUFFER, fb).unwrap();
    c.framebuffer_texture_2d(FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, 0, 0).unwrap();
    assert_eq!(fake.seen().released, [Resource::Texture(t)]);
    c.delete_vertex_array(vao).unwrap();
    c.delete_framebuffer(fb).unwrap();
    assert_eq!(fake.seen().released, [Resource::Texture(t), Resource::Buffer(b), Resource::Renderbuffer(r)]);
}

fn attach_source(c: &mut Context, p: u32, kind: u32, source: &str) -> u32 {
    let s = c.create_shader(kind).unwrap();
    c.shader_source(s, source).unwrap();
    c.compile_shader(s).unwrap();
    assert!(c.shader_compile_status(s).unwrap(), "{}", c.shader_info_log(s).unwrap());
    c.attach_shader(p, s).unwrap();
    s
}

#[test]
fn block_limits_use_padded_sizes_and_all_active_instances() {
    for mut c in [
        Context::new_with_glsl_version(1, 1, 300).unwrap(),
        Context::new_remote(1, 1, true, Box::new(Fake::default())).unwrap(),
    ] {
        let link = |c: &mut Context, vs: &str, fs: &str| {
            let p = c.create_program();
            attach_source(c, p, VERTEX_SHADER, &format!("#version 300 es\n{vs}"));
            attach_source(c, p, FRAGMENT_SHADER, &format!("#version 300 es\nprecision highp float; out vec4 o; {fs}"));
            c.link_program(p).unwrap();
            p
        };
        let vs = "void main(){gl_Position = vec4(0.0);}";
        let size = |n| format!("layout(std140) uniform U {{ float x[{n}]; }} u; void main(){{o = vec4(u.x[0]);}}");
        let p = link(&mut c, vs, &size(1024));
        assert_eq!(c.active_uniform_block_parameter(p, 0, 0x8A40).unwrap(), [16384.0]);
        let p = link(&mut c, vs, &size(1025));
        assert!(!c.program_link_status(p).unwrap());
        assert!(c.program_info_log(p).unwrap().contains("MAX_UNIFORM_BLOCK_SIZE"));
        let p = link(&mut c, vs, "layout(std140, row_major) uniform U { mat4x2 m[512]; } u; void main(){o = vec4(u.m[0][0], 0., 1.);}");
        assert_eq!(c.active_uniform_block_parameter(p, 0, 0x8A40).unwrap(), [16384.0]);

        let a = "uniform A { vec4 x; } a[12]; void main(){gl_Position = a[0].x;}";
        let b = |n| format!("uniform B {{ vec4 y; }} b[{n}]; void main(){{o = b[0].y;}}");
        let p = link(&mut c, a, &b(12));
        c.uniform_block_binding(p, 1, 12).unwrap();
        for index in [13, 23, u32::MAX] {
            assert_eq!(c.uniform_block_binding(p, 1, index), Err(Error::InvalidValue));
            assert_eq!(c.active_uniform_block_parameter(p, 1, 0x8A3F).unwrap(), [12.0]);
        }
        let p = link(&mut c, a, &b(13));
        assert!(!c.program_link_status(p).unwrap());
        let p = link(&mut c, a, "uniform A { vec4 x; } b[2]; void main(){o = b[0].x;}");
        assert!(!c.program_link_status(p).unwrap());
        assert!(!c.is_lost());
    }
}

#[test]
fn linking_consumes_the_tree_but_keeps_the_compilation_inputs() {
    let c = &mut Context::new_remote(4, 4, false, Box::new(Fake::default())).unwrap();
    let p = c.create_program();
    let q = c.create_program();
    let v = attach_source(c, p, VERTEX_SHADER, "void main(){gl_Position = vec4(0.0);}");
    let f = attach_source(c, p, FRAGMENT_SHADER, "#ifdef GL_OES_standard_derivatives\n#error changed\n#endif\n\
        precision mediump float; void main(){gl_FragColor = vec4(1.0);}");
    for s in [v, f] {
        c.attach_shader(q, s).unwrap();
    }
    let cached = |c: &Context, s| c.shaders[&s].compiled.as_ref().unwrap().cached.is_some();
    let balanced = |c: &Context| {
        let objects = c.shaders.values().map(ShaderObject::storage_bytes).sum::<usize>();
        let programs = c.programs.values().map(|p| p.executable_bytes + p.memory.bytes()).sum::<usize>();
        assert_eq!(c.shader_bytes, objects + programs);
    };
    assert!(cached(c, v) && cached(c, f));
    c.delete_shader(v).unwrap();
    assert!(!cached(c, v));
    balanced(c);
    c.link_program(p).unwrap();
    assert!(!cached(c, f));
    let e = c.executable(p).unwrap();
    assert!(e.vertex.tree.is_none() && e.fragment.tree.is_none());
    let original = e.emitted.as_ref().unwrap().fragment.clone();
    c.enable_extension("OES_standard_derivatives");
    c.shader_source(f, "void main(").unwrap();
    let before = c.shader_bytes;
    c.link_program(p).unwrap();
    assert_eq!(c.shader_bytes, before);
    c.link_program(q).unwrap();
    for program in [p, q] {
        let e = c.executable(program).unwrap();
        assert_eq!(e.emitted.as_ref().unwrap().fragment, original);
    }
    assert_eq!(c.shader_source_text(f).unwrap(), "void main(");
    balanced(c);
    c.compile_shader(f).unwrap();
    assert!(!c.shader_compile_status(f).unwrap());
    c.link_program(p).unwrap();
    assert!(!c.program_link_status(p).unwrap());
    assert!(c.program_link_status(q).unwrap());
    c.delete_shader(f).unwrap();
    c.detach_shader(p, f).unwrap();
    c.delete_program(p).unwrap();
    balanced(c);
    c.use_program(q).unwrap();
    c.delete_program(q).unwrap();
    balanced(c);
    c.use_program(0).unwrap();
    assert_eq!(c.shader_bytes, 0);
    assert_eq!(c.emitted_bytes, 0);
}

#[test]
fn shader_storage_is_reserved_equally_with_or_without_a_driver_copy() {
    let usage = |no_data| {
        let fake = Fake::default();
        fake.seen().no_data = no_data;
        let c = &mut Context::new_remote(4, 4, true, Box::new(fake)).unwrap();
        let p = c.create_program();
        let vs = "void main(){gl_Position = vec4(0.0);}";
        let v = attach_source(c, p, VERTEX_SHADER, vs);
        let f = attach_source(c, p, FRAGMENT_SHADER, "precision mediump float; void main(){gl_FragColor = vec4(1.0);}");
        let before = c.shader_bytes;
        c.compile_shader(v).unwrap();
        assert_eq!(before, c.shader_bytes);
        c.link_program(p).unwrap();
        assert!(c.program_link_status(p).unwrap());
        assert_eq!(c.emitted_bytes == 0, no_data);
        let after = c.shader_bytes;
        c.delete_program(p).unwrap();
        let q = c.create_program();
        c.attach_shader(q, v).unwrap();
        c.attach_shader(q, f).unwrap();
        let sources = c.shader_bytes;
        c.shader_bytes = MAX_SHADER_BYTES;
        c.link_program(q).unwrap();
        assert!(!c.program_link_status(q).unwrap());
        assert!(c.program_info_log(q).unwrap().contains("storage limit"));
        assert_eq!(c.shader_bytes, MAX_SHADER_BYTES);
        c.shader_bytes = sources;
        c.link_program(q).unwrap();
        assert!(c.program_link_status(q).unwrap());
        assert_eq!(c.shader_bytes, after);
        c.delete_program(q).unwrap();
        c.delete_shader(f).unwrap();
        assert_eq!(c.shader_bytes, vs.len());
        // Model the rest of the context as occupied, without allocating it.
        c.shader_bytes = MAX_SHADER_BYTES;
        assert_eq!(c.shader_source(v, "void main(){}"), Err(Error::OutOfMemory));
        assert_eq!(c.shader_source_text(v).unwrap(), vs);
        c.compile_shader(v).unwrap();
        assert!(!c.shader_compile_status(v).unwrap());
        assert!(c.shader_info_log(v).unwrap().contains("storage limit"));
        assert!(!c.is_lost());
        c.shader_bytes = vs.len();
        c.compile_shader(v).unwrap();
        assert!(c.shader_compile_status(v).unwrap());
        c.delete_shader(v).unwrap();
        assert_eq!(c.shader_bytes, 0);
        (before, after)
    };
    assert_eq!(usage(false), usage(true));
}

#[test]
fn relink_and_last_use_release_the_driver_program() {
    let fake = Fake::default();
    let mut c = Context::new_remote(4, 4, true, Box::new(fake.clone())).unwrap();
    let p = c.create_program();
    for (kind, source) in [
        (VERTEX_SHADER, "void main(){ gl_Position=vec4(0.,0.,0.,1.); gl_PointSize=1.; }"),
        (FRAGMENT_SHADER, "precision mediump float; void main(){ gl_FragColor=vec4(1.); }"),
    ] {
        let s = c.create_shader(kind).unwrap();
        c.shader_source(s, source).unwrap();
        c.compile_shader(s).unwrap();
        c.attach_shader(p, s).unwrap();
    }
    c.link_program(p).unwrap();
    c.use_program(p).unwrap();
    c.draw_arrays(POINTS, 0, 1).unwrap();
    let bytes = c.emitted_bytes;
    assert!(bytes > 0);
    c.link_program(p).unwrap();
    assert_eq!(c.emitted_bytes, bytes);
    assert_eq!(fake.seen().released, [Resource::Program(p)]);
    c.delete_program(p).unwrap();
    c.draw_arrays(POINTS, 0, 1).unwrap();
    assert_eq!(fake.seen().released, [Resource::Program(p)]);
    c.use_program(0).unwrap();
    assert_eq!(c.emitted_bytes, 0);
    assert_eq!(fake.seen().released, [Resource::Program(p); 2]);
}

#[test]
fn a_failure_during_release_loses_the_context() {
    let fake = Fake::default();
    let mut c = Context::new_remote(4, 4, true, Box::new(fake.clone())).unwrap();
    let t = c.create_texture();
    c.bind_texture(TEXTURE_2D, t).unwrap();
    c.tex_image_2d(TEXTURE_2D, 0, RGBA, 2, 2, 0, RGBA, UNSIGNED_BYTE, None).unwrap();
    fake.seen().fail_after = Some(0);
    assert_eq!(c.delete_texture(t), Err(Error::ContextLost));
    assert!(c.is_lost());
}

#[test]
fn driver_levels_stop_at_the_first_missing_or_wrong_image() {
    let mut c = Context::new_remote(4, 4, true, Box::new(Fake::default())).unwrap();
    let t = c.create_texture();
    c.bind_texture(TEXTURE_2D, t).unwrap();
    c.tex_parameter_i(TEXTURE_2D, TEXTURE_MIN_FILTER, NEAREST as i32).unwrap();
    let image = |c: &mut Context, l, side, format| {
        c.tex_image_2d(TEXTURE_2D, l, format, side, side, 0, format, UNSIGNED_BYTE, None).unwrap();
    };
    image(&mut c, 0, 64, RGBA);
    let tex = &c.textures[&t];
    assert!(tex.complete(&tex.params(), false));
    assert_eq!(c.device_levels(t), Some((0, 0)));
    image(&mut c, 2, 16, RGBA);
    assert_eq!(c.device_levels(t), Some((0, 0)));
    assert_eq!(c.device_sampling(0, 0).unwrap().max, 0);
    // A sampler can require the missing level even on this same unit.
    let s = c.create_sampler();
    c.bind_sampler(0, s).unwrap();
    assert!(c.device_sampling(0, 0).is_none());
    c.tex_parameter_i(TEXTURE_2D, TEXTURE_MAX_LEVEL, 0).unwrap();
    assert_eq!(c.device_sampling(0, 0).unwrap().max, 0);
    c.tex_parameter_i(TEXTURE_2D, TEXTURE_MAX_LEVEL, 1000).unwrap();
    c.bind_sampler(0, 0).unwrap();
    image(&mut c, 1, 16, RGBA);
    assert_eq!(c.device_levels(t), Some((0, 0)));
    image(&mut c, 1, 32, RGB);
    assert_eq!(c.device_levels(t), Some((0, 0)));
    image(&mut c, 1, 32, RGBA);
    assert_eq!(c.device_levels(t), Some((0, 2)));
    c.tex_parameter_i(TEXTURE_2D, TEXTURE_BASE_LEVEL, 1).unwrap();
    c.tex_parameter_i(TEXTURE_2D, TEXTURE_MAX_LEVEL, 1).unwrap();
    assert_eq!(c.device_levels(t), Some((1, 1)));
    c.tex_parameter_i(TEXTURE_2D, TEXTURE_MAX_LEVEL, 0).unwrap();
    assert_eq!(c.device_levels(t), None);
    c.tex_parameter_i(TEXTURE_2D, TEXTURE_MAX_LEVEL, 1000).unwrap();
    c.generate_mipmap(TEXTURE_2D).unwrap();
    assert_eq!(c.device_levels(t), Some((1, 6)));
    image(&mut c, 1, 0, RGBA);
    assert_eq!(c.device_levels(t), None);
}

#[test]
fn driver_levels_respect_all_faces_volume_depth_and_immutable_storage() {
    let mut c = Context::new_remote(4, 4, true, Box::new(Fake::default())).unwrap();
    let cube = c.create_texture();
    c.bind_texture(TEXTURE_CUBE_MAP, cube).unwrap();
    for face in 0..6 {
        let target = TEXTURE_CUBE_MAP_POSITIVE_X + face;
        c.tex_image_2d(target, 0, RGBA, 8, 8, 0, RGBA, UNSIGNED_BYTE, None).unwrap();
        if face == 5 {
            assert_eq!(c.device_levels(cube), Some((0, 0)));
        }
        c.tex_image_2d(target, 1, RGBA, 4, 4, 0, RGBA, UNSIGNED_BYTE, None).unwrap();
        if face < 5 {
            assert_eq!(c.device_levels(cube), None);
        }
    }
    assert_eq!(c.device_levels(cube), Some((0, 1)));
    for (target, levels, w, h, d) in [(TEXTURE_3D, 4, 1, 1, 8), (TEXTURE_2D_ARRAY, 3, 4, 4, 8), (TEXTURE_2D, 2, 64, 64, 1)] {
        let t = c.create_texture();
        c.bind_texture(target, t).unwrap();
        c.tex_storage(target, levels, RGBA8, w, h, d).unwrap();
        assert_eq!(c.device_levels(t), Some((0, levels as u32 - 1)));
        c.tex_parameter_i(target, TEXTURE_BASE_LEVEL, 1).unwrap();
        assert_eq!(c.device_levels(t), Some((1, levels as u32 - 1)));
    }
}

#[test]
fn a_partial_cube_mipmap_allocates_every_image_it_records() {
    // Metadata only: 154 MiB of RGB and six 16 MiB faces leave 6 MiB.
    // The first face's chain fits, the next face's first level does not.
    let fake = Fake::default();
    let mut c = Context::new_remote(4, 4, true, Box::new(fake.clone())).unwrap();
    let filler = c.create_texture();
    c.bind_texture(TEXTURE_2D, filler).unwrap();
    c.tex_image_2d(TEXTURE_2D, 0, RGB, 4096, 2464, 0, RGB, UNSIGNED_BYTE, None).unwrap();
    let cube = c.create_texture();
    c.bind_texture(TEXTURE_CUBE_MAP, cube).unwrap();
    for f in 0..6 {
        c.tex_image_2d(TEXTURE_CUBE_MAP_POSITIVE_X + f, 0, RGBA, 1024, 1024, 0, RGBA, UNSIGNED_BYTE, None).unwrap();
    }
    let before = fake.seen().uploads;
    assert_eq!(c.generate_mipmap(TEXTURE_CUBE_MAP), Err(Error::OutOfMemory));
    assert_eq!(c.device_levels(cube), Some((0, 0)));
    assert_eq!(fake.seen().uploads - before, 10 + 1);
    assert!(c.textures[&cube].level(0, 10).is_some());
    assert!(c.textures[&cube].level(1, 1).is_some());
    assert!(c.textures[&cube].level(1, 2).is_none());
    c.delete_texture(filler).unwrap();
    for f in 2..6 {
        c.tex_image_2d(TEXTURE_CUBE_MAP_POSITIVE_X + f, 1, RGBA, 512, 512, 0, RGBA, UNSIGNED_BYTE, None).unwrap();
    }
    assert_eq!(c.device_levels(cube), Some((0, 1)));
    assert!(!c.is_lost());
}

#[test]
fn sampler_state_changes_without_a_program_or_unit_change() {
    let mut c = Context::new_remote(4, 4, true, Box::new(Fake::default())).unwrap();
    let state = |c: &Context| texture::Sampling::uniform(c.device_sampling(0, 0).as_ref());
    let t = c.create_texture();
    c.bind_texture(TEXTURE_2D, t).unwrap();
    c.tex_storage(TEXTURE_2D, 4, RGBA8, 8, 8, 1).unwrap();
    c.tex_parameter_i(TEXTURE_2D, TEXTURE_BASE_LEVEL, 1).unwrap();
    c.tex_parameter_i(TEXTURE_2D, TEXTURE_MIN_FILTER, NEAREST as i32).unwrap();
    assert_eq!(state(&c), [2.0, -1000.0, 1000.0, 0.0]);
    let s = c.create_sampler();
    c.sampler_parameter(s, TEXTURE_MIN_FILTER, 0.0, LINEAR_MIPMAP_NEAREST as i32).unwrap();
    c.sampler_parameter(s, TEXTURE_MIN_LOD, 0.75, 0).unwrap();
    c.sampler_parameter(s, TEXTURE_MAX_LOD, 1.5, 0).unwrap();
    c.bind_sampler(0, s).unwrap();
    assert_eq!(state(&c), [2.0, 0.75, 1.5, 1.0]);
    c.sampler_parameter(s, TEXTURE_MIN_FILTER, 0.0, NEAREST_MIPMAP_LINEAR as i32).unwrap();
    c.tex_parameter_i(TEXTURE_2D, TEXTURE_MAX_LEVEL, 2).unwrap();
    assert_eq!(state(&c), [1.0, 0.75, 1.5, 2.0]);
    c.bind_texture(TEXTURE_2D, 0).unwrap();
    assert_eq!(state(&c), [-1.0, 0.0, 0.0, 0.0]);
}

#[test]
fn a_minimum_lod_above_the_maximum_still_samples() {
    let mut c = Context::new_webgl2(4, 4).unwrap();
    let p = c.create_program();
    for (kind, source) in [(VERTEX_SHADER, "#version 300 es\nvoid main(){ gl_Position=vec4(0.0,0.0,0.0,1.0); gl_PointSize=1.0; }"), (FRAGMENT_SHADER, "#version 300 es\nprecision mediump float; uniform sampler2D s; out vec4 o; void main(){ o=texture(s,vec2(0.5)); }")] {
        let s = c.create_shader(kind).unwrap();
        c.shader_source(s, source).unwrap();
        c.compile_shader(s).unwrap();
        c.attach_shader(p, s).unwrap();
    }
    c.link_program(p).unwrap();
    c.use_program(p).unwrap();
    let t = c.create_texture();
    c.bind_texture(TEXTURE_2D, t).unwrap();
    c.tex_image_2d(TEXTURE_2D, 0, RGBA, 1, 1, 0, RGBA, UNSIGNED_BYTE, Some(&[9; 4])).unwrap();
    c.tex_parameter_i(TEXTURE_2D, TEXTURE_MIN_FILTER, NEAREST as i32).unwrap();
    c.tex_parameter_i(TEXTURE_2D, TEXTURE_MIN_LOD, 10497).unwrap();
    c.draw_arrays(POINTS, 0, 1).unwrap();
}

#[test]
fn mipmaps_check_the_base_format_before_defining_levels() {
    for webgl2 in [false, true] {
        let fake = Fake::default();
        let mut soft = if webgl2 { Context::new_webgl2(4, 4) } else { Context::new(4, 4) }.unwrap();
        let mut remote = Context::new_remote(4, 4, webgl2, Box::new(fake.clone())).unwrap();
        for c in [&mut soft, &mut remote] {
            let check = |c: &mut Context, internal, format, ty, allowed| {
                let t = c.create_texture();
                c.bind_texture(TEXTURE_2D, t).unwrap();
                c.tex_image_2d(TEXTURE_2D, 0, internal, 4, 4, 0, format, ty, None).unwrap();
                let before = fake.seen().mipmaps;
                let expected = if allowed { Ok(()) } else { Err(Error::InvalidOperation) };
                assert_eq!(c.generate_mipmap(TEXTURE_2D), expected, "{internal:#x}");
                assert_eq!(c.textures[&t].level(0, 1).is_some(), allowed);
                assert_eq!(fake.seen().mipmaps, before + usize::from(c.remote && allowed));
                assert!(!c.is_lost());
            };
            check(c, RGBA, RGBA, UNSIGNED_BYTE, true);
            check(c, LUMINANCE_ALPHA, LUMINANCE_ALPHA, UNSIGNED_BYTE, true);
            if webgl2 {
                check(c, SRGB8, RGB, UNSIGNED_BYTE, false);
                check(c, SRGB8_ALPHA8, RGBA, UNSIGNED_BYTE, true);
                check(c, R8_SNORM, RED, BYTE, false);
                check(c, RGBA16F, RGBA, HALF_FLOAT, false);
                c.enable_extension("EXT_color_buffer_float");
                check(c, RGB9_E5, RGB, FLOAT, false);
                check(c, RGB16F, RGB, HALF_FLOAT, false);
                check(c, RGBA16F, RGBA, HALF_FLOAT, true);
                check(c, RGBA32F, RGBA, FLOAT, false);
                c.enable_extension("OES_texture_float_linear");
                check(c, RGBA32F, RGBA, FLOAT, true);
            } else {
                c.enable_extension("OES_texture_half_float");
                c.enable_extension("OES_texture_half_float_linear");
                c.enable_extension("OES_texture_float");
                check(c, RGBA, RGBA, FLOAT, false);
                c.enable_extension("OES_texture_float_linear");
                for format in [RGBA, RGB, LUMINANCE] {
                    for ty in [HALF_FLOAT_OES, FLOAT] {
                        // (A device draws into, and so filters, RGBA floats alone.)
                        let made = !c.remote || format == RGBA;
                        check(c, format, format, ty, made);
                    }
                }
            }
        }
    }
}

#[test]
fn mipmaps_of_an_empty_side_make_nothing() {
    let mut c = Context::new_webgl2(4, 4).unwrap();
    for (target, w, h, d) in [(TEXTURE_2D, 4, 0, 1), (TEXTURE_3D, 4, 4, 0), (TEXTURE_2D_ARRAY, 0, 4, 2)] {
        let t = c.create_texture();
        c.bind_texture(target, t).unwrap();
        c.tex_image(target, 0, RGBA, w, h, d, 0, RGBA, UNSIGNED_BYTE, None, &Unpack::default()).unwrap();
        c.generate_mipmap(target).unwrap();
    }
}

// ----------------------------------------------------- what the device relies on

/// A context capturing `v` of a small program into a buffer of `bytes`.
fn capturing(bytes: usize) -> (Context, Fake, u32) {
    let fake = Fake::default();
    let mut c = Context::new_remote(4, 4, true, Box::new(fake.clone())).unwrap();
    let p = c.create_program();
    let (vs, fs) = SHADERS[2];
    for (kind, source) in [(VERTEX_SHADER, vs), (FRAGMENT_SHADER, fs)] {
        let s = c.create_shader(kind).unwrap();
        c.shader_source(s, source).unwrap();
        c.compile_shader(s).unwrap();
        c.attach_shader(p, s).unwrap();
    }
    c.transform_feedback_varyings(p, vec!["v".into()], 0x8C8C).unwrap();
    c.link_program(p).unwrap();
    assert_eq!(c.program_link_status(p), Ok(true), "{:?}", c.program_info_log(p));
    c.use_program(p).unwrap();
    let block = c.create_buffer();
    c.bind_buffer_range(0x8A11, 0, block, 0, 0).unwrap();
    c.buffer_data_size(0x8A11, 32).unwrap();
    let out = c.create_buffer();
    c.bind_buffer_range(0x8C8E, 0, out, 0, 0).unwrap();
    c.buffer_data_size(0x8C8E, bytes).unwrap();
    (c, fake, p)
}

#[test]
fn feedback_questions_read_the_latest_device_range() {
    use crate::service::buffer_bytes;
    let (mut c, fake, _) = capturing(64);
    let id = c.feedbacks[&c.current_feedback].buffers[0].0;
    assert_eq!(buffer_bytes(&c, id, 5, 9).unwrap(), [0; 4]);
    c.begin_transform_feedback(TRIANGLES).unwrap();
    c.draw_arrays(TRIANGLES, 0, 3).unwrap();
    c.end_transform_feedback().unwrap();
    fake.seen().feedback.insert(id, (0..64).collect());
    assert_eq!(buffer_bytes(&c, id, 5, 9).unwrap(), [5, 6, 7, 8]);
    fake.seen().fail_after = Some(0);
    assert_eq!(buffer_bytes(&c, id, 5, 4), Err(Lost::Refused));
    assert_eq!(buffer_bytes(&c, id, 0, 65), Err(Lost::Refused));
    assert!(buffer_bytes(&c, id, 64, 64).unwrap().is_empty());
    assert!(!c.is_lost());
    assert_eq!(buffer_bytes(&c, id, 0, 4), Err(Lost::Reset));
    assert!(c.is_lost());
}

#[test]
fn a_draw_sees_the_feedback_written_before_it() {
    let (mut c, fake, _) = capturing(256);
    c.begin_transform_feedback(TRIANGLES).unwrap();
    c.draw_arrays(TRIANGLES, 0, 3).unwrap();
    assert_eq!(fake.seen().written_at_draw, [0; 4]);
    c.draw_arrays(TRIANGLES, 0, 3).unwrap();
    assert_eq!(fake.seen().written_at_draw, [48, 0, 0, 0]);
    assert_eq!(c.feedback_primitives(), 2);
}

#[test]
fn feedback_refuses_the_draws_gles_refuses() {
    let (mut c, fake, p) = capturing(1024);
    let elements = c.create_buffer();
    c.bind_buffer(ELEMENT_ARRAY_BUFFER, elements).unwrap();
    c.buffer_data(ELEMENT_ARRAY_BUFFER, &[0, 1, 2]).unwrap();
    c.begin_transform_feedback(TRIANGLES).unwrap();
    for refused in [c.draw_elements(TRIANGLES, 3, UNSIGNED_BYTE, 0), c.draw_elements_instanced(TRIANGLES, 3, UNSIGNED_BYTE, 0, 2), c.draw_arrays(TRIANGLE_STRIP, 0, 3), c.draw_arrays(TRIANGLE_FAN, 0, 3), c.draw_arrays(POINTS, 0, 3)] {
        assert_eq!(refused, Err(Error::InvalidOperation));
    }
    c.use_program(0).unwrap();
    assert_eq!(c.draw_arrays(TRIANGLES, 0, 3), Err(Error::InvalidOperation));
    c.use_program(p).unwrap();
    assert_eq!(fake.seen().draws, 0);
    c.pause_transform_feedback(true).unwrap();
    c.draw_elements(TRIANGLES, 3, UNSIGNED_BYTE, 0).unwrap();
    c.draw_arrays(TRIANGLE_STRIP, 0, 3).unwrap();
    assert_eq!(fake.seen().draws, 2);
}

#[test]
fn the_drawing_buffer_follows_size_channels_and_presents() {
    let fake = Fake::default();
    let mut c = Context::new_remote(4, 4, false, Box::new(fake.clone())).unwrap();
    let mut expected = 1;
    let mut after = |c: &mut Context, more: usize, what: &str, f: &dyn Fn(&mut Context)| {
        f(c);
        expected += more;
        assert_eq!(fake.seen().drawing_buffers, expected, "{what}");
    };
    after(&mut c, 1, "resize", &|c| c.resize(8, 8).unwrap());
    after(&mut c, 1, "same size clears too", &|c| c.resize(8, 8).unwrap());
    after(&mut c, 1, "alpha", &|c| c.set_alpha_channel(false));
    after(&mut c, 0, "alpha again", &|c| c.set_alpha_channel(false));
    after(&mut c, 1, "depth", &|c| c.set_depth_channel(false));
    after(&mut c, 1, "stencil", &|c| c.set_stencil_channel(true));
    after(&mut c, 0, "present of nothing", &|c| c.present_drawing_buffer());
    after(&mut c, 0, "clear", &|c| c.clear(COLOR_BUFFER_BIT).unwrap());
    after(&mut c, 1, "present", &|c| c.present_drawing_buffer());
}

#[test]
fn a_device_that_wants_no_data_gets_none_and_the_same_answers() {
    let fake = Fake::default();
    fake.seen().no_data = true;
    let mut c = Context::new_remote(4, 4, false, Box::new(fake.clone())).unwrap();
    let t = c.create_texture();
    c.bind_texture(TEXTURE_2D, t).unwrap();
    c.tex_image_2d(TEXTURE_2D, 0, RGBA, 2, 2, 0, RGBA, UNSIGNED_BYTE, Some(&[1; 16])).unwrap();
    assert_eq!(fake.seen().pixels, Some(Pixels { format: RGBA, ty: UNSIGNED_BYTE, bytes: Vec::new() }));
    assert_eq!(c.tex_image_2d(TEXTURE_2D, 0, RGBA, 2, 2, 0, RGBA, UNSIGNED_BYTE, Some(&[1; 15])), Err(Error::InvalidOperation));
    c.tex_sub_image_2d(TEXTURE_2D, 0, 0, 0, 1, 1, RGBA, UNSIGNED_BYTE, &[1; 4]).unwrap();
    assert!(fake.seen().pixels.as_ref().unwrap().bytes.is_empty());
    c.tex_image_rgba8(TEXTURE_2D, 0, RGBA, RGBA, UNSIGNED_BYTE, 2, 2, 1, &[1; 16], false, true).unwrap();
    assert!(fake.seen().pixels.as_ref().unwrap().bytes.is_empty());
}

// ------------------------------------------------------------------- uploads

/// What an upload holds, as texels of `fmt`.
fn decoded(fmt: &Format, data: &Pixels) -> Vec<[u32; 4]> {
    data.bytes
        .chunks_exact(format::pixel_bytes(data.format, data.ty))
        .map(|p| match fmt.layout {
            // (Read as one channel and put where the swizzle puts it.)
            Layout::Alpha => {
                let one = Format { layout: Layout::Luminance, ..*fmt };
                [0, 0, 0, format::texel(p, LUMINANCE, data.ty, &one)[0]]
            }
            _ => format::texel(p, data.format, data.ty, fmt),
        })
        .collect()
}
fn same(a: &[[u32; 4]], b: &[[u32; 4]], what: &str) {
    assert_eq!(a.len(), b.len(), "{what}");
    for (i, (a, b)) in a.iter().zip(b).enumerate() {
        for c in 0..4 {
            let nan = |v: u32| f32::from_bits(v).is_nan();
            assert!(a[c] == b[c] || nan(a[c]) && nan(b[c]), "{what}: texel {i} channel {c}: {} ({:#x}) for {} ({:#x})", f32::from_bits(a[c]), a[c], f32::from_bits(b[c]), b[c]);
        }
    }
}

/// Premultiplied client data: the software path keeps the product unrounded,
/// an upload rounds it to the format. Both sides rounded as the format stores.
fn same_to_precision(fmt: &Format, got: &[[u32; 4]], want: &[[u32; 4]], what: &str) {
    if fmt.kind != format::Kind::Float {
        return same(got, want, what);
    }
    assert_eq!(got.len(), want.len(), "{what}");
    for (i, (a, b)) in got.iter().zip(want).enumerate() {
        for c in 0..4 {
            let (x, y) = (f32::from_bits(a[c]), f32::from_bits(b[c]));
            let bits = fmt.bits[c];
            let ok = if a[c] == b[c] {
                true
            } else if fmt.float {
                bits == 16 && x == glsl::builtins::half_to_f32(glsl::builtins::f32_to_half(y))
            } else {
                // Half a step of the format.
                bits > 0 && (x - y).abs() <= 0.5 / ((1u32 << (bits - u8::from(fmt.signed))) - 1) as f32 + 1e-6
            };
            assert!(ok, "{what}: texel {i} channel {c}: {x} for {y}");
        }
    }
}

/// Every (webgl2, internal, format, type) an upload may have.
fn uploads() -> Vec<(bool, u32, u32, u32)> {
    let types = [UNSIGNED_BYTE, BYTE, UNSIGNED_SHORT, SHORT, UNSIGNED_INT, INT, HALF_FLOAT, HALF_FLOAT_OES, FLOAT, UNSIGNED_SHORT_5_6_5, UNSIGNED_SHORT_4_4_4_4, UNSIGNED_SHORT_5_5_5_1, UNSIGNED_INT_2_10_10_10_REV, UNSIGNED_INT_10F_11F_11F_REV, UNSIGNED_INT_5_9_9_9_REV, UNSIGNED_INT_24_8, FLOAT_32_UNSIGNED_INT_24_8_REV];
    let mut out = Vec::new();
    for unsized_ in [RGBA, RGB, LUMINANCE_ALPHA, LUMINANCE, ALPHA] {
        for ty in types {
            let float = matches!(ty, FLOAT | HALF_FLOAT_OES);
            if float || format::resolve(unsized_, unsized_, ty, false).is_ok() {
                out.push((false, unsized_, unsized_, ty));
            }
        }
    }
    for internal in crate::rule_tests::formats() {
        let Some(fmt) = format::sized(internal) else { continue };
        for ty in types {
            if format::resolve(internal, format::client_format(&fmt), ty, true).is_ok() {
                out.push((true, internal, format::client_format(&fmt), ty));
            }
        }
    }
    out
}

/// Client data with finite floats in the float types.
fn client_data(rng: &mut Rng, ty: u32, n: usize) -> Vec<u8> {
    match ty {
        FLOAT => (0..n / 4).flat_map(|_| (rng.below(1000) as f32 / 700.0).to_le_bytes()).collect(),
        FLOAT_32_UNSIGNED_INT_24_8_REV => (0..n / 8).flat_map(|_| [(rng.below(1000) as f32 / 999.0).to_le_bytes(), (rng.next() as u32 & 255).to_le_bytes()].concat()).collect(),
        HALF_FLOAT | HALF_FLOAT_OES => (0..n / 2).flat_map(|_| glsl::builtins::f32_to_half(rng.below(1000) as f32 / 700.0).to_le_bytes()).collect(),
        _ => rng.bytes(n),
    }
}

#[test]
fn uploads_carry_the_software_texels() {
    let mut rng = Rng(0x0123_4567_89ab_cdef);
    let (w, h) = (4u32, 4u32);
    let mut unpacks = Vec::new();
    for alignment in [1, 2, 4, 8] {
        for flip_y in [false, true] {
            for premultiply in [false, true] {
                unpacks.push(Unpack { alignment, flip_y, premultiply, ..Unpack::default() });
                unpacks.push(Unpack { alignment, flip_y, premultiply, row_length: 7, skip_pixels: 2, skip_rows: 1, image_height: 6, skip_images: 1 });
            }
        }
    }
    let formats = uploads();
    let (mut client, mut dom, mut regions) = (0, 0, 0);
    for &(webgl2, internal, format_, ty) in &formats {
        let what = format!("{internal:#x} {format_:#x} {ty:#x}");
        let fake = Fake::default();
        let mut soft = if webgl2 { Context::new_webgl2(1, 1) } else { Context::new(1, 1) }.unwrap();
        let mut remote = Context::new_remote(1, 1, webgl2, Box::new(fake.clone())).unwrap();
        for c in [&mut soft, &mut remote] {
            c.enable_extension("OES_texture_float");
            c.enable_extension("OES_texture_half_float");
        }
        let targets: &[(u32, u32)] = if webgl2 { &[(TEXTURE_2D, 1), (TEXTURE_2D_ARRAY, 2)] } else { &[(TEXTURE_2D, 1)] };
        for &(target, d) in targets {
            let mut ids = [0; 2];
            for (c, id) in [&mut soft, &mut remote].into_iter().zip(&mut ids) {
                *id = c.create_texture();
                c.bind_texture(target, *id).unwrap();
            }
            let level_of = |c: &Context| c.textures[&ids[0]].level(0, 0).unwrap().clone();
            for unpack in &unpacks {
                let what = format!("{what} {target:#x} {unpack:?}");
                let data = client_data(&mut rng, ty, 8 * 16 * 4 * 16);
                let first = soft.tex_image(target, 0, internal, w as i32, h as i32, d as i32, 0, format_, ty, Some(&data), unpack);
                assert_eq!(first, remote.tex_image(target, 0, internal, w as i32, h as i32, d as i32, 0, format_, ty, Some(&data), unpack), "{what}");
                if first.is_err() {
                    continue;
                }
                client += 1;
                let level = level_of(&soft);
                let sent = fake.seen().pixels.clone().unwrap();
                let compare = |got: &[[u32; 4]], want: &[[u32; 4]], what: &str| if unpack.premultiply { same_to_precision(&level.fmt, got, want, what) } else { same(got, want, what) };
                compare(&decoded(&level.fmt, &sent), &level.texels, &what);
                // A region.
                let sub = client_data(&mut rng, ty, 8 * 16 * 4 * 16);
                let first = soft.tex_sub_image(target, 0, 1, 2, 0, 3, 2, 1, format_, ty, &sub, unpack);
                assert_eq!(first, remote.tex_sub_image(target, 0, 1, 2, 0, 3, 2, 1, format_, ty, &sub, unpack), "{what}");
                if first.is_ok() {
                    regions += 1;
                    let level = level_of(&soft);
                    let region: Vec<_> = (0..2usize).flat_map(|y| (0..3usize).map(move |x| (x + 1, y + 2))).map(|(x, y)| level.texels[y * w as usize + x]).collect();
                    let sent = fake.seen().pixels.clone().unwrap();
                    let compare = |got: &[[u32; 4]], want: &[[u32; 4]], what: &str| if unpack.premultiply { same_to_precision(&level.fmt, got, want, what) } else { same(got, want, what) };
                    compare(&decoded(&level.fmt, &sent), &region, &format!("sub {what}"));
                }
            }
            // DOM sources, then regions of them.
            for flip in [false, true] {
                for premultiply in [false, true] {
                    let what = format!("dom {what} {target:#x} flip {flip} premultiply {premultiply}");
                    let data = rng.bytes((w * h * d) as usize * 4);
                    let first = soft.tex_image_rgba8(target, 0, internal, format_, ty, w, h, d, &data, flip, premultiply);
                    assert_eq!(first, remote.tex_image_rgba8(target, 0, internal, format_, ty, w, h, d, &data, flip, premultiply), "{what}");
                    if first.is_err() {
                        continue;
                    }
                    dom += 1;
                    let mut level = level_of(&soft);
                    // The software path keeps a DOM byte in a narrower integer
                    // channel; an upload can only saturate it.
                    let saturate = |t: &mut [u32; 4]| {
                        if internal == RGB10_A2UI {
                            (t[3] = t[3].min(3));
                        }
                    };
                    level.texels.iter_mut().for_each(saturate);
                    same(&decoded(&level.fmt, &fake.seen().pixels.clone().unwrap()), &level.texels, &what);
                    let data = rng.bytes(16);
                    let first = soft.tex_sub_image_rgba8(target, 0, 1, 2, 0, 2, 2, 1, format_, ty, &data, flip, premultiply);
                    assert_eq!(first, remote.tex_sub_image_rgba8(target, 0, 1, 2, 0, 2, 2, 1, format_, ty, &data, flip, premultiply), "{what}");
                    if first.is_ok() {
                        let level = level_of(&soft);
                        let mut region: Vec<_> = [(1, 2), (2, 2), (1, 3), (2, 3)].map(|(x, y): (usize, usize)| level.texels[y * w as usize + x]).to_vec();
                        region.iter_mut().for_each(saturate);
                        same(&decoded(&level.fmt, &fake.seen().pixels.clone().unwrap()), &region, &format!("sub {what}"));
                    }
                }
            }
        }
    }
    eprintln!("{} formats, {client} client uploads, {regions} regions, {dom} DOM uploads", formats.len());
    assert!(client > 2000 && regions > 1000 && dom > 200, "{client} {regions} {dom}");
}

/// EXT_float_blend: only a device without it refuses, and only 32-bit floats.
#[test]
fn a_device_that_cannot_blend_floats_is_never_asked_to() {
    for lacks in [false, true] {
        let fake = if lacks { Fake::without_float_extras() } else { Fake::default() };
        let mut c = Context::new_remote(4, 4, false, Box::new(fake)).unwrap();
        c.enable_extension("OES_texture_float");
        c.enable_extension("OES_texture_half_float");
        let p = c.create_program();
        for (kind, source) in [(VERTEX_SHADER, "void main(){gl_Position=vec4(0.0);}"), (FRAGMENT_SHADER, "precision mediump float;void main(){gl_FragColor=vec4(1.0);}")] {
            let s = c.create_shader(kind).unwrap();
            c.shader_source(s, source).unwrap();
            c.compile_shader(s).unwrap();
            c.attach_shader(p, s).unwrap();
        }
        c.link_program(p).unwrap();
        c.use_program(p).unwrap();
        let f = c.create_framebuffer();
        c.bind_framebuffer(FRAMEBUFFER, f).unwrap();
        for ty in [UNSIGNED_BYTE, HALF_FLOAT_OES, FLOAT] {
            let t = c.create_texture();
            c.bind_texture(TEXTURE_2D, t).unwrap();
            c.tex_image_2d(TEXTURE_2D, 0, RGBA, 4, 4, 0, RGBA, ty, None).unwrap();
            c.framebuffer_texture_2d(FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, t, 0).unwrap();
            for blend in [false, true] {
                c.enable_blend(blend);
                let refused = lacks && blend && ty == FLOAT;
                assert_eq!(c.draw_arrays(POINTS, 0, 1), if refused { Err(Error::InvalidOperation) } else { Ok(()) }, "{ty:#x} {blend} {lacks}");
            }
        }
    }
}
