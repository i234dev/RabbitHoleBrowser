//! Checks the GPU device from a plain command line, also on Android under
//! `adb shell` from /data/local/tmp: no application and no window.
//!
//!     gles_check [directory of name.vert / name.frag pairs]
//!
//! It prints what the driver is, compiles and links every pair, and draws a
//! set of scenes both in software and on the device and compares the pictures.
use rabbithole_webgl::{gl, gles, Context};

const SIZE: u32 = 128;

type Scene = fn(&mut Context) -> Result<(), String>;

fn ok<T>(what: &str, r: Result<T, rabbithole_webgl::Error>) -> Result<T, String> {
    r.map_err(|e| format!("{what}: {e}"))
}

fn program(cx: &mut Context, vertex: &str, fragment: &str) -> Result<u32, String> {
    let p = cx.create_program();
    for (kind, source) in [(gl::VERTEX_SHADER, vertex), (gl::FRAGMENT_SHADER, fragment)] {
        let s = ok("create shader", cx.create_shader(kind))?;
        ok("source", cx.shader_source(s, source))?;
        ok("compile", cx.compile_shader(s))?;
        if !ok("status", cx.shader_compile_status(s))? {
            return Err(format!("compile: {}", ok("log", cx.shader_info_log(s))?));
        }
        ok("attach", cx.attach_shader(p, s))?;
    }
    ok("link", cx.link_program(p))?;
    if !ok("status", cx.program_link_status(p))? {
        return Err(format!("link: {}", ok("log", cx.program_info_log(p))?));
    }
    ok("use", cx.use_program(p))?;
    Ok(p)
}

/// A float array of `size` components per vertex on the attribute `name`.
fn array(cx: &mut Context, p: u32, name: &str, size: u32, values: &[f32]) -> Result<u32, String> {
    let location = ok("location", cx.get_attrib_location(p, name))?;
    let location = u32::try_from(location).map_err(|_| format!("no attribute {name}"))?;
    let b = cx.create_buffer();
    ok("bind", cx.bind_buffer(gl::ARRAY_BUFFER, b))?;
    let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
    ok("data", cx.buffer_data(gl::ARRAY_BUFFER, &bytes))?;
    ok("pointer", cx.vertex_attrib_pointer(location, size, gl::FLOAT, false, 0, 0))?;
    ok("enable", cx.enable_vertex_attrib_array(location, true))?;
    Ok(location)
}

fn color(cx: &mut Context, p: u32, c: [f32; 4]) -> Result<(), String> {
    if let Some(l) = ok("uniform", cx.get_uniform_location(p, "color"))? {
        ok("set", cx.uniform_f32(l, &c))?;
    }
    Ok(())
}

const FLAT_VS: &str = "attribute vec2 p; uniform float z; void main(){ gl_Position = vec4(p, z, 1.0); gl_PointSize = 9.0; }";
const FLAT_FS: &str = "precision mediump float; uniform vec4 color; void main(){ gl_FragColor = color; }";
const TRIANGLE: [f32; 6] = [-0.8, -0.7, 0.9, -0.5, -0.1, 0.85];
const QUAD: [f32; 12] = [-1.0, -1.0, 1.0, -1.0, -1.0, 1.0, -1.0, 1.0, 1.0, -1.0, 1.0, 1.0];

fn flat(cx: &mut Context, vertices: &[f32]) -> Result<u32, String> {
    let p = program(cx, FLAT_VS, FLAT_FS)?;
    array(cx, p, "p", 2, vertices)?;
    cx.clear_color([0.1, 0.2, 0.3, 1.0]);
    ok("clear", cx.clear(gl::COLOR_BUFFER_BIT | gl::DEPTH_BUFFER_BIT))?;
    Ok(p)
}

fn depth_at(cx: &mut Context, p: u32, z: f32) -> Result<(), String> {
    if let Some(l) = ok("uniform", cx.get_uniform_location(p, "z"))? {
        ok("set", cx.uniform_f32(l, &[z]))?;
    }
    Ok(())
}

fn clear(cx: &mut Context) -> Result<(), String> {
    cx.clear_color([0.25, 0.5, 0.75, 1.0]);
    ok("clear", cx.clear(gl::COLOR_BUFFER_BIT))?;
    cx.enable_scissor(true);
    ok("scissor", cx.scissor(16, 8, 40, 30))?;
    cx.clear_color([1.0, 0.0, 0.0, 0.5]);
    ok("clear", cx.clear(gl::COLOR_BUFFER_BIT))
}

fn triangle(cx: &mut Context) -> Result<(), String> {
    let p = flat(cx, &TRIANGLE)?;
    color(cx, p, [1.0, 0.6, 0.2, 1.0])?;
    ok("draw", cx.draw_arrays(gl::TRIANGLES, 0, 3))
}

fn blended(cx: &mut Context) -> Result<(), String> {
    let p = flat(cx, &TRIANGLE)?;
    cx.enable_blend(true);
    ok("func", cx.blend_func(gl::SRC_ALPHA, gl::ONE_MINUS_SRC_ALPHA))?;
    color(cx, p, [1.0, 0.0, 0.0, 0.5])?;
    ok("draw", cx.draw_arrays(gl::TRIANGLES, 0, 3))?;
    color(cx, p, [0.0, 1.0, 0.0, 0.25])?;
    ok("draw", cx.draw_arrays(gl::TRIANGLES, 0, 3))
}

fn depth(cx: &mut Context) -> Result<(), String> {
    let p = flat(cx, &TRIANGLE)?;
    cx.enable_depth_test(true);
    depth_at(cx, p, 0.0)?;
    color(cx, p, [1.0, 1.0, 1.0, 1.0])?;
    ok("draw", cx.draw_arrays(gl::TRIANGLES, 0, 3))?;
    array(cx, p, "p", 2, &QUAD)?;
    depth_at(cx, p, 0.5)?;
    color(cx, p, [0.0, 0.0, 1.0, 1.0])?;
    ok("draw", cx.draw_arrays(gl::TRIANGLES, 0, 6))
}

fn stencil(cx: &mut Context) -> Result<(), String> {
    cx.set_stencil_channel(true);
    let p = flat(cx, &TRIANGLE)?;
    cx.enable_stencil(true);
    let face = [gl::ALWAYS, 1, 0xff, gl::KEEP, gl::KEEP, gl::REPLACE, 0xff];
    cx.stencil_state([face, face]);
    color(cx, p, [1.0, 1.0, 0.0, 1.0])?;
    ok("draw", cx.draw_arrays(gl::TRIANGLES, 0, 3))?;
    let face = [gl::NOTEQUAL, 1, 0xff, gl::KEEP, gl::KEEP, gl::KEEP, 0xff];
    cx.stencil_state([face, face]);
    array(cx, p, "p", 2, &QUAD)?;
    color(cx, p, [0.0, 1.0, 1.0, 1.0])?;
    ok("draw", cx.draw_arrays(gl::TRIANGLES, 0, 6))
}

fn points(cx: &mut Context) -> Result<(), String> {
    let p = flat(cx, &[-0.5, -0.5, 0.0, 0.0, 0.5, 0.25])?;
    color(cx, p, [1.0, 1.0, 1.0, 1.0])?;
    ok("draw", cx.draw_arrays(gl::POINTS, 0, 3))
}

fn lines(cx: &mut Context) -> Result<(), String> {
    let p = flat(cx, &[-0.9, -0.9, 0.9, 0.9, -0.9, 0.5, 0.9, 0.5, 0.0, -0.9, 0.3, 0.9])?;
    color(cx, p, [1.0, 1.0, 1.0, 1.0])?;
    ok("draw", cx.draw_arrays(gl::LINES, 0, 6))
}

const TEXTURE_VS: &str = "attribute vec2 p; varying vec2 uv; void main(){ uv = p * 0.5 + 0.5; gl_Position = vec4(p * 0.9, 0.0, 1.0); }";
const TEXTURE_FS: &str = "precision mediump float; uniform sampler2D s; varying vec2 uv; void main(){ gl_FragColor = texture2D(s, uv); }";

fn checker(cx: &mut Context, filter: u32) -> Result<u32, String> {
    let t = cx.create_texture();
    ok("bind", cx.bind_texture(gl::TEXTURE_2D, t))?;
    let pixels: Vec<u8> = (0..64u32).flat_map(|i| if (i % 8 + i / 8) % 2 == 0 { [255, 40, 40, 255] } else { [40, 40, 255, (i * 4) as u8] }).collect();
    ok("image", cx.tex_image_2d(gl::TEXTURE_2D, 0, gl::RGBA, 8, 8, 0, gl::RGBA, gl::UNSIGNED_BYTE, Some(&pixels)))?;
    for (name, value) in [(gl::TEXTURE_MIN_FILTER, filter), (gl::TEXTURE_MAG_FILTER, filter), (gl::TEXTURE_WRAP_S, gl::CLAMP_TO_EDGE), (gl::TEXTURE_WRAP_T, gl::CLAMP_TO_EDGE)] {
        ok("parameter", cx.tex_parameter_i(gl::TEXTURE_2D, name, value as i32))?;
    }
    Ok(t)
}

fn textured(cx: &mut Context) -> Result<(), String> {
    let p = program(cx, TEXTURE_VS, TEXTURE_FS)?;
    array(cx, p, "p", 2, &QUAD)?;
    checker(cx, gl::NEAREST)?;
    ok("draw", cx.draw_arrays(gl::TRIANGLES, 0, 6))
}

fn filtered(cx: &mut Context) -> Result<(), String> {
    let p = program(cx, TEXTURE_VS, TEXTURE_FS)?;
    array(cx, p, "p", 2, &QUAD)?;
    checker(cx, gl::LINEAR)?;
    ok("draw", cx.draw_arrays(gl::TRIANGLES, 0, 6))
}

/// An incomplete texture samples as opaque black.
fn incomplete(cx: &mut Context) -> Result<(), String> {
    let p = program(cx, TEXTURE_VS, TEXTURE_FS)?;
    array(cx, p, "p", 2, &QUAD)?;
    let t = checker(cx, gl::NEAREST)?;
    ok("bind", cx.bind_texture(gl::TEXTURE_2D, t))?;
    ok("parameter", cx.tex_parameter_i(gl::TEXTURE_2D, gl::TEXTURE_MIN_FILTER, gl::NEAREST_MIPMAP_LINEAR as i32))?;
    ok("draw", cx.draw_arrays(gl::TRIANGLES, 0, 6))
}

fn framebuffer(cx: &mut Context) -> Result<(), String> {
    let target = cx.create_texture();
    ok("bind", cx.bind_texture(gl::TEXTURE_2D, target))?;
    ok("image", cx.tex_image_2d(gl::TEXTURE_2D, 0, gl::RGBA, 64, 64, 0, gl::RGBA, gl::UNSIGNED_BYTE, None))?;
    for (name, value) in [(gl::TEXTURE_MIN_FILTER, gl::NEAREST), (gl::TEXTURE_MAG_FILTER, gl::NEAREST), (gl::TEXTURE_WRAP_S, gl::CLAMP_TO_EDGE), (gl::TEXTURE_WRAP_T, gl::CLAMP_TO_EDGE)] {
        ok("parameter", cx.tex_parameter_i(gl::TEXTURE_2D, name, value as i32))?;
    }
    let f = cx.create_framebuffer();
    ok("bind", cx.bind_framebuffer(gl::FRAMEBUFFER, f))?;
    ok("attach", cx.framebuffer_texture_2d(gl::FRAMEBUFFER, gl::COLOR_ATTACHMENT0, gl::TEXTURE_2D, target, 0))?;
    ok("viewport", cx.viewport(0, 0, 64, 64))?;
    triangle(cx)?;
    ok("bind", cx.bind_framebuffer(gl::FRAMEBUFFER, 0))?;
    ok("viewport", cx.viewport(0, 0, SIZE, SIZE))?;
    let p = program(cx, TEXTURE_VS, TEXTURE_FS)?;
    array(cx, p, "p", 2, &QUAD)?;
    ok("bind", cx.bind_texture(gl::TEXTURE_2D, target))?;
    ok("draw", cx.draw_arrays(gl::TRIANGLES, 0, 6))
}

fn instanced(cx: &mut Context) -> Result<(), String> {
    let p = program(cx, "#version 300 es\nin vec2 p; in vec2 at; void main(){ gl_Position = vec4(p * 0.2 + at, 0.0, 1.0); }",
        "#version 300 es\nprecision mediump float; out vec4 o; void main(){ o = vec4(0.9, 0.8, 0.1, 1.0); }")?;
    let at = array(cx, p, "at", 2, &[-0.6, -0.6, 0.0, 0.0, 0.6, 0.5])?;
    ok("divisor", cx.vertex_attrib_divisor(at, 1))?;
    array(cx, p, "p", 2, &TRIANGLE)?;
    ok("draw", cx.draw_arrays_instanced(gl::TRIANGLES, 0, 3, 3))
}

fn uniform_blocks(cx: &mut Context) -> Result<(), String> {
    let p = program(cx, "#version 300 es\nin vec2 p; void main(){ gl_Position = vec4(p, 0.0, 1.0); }",
        "#version 300 es\nprecision mediump float; layout(std140) uniform U { vec4 a; vec3 b; float c; }; out vec4 o; void main(){ o = vec4(a.rg, b.z * c, 1.0); }")?;
    array(cx, p, "p", 2, &TRIANGLE)?;
    let b = cx.create_buffer();
    ok("bind", cx.bind_buffer(0x8A11, b))?;
    let bytes: Vec<u8> = [0.5f32, 0.25, 0.0, 0.0, 0.0, 0.0, 0.5, 1.5].iter().flat_map(|v| v.to_le_bytes()).collect();
    ok("data", cx.buffer_data(0x8A11, &bytes))?;
    let block = ok("block", cx.uniform_block_index(p, "U"))?;
    ok("binding", cx.uniform_block_binding(p, block, 3))?;
    ok("range", cx.bind_buffer_range(0x8A11, 3, b, 0, 0))?;
    ok("draw", cx.draw_arrays(gl::TRIANGLES, 0, 3))
}

fn draw_buffers(cx: &mut Context) -> Result<(), String> {
    let f = cx.create_framebuffer();
    ok("bind", cx.bind_framebuffer(gl::FRAMEBUFFER, f))?;
    let mut targets = [0; 2];
    for (i, t) in targets.iter_mut().enumerate() {
        *t = cx.create_renderbuffer();
        ok("bind", cx.bind_renderbuffer(gl::RENDERBUFFER, *t))?;
        ok("storage", cx.renderbuffer_storage(gl::RENDERBUFFER, gl::RGBA8, SIZE, SIZE))?;
        ok("attach", cx.framebuffer_renderbuffer(gl::FRAMEBUFFER, gl::COLOR_ATTACHMENT0 + i as u32, gl::RENDERBUFFER, *t))?;
    }
    ok("draw buffers", cx.draw_buffers(&[gl::COLOR_ATTACHMENT0, gl::COLOR_ATTACHMENT0 + 1]))?;
    let p = program(cx, "#version 300 es\nin vec2 p; void main(){ gl_Position = vec4(p, 0.0, 1.0); }",
        "#version 300 es\nprecision mediump float; layout(location=0) out vec4 a; layout(location=1) out vec4 b; void main(){ a = vec4(1.0, 0.0, 0.0, 1.0); b = vec4(0.0, 1.0, 0.0, 1.0); }")?;
    array(cx, p, "p", 2, &TRIANGLE)?;
    ok("draw", cx.draw_arrays(gl::TRIANGLES, 0, 3))?;
    // The second image, brought to the drawing buffer.
    ok("bind", cx.bind_framebuffer(gl::DRAW_FRAMEBUFFER, 0))?;
    ok("read buffer", cx.read_buffer_select(gl::COLOR_ATTACHMENT0 + 1))?;
    let all = [0, 0, SIZE as i32, SIZE as i32];
    ok("blit", cx.blit_framebuffer(all, all, gl::COLOR_BUFFER_BIT, gl::NEAREST))
}

/// Exercise the clock argument at run time, so that a compiler cannot
/// constant-fold the trigonometry.
fn large_angles(cx: &mut Context) -> Result<(), String> {
    let p = program(cx, FLAT_VS, "precision highp float; uniform vec4 color;
        void main(){ vec2 a = sin(color.xy); gl_FragColor = vec4(0.5 + 0.5 * vec3(a, cos(color.z)), 1.0); }")?;
    array(cx, p, "p", 2, &QUAD)?;
    color(cx, p, [366_437.0, -366_437.0, 1_000_000_000.0, 0.0])?;
    ok("draw", cx.draw_arrays(gl::TRIANGLES, 0, 6))
}

/// Same program, texture and unit on both draws. Level two is absent on
/// the left and defined on the right, with a non-mipmapped min filter.
fn texture_bounds(cx: &mut Context) -> Result<(), String> {
    let p = program(cx,
        "#version 300 es\nin vec2 p; void main(){ gl_Position = vec4(p, 0.0, 1.0); }",
        "#version 300 es\nprecision highp float; uniform highp sampler2D s; out vec4 o;
        void main(){ o = vec4(texelFetch(s, ivec2(0), 2).x, float(textureSize(s, 2).x) / 16.0, 0.25, 1.0); }")?;
    array(cx, p, "p", 2, &QUAD)?;
    let t = cx.create_texture();
    ok("bind", cx.bind_texture(gl::TEXTURE_2D, t))?;
    let pixels = vec![255; 64 * 64 * 4];
    ok("base", cx.tex_image_2d(gl::TEXTURE_2D, 0, gl::RGBA, 64, 64, 0, gl::RGBA, gl::UNSIGNED_BYTE, Some(&pixels)))?;
    ok("min", cx.tex_parameter_i(gl::TEXTURE_2D, gl::TEXTURE_MIN_FILTER, gl::NEAREST as i32))?;
    ok("draw", cx.draw_arrays(gl::TRIANGLES, 0, 6))?;
    ok("levels", cx.generate_mipmap(gl::TEXTURE_2D))?;
    cx.enable_scissor(true);
    let half = SIZE / 2;
    ok("right", cx.scissor(half as i32, 0, half, SIZE))?;
    ok("draw", cx.draw_arrays(gl::TRIANGLES, 0, 6))
}

/// Four solid levels. Each step adds 80 to the red component.
fn level_colors(cx: &mut Context) -> Result<u32, String> {
    let t = cx.create_texture();
    ok("bind", cx.bind_texture(gl::TEXTURE_2D, t))?;
    for level in 0..4 {
        let side = 8u32 >> level;
        let pixels = [level as u8 * 80, 0, 0, 255].repeat((side * side) as usize);
        ok("image", cx.tex_image_2d(gl::TEXTURE_2D, level, gl::RGBA, side, side, 0, gl::RGBA, gl::UNSIGNED_BYTE, Some(&pixels)))?;
    }
    let s = cx.create_sampler();
    ok("sampler", cx.bind_sampler(0, s))?;
    ok("nearest", cx.sampler_parameter(s, gl::TEXTURE_MIN_FILTER, 0.0, gl::NEAREST_MIPMAP_NEAREST as i32))?;
    Ok(s)
}

/// The footprint covers 4 texels in x but only 1/8 in y. Software uses
/// the larger distance. Bias and projection move one level in either direction.
fn implicit_mipmaps(cx: &mut Context) -> Result<(), String> {
    let p = program(cx,
        "#version 300 es\nin vec2 p; void main(){ gl_Position = vec4(p, 0.0, 1.0); }",
        "#version 300 es\nprecision highp float; uniform highp sampler2D s; out vec4 o;
        void main(){
            vec2 uv = gl_FragCoord.xy * vec2(0.5, 0.015625);
            o = vec4(texture(s, uv).x, texture(s, uv, 1.0).x,
                     textureProj(s, vec3(uv, 2.0)).x, 1.0);
        }")?;
    array(cx, p, "p", 2, &QUAD)?;
    let s = level_colors(cx)?;
    cx.enable_extension("EXT_texture_filter_anisotropic");
    ok("anisotropy", cx.sampler_parameter(s, 0x84FE, 4.0, 4))?;
    ok("draw", cx.draw_arrays(gl::TRIANGLES, 0, 6))?;
    let pixel = ok("implicit levels", cx.read_pixels(32, 32, 1, 1))?;
    if pixel != [160, 240, 80, 255] {
        return Err(format!("expected levels 2, 3 and 1, got {pixel:?}"));
    }
    Ok(())
}

/// Four solid levels, so the colour identifies the selected image. The
/// right half changes only the bound sampler's filter and clamps.
fn mipmap_choice(cx: &mut Context) -> Result<(), String> {
    let p = program(cx,
        "#version 300 es\nin vec2 p; void main(){ gl_Position = vec4(p, 0.0, 1.0); }",
        "#version 300 es\nprecision highp float; uniform highp sampler2D s; out vec4 o;
        void main(){
            vec2 uv = vec2(0.5);
            o = vec4(textureLod(s, uv, 1.5).x,
                     textureGrad(s, uv, vec2(0.0), vec2(0.5, 0.0)).x,
                     textureProjLod(s, vec3(uv, 1.0), 0.25).x, 1.0);
        }")?;
    array(cx, p, "p", 2, &QUAD)?;
    let s = level_colors(cx)?;
    ok("draw", cx.draw_arrays(gl::TRIANGLES, 0, 6))?;
    ok("linear", cx.sampler_parameter(s, gl::TEXTURE_MIN_FILTER, 0.0, gl::LINEAR_MIPMAP_LINEAR as i32))?;
    ok("clamp", cx.sampler_parameter(s, gl::TEXTURE_MIN_LOD, 0.75, 0))?;
    cx.enable_scissor(true);
    ok("right", cx.scissor((SIZE / 2) as i32, 0, SIZE / 2, SIZE))?;
    ok("draw", cx.draw_arrays(gl::TRIANGLES, 0, 6))
}

/// Page queries compare successive readings. Earlier draws are outside
/// the first interval, and an empty interval must never advance the count.
fn occlusion(cx: &mut Context) -> Result<(), String> {
    let p = flat(cx, &QUAD)?;
    color(cx, p, [0.25, 0.5, 0.75, 1.0])?;
    ok("before query", cx.draw_arrays(gl::TRIANGLES, 0, 6))?;
    let before = cx.samples_passed();
    cx.enable_scissor(true);
    ok("empty", cx.scissor(0, 0, 0, 0))?;
    ok("hidden", cx.draw_arrays(gl::TRIANGLES, 0, 6))?;
    if cx.samples_passed() != before {
        return Err("samples passed through an empty scissor".into());
    }
    cx.enable_scissor(false);
    color(cx, p, [0.75, 0.5, 0.25, 1.0])?;
    ok("visible", cx.draw_arrays(gl::TRIANGLES, 0, 6))?;
    let after = cx.samples_passed();
    if after <= before || cx.samples_passed() != after {
        return Err("wrong occlusion query interval".into());
    }
    Ok(())
}

const SCENES: [(&str, bool, Scene); 19] = [
    ("implicit mipmaps", true, implicit_mipmaps),
    ("occlusion", true, occlusion),
    ("mipmap choice", true, mipmap_choice),
    ("texture bounds", true, texture_bounds),
    ("large angles", false, large_angles),
    ("clear", false, clear),
    ("triangle", false, triangle),
    ("textured", false, textured),
    ("filtered", false, filtered),
    ("incomplete", false, incomplete),
    ("blended", false, blended),
    ("framebuffer", false, framebuffer),
    ("depth", false, depth),
    ("stencil", false, stencil),
    ("points", false, points),
    ("lines", false, lines),
    ("instanced", true, instanced),
    ("uniform blocks", true, uniform_blocks),
    ("draw buffers", true, draw_buffers),
];

#[derive(Default)]
struct Difference {
    max: [u8; 4],
    over_one: usize,
    over_two: usize,
    /// Of `over_two`, those not next to an edge of the software picture.
    away: usize,
}

/// Compares two RGBA8 pictures. A pixel is on an edge when the software
/// picture changes by more than 8 levels within one pixel of it.
fn compare(software: &[u8], device: &[u8], width: usize) -> Difference {
    let mut d = Difference::default();
    let height = software.len() / 4 / width.max(1);
    let at = |x: usize, y: usize| &software[(y * width + x) * 4..][..4];
    for y in 0..height {
        for x in 0..width {
            let i = (y * width + x) * 4;
            let mut worst = 0;
            for c in 0..4 {
                let delta = software[i + c].abs_diff(device[i + c]);
                d.max[c] = d.max[c].max(delta);
                worst = worst.max(delta);
            }
            d.over_one += (worst > 1) as usize;
            if worst <= 2 {
                continue;
            }
            d.over_two += 1;
            let edge = (y.saturating_sub(1)..(y + 2).min(height))
                .any(|ny| (x.saturating_sub(1)..(x + 2).min(width)).any(|nx| (0..4).any(|c| at(nx, ny)[c].abs_diff(at(x, y)[c]) > 8)));
            d.away += !edge as usize;
        }
    }
    d
}

fn run(scene: Scene, webgl2: bool, device: bool) -> Result<Vec<u8>, String> {
    let mut cx = if device {
        gles::context(SIZE, SIZE, webgl2, gles::Options { allow_shortfalls: true, ..gles::Options::default() })?
    } else {
        ok("context", if webgl2 { Context::new_webgl2(SIZE, SIZE) } else { Context::new(SIZE, SIZE) })?
    };
    scene(&mut cx)?;
    ok("picture", cx.picture())
}

fn shaders(directory: &str) -> Result<usize, String> {
    let mut names: Vec<_> = std::fs::read_dir(directory)
        .map_err(|e| format!("{directory}: {e}"))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "vert"))
        .collect();
    names.sort();
    let mut compiler = gles::Compiler::new()?;
    let mut refused = 0;
    for vertex in &names {
        let fragment = vertex.with_extension("frag");
        let read = |p: &std::path::Path| std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()));
        if let Err(log) = compiler.check(&read(vertex)?, &read(&fragment)?) {
            refused += 1;
            println!("REFUSED {}: {log}", vertex.display());
        }
    }
    println!("shaders: {} pairs, {refused} refused", names.len());
    Ok(refused)
}

fn main() {
    let probe = match gles::probe() {
        Ok(p) => p,
        Err(e) => {
            println!("{e}");
            std::process::exit(2);
        }
    };
    print!("{probe}");
    let short = probe.shortfalls();
    println!("serves the advertised limits: {}", if short.is_empty() { "yes".into() } else { short.join(", ") });
    let mut failures = 0;
    if let Some(directory) = std::env::args().nth(1) {
        failures += shaders(&directory).unwrap_or_else(|e| {
            println!("shaders: {e}");
            1
        });
    }
    println!("scene: max difference RGBA, pixels over 1, over 2, over 2 away from edges");
    for (name, webgl2, scene) in SCENES {
        match (run(scene, webgl2, false), run(scene, webgl2, true)) {
            (Ok(software), Ok(device)) if software.len() == device.len() => {
                let d = compare(&software, &device, SIZE as usize);
                println!("{name}: {:?}, {}, {}, {}", d.max, d.over_one, d.over_two, d.away);
                failures += (d.away > 0) as usize;
            }
            (software, device) => {
                failures += 1;
                println!("{name}: software {:?}, device {:?}", software.map(|p| p.len()), device.map(|p| p.len()));
            }
        }
    }
    println!("{failures} failures");
    std::process::exit((failures != 0) as i32);
}
