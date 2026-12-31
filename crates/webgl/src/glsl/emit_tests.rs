//! The emitted text is fed back through our own front end and drawn by the
//! software rasteriser: it must give the pixels of the original, bit for bit.
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, Ordering};

use super::*;
use crate::{gl, glsl, program, Context};

const EXTENSIONS: [(&str, &str); 4] = [
    ("OES_standard_derivatives", "GL_OES_standard_derivatives"),
    ("EXT_shader_texture_lod", "GL_EXT_shader_texture_lod"),
    ("EXT_frag_depth", "GL_EXT_frag_depth"),
    ("WEBGL_draw_buffers", "GL_EXT_draw_buffers"),
];
const SIDE: u32 = 6;

fn limits() -> glsl::Limits {
    glsl::Limits {
        draw_buffers: 4,
        for_translation: true,
        extensions: EXTENSIONS.iter().map(|(_, g)| g.to_string()).collect(),
        ..glsl::Limits::default()
    }
}

fn link(vs: &str, fs: &str, feedback: &[&str]) -> Result<Executable, String> {
    let v = glsl::compile(vs, true, 300, &limits()).map_err(|e| format!("vertex: {e}\n{vs}"))?;
    let f = glsl::compile(fs, false, 300, &limits()).map_err(|e| format!("fragment: {e}\n{fs}"))?;
    let mut next = 1;
    let mut e = program::link(v, f, &BTreeMap::new(), &mut next, 15).map_err(|e| format!("link: {e}\n{vs}\n{fs}"))?;
    let names: Vec<String> = feedback.iter().map(|s| s.to_string()).collect();
    e.feedback = program::feedback_layout(&e, &names)?;
    Ok(e)
}

/// Writes every emitted pair to `RH_EMIT_DUMP`, for a driver compiler.
fn dump(em: &Emitted) {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    if let Some(dir) = std::env::var_os("RH_EMIT_DUMP") {
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).unwrap();
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        std::fs::write(dir.join(format!("{n:03}.vert")), &em.vertex).unwrap();
        std::fs::write(dir.join(format!("{n:03}.frag")), &em.fragment).unwrap();
    }
}

fn translate(vs: &str, fs: &str, feedback: &[&str], limit: u32) -> Result<(Executable, Emitted), String> {
    let e = link(vs, fs, feedback)?;
    let em = with_loop_limit(&e, limit)?;
    dump(&em);
    Ok((e, em))
}

fn floats(data: &[f32]) -> Vec<u8> {
    data.iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// A repeatable spread of values in [0, 1].
fn spread(a: usize, b: usize) -> f32 {
    ((a * 37 + b * 11 + 5) % 17) as f32 / 16.0
}

/// How to reach one program's inputs.
struct Inputs {
    translated: bool,
    vs: String,
    fs: String,
    /// By index in the original's `Executable::uniforms`.
    uniforms: Vec<String>,
    /// By index in the original's `Executable::blocks`.
    blocks: Vec<String>,
    feedback: Vec<String>,
}

fn textures(c: &mut Context) {
    let texel = |unit: u32, n: usize| -> Vec<u8> { (0..n * 4).map(|i| ((i * 29 + unit as usize * 53 + 7) % 256) as u8).collect() };
    let nearest = |c: &mut Context, target: u32, levels: bool| {
        c.tex_parameter_i(target, gl::TEXTURE_MIN_FILTER, if levels { gl::NEAREST_MIPMAP_NEAREST } else { gl::NEAREST } as i32).unwrap();
        c.tex_parameter_i(target, gl::TEXTURE_MAG_FILTER, gl::NEAREST as i32).unwrap();
    };
    for unit in [0u32, 7, 8, 9] {
        c.active_texture(gl::TEXTURE0 + unit).unwrap();
        let t = c.create_texture();
        c.bind_texture(gl::TEXTURE_2D, t).unwrap();
        for level in 0..3u32 {
            let side = 4 >> level;
            c.tex_image_2d(gl::TEXTURE_2D, level as i32, gl::RGBA, side, side, 0, gl::RGBA, gl::UNSIGNED_BYTE, Some(&texel(unit + level, (side * side) as usize))).unwrap();
        }
        nearest(c, gl::TEXTURE_2D, true);
    }
    c.active_texture(gl::TEXTURE0 + 1).unwrap();
    let t = c.create_texture();
    c.bind_texture(gl::TEXTURE_CUBE_MAP, t).unwrap();
    for face in 0..6 {
        c.tex_image_2d(gl::TEXTURE_CUBE_MAP_POSITIVE_X + face, 0, gl::RGBA, 2, 2, 0, gl::RGBA, gl::UNSIGNED_BYTE, Some(&texel(face, 4))).unwrap();
    }
    nearest(c, gl::TEXTURE_CUBE_MAP, false);
    for (unit, target) in [(2u32, gl::TEXTURE_3D), (3, gl::TEXTURE_2D_ARRAY)] {
        c.active_texture(gl::TEXTURE0 + unit).unwrap();
        let t = c.create_texture();
        c.bind_texture(target, t).unwrap();
        c.tex_storage(target, 1, gl::RGBA8, 2, 2, 2).unwrap();
        c.tex_sub_image(target, 0, 0, 0, 0, 2, 2, 2, gl::RGBA, gl::UNSIGNED_BYTE, &texel(unit, 8), &Default::default()).unwrap();
        nearest(c, target, false);
    }
    // Depth for shadow samplers, integers for the integer ones.
    for (unit, internal, format, kind, data) in [
        (4u32, gl::DEPTH_COMPONENT32F, gl::DEPTH_COMPONENT, gl::FLOAT, floats(&[0.1, 0.4, 0.6, 0.9])),
        (5, gl::RGBA8I, gl::RGBA_INTEGER, gl::BYTE, texel(5, 4)),
        (6, gl::RGBA8UI, gl::RGBA_INTEGER, gl::UNSIGNED_BYTE, texel(6, 4)),
    ] {
        c.active_texture(gl::TEXTURE0 + unit).unwrap();
        let t = c.create_texture();
        c.bind_texture(gl::TEXTURE_2D, t).unwrap();
        c.tex_storage(gl::TEXTURE_2D, 1, internal, 2, 2, 1).unwrap();
        c.tex_sub_image_2d(gl::TEXTURE_2D, 0, 0, 0, 2, 2, format, kind, &data).unwrap();
        nearest(c, gl::TEXTURE_2D, false);
        if unit == 4 {
            c.tex_parameter_i(gl::TEXTURE_2D, gl::TEXTURE_COMPARE_MODE, gl::COMPARE_REF_TO_TEXTURE as i32).unwrap();
        }
    }
}

fn uniforms(c: &mut Context, p: u32, e: &Executable, names: &[String], translated: bool) {
    for (i, slot) in e.uniforms.iter().enumerate() {
        let Some(location) = c.get_uniform_location(p, &names[i]).unwrap() else {
            // A member of a structure with samplers that no statement reads is
            // declared by itself and so not active: a driver gives -1 as well.
            assert!(slot.name.contains('.'), "no uniform {} for {}", names[i], slot.name);
            continue;
        };
        let n = slot.size as usize;
        let t = &slot.ty;
        match t.base {
            Base::Matrix(cols, rows) => {
                let cells = cols as usize * rows as usize;
                let values: Vec<f32> = (0..n * cells).map(|k| if (k % cells) % (rows as usize + 1) == 0 { 1.0 } else { spread(i, k) / 4.0 }).collect();
                c.uniform_matrix(location, cols, rows, false, &values).unwrap();
            }
            Base::Vector(kind, width) => {
                let values: Vec<f64> = (0..n * width as usize)
                    .map(|k| match kind {
                        Scalar::Float => spread(i, k) as f64,
                        Scalar::Bool => ((i + k) % 2) as f64,
                        _ => ((i + k) % 3 + 1) as f64,
                    })
                    .collect();
                let kind = match kind {
                    Scalar::Float => gl::FLOAT,
                    Scalar::Uint => gl::UNSIGNED_INT,
                    _ => gl::INT,
                };
                c.uniform_values(location, width as u32, kind, &values).unwrap();
            }
            Base::Sampler { dim, shadow, result } => {
                let values: Vec<f64> = (0..n)
                    .map(|k| match (dim, shadow, result) {
                        (_, true, _) => 4.0,
                        (_, _, Scalar::Int) => 5.0,
                        (_, _, Scalar::Uint) => 6.0,
                        (SamplerDim::D2, ..) => [0.0, 7.0, 8.0, 9.0][k % 4],
                        (SamplerDim::Cube, ..) => 1.0,
                        (SamplerDim::D3, ..) => 2.0,
                        (SamplerDim::D2Array, ..) => 3.0,
                    })
                    .collect();
                c.uniform_values(location, 1, gl::INT, &values).unwrap();
                if translated {
                    if let Some(at) = c.get_uniform_location(p, &sampler_state(&names[i])).unwrap() {
                        let slot = crate::texture::sampler_slot(t);
                        let state: Vec<_> = values.iter().flat_map(|&unit| {
                            let binding = c.device_sampling(unit as u32, slot);
                            crate::texture::Sampling::uniform(binding.as_ref())
                        }).collect();
                        c.uniform_f32_components(at, 4, &state).unwrap();
                    }
                }
            }
            _ => panic!("uniform of type {t}"),
        }
    }
}

fn uniform_blocks(c: &mut Context, p: u32, e: &Executable, names: &[String]) {
    let mut binding = 0;
    for (i, block) in e.blocks.iter().enumerate() {
        let index = c.uniform_block_index(p, &names[i]).unwrap();
        assert_ne!(index, u32::MAX, "no block {}", names[i]);
        c.uniform_block_binding(p, index, binding).unwrap();
        for instance in 0..block.instances {
            let mut data = vec![0u8; block.data_size as usize];
            for (m, member) in block.members.iter().enumerate() {
                let (columns, rows) = match member.ty.base {
                    Base::Matrix(c, r) if member.row_major => (r as u32, c as u32),
                    Base::Matrix(c, r) => (c as u32, r as u32),
                    Base::Vector(_, n) => (1, n as u32),
                    _ => (1, 1),
                };
                for element in 0..member.size {
                    for column in 0..columns {
                        for row in 0..rows {
                            let at = (member.offset + element * member.array_stride + column * member.matrix_stride + row * 4) as usize;
                            let k = (instance * 7 + element * 5 + column * 3 + row) as usize;
                            let value = match member.ty.scalar_kind() {
                                Some(Scalar::Int | Scalar::Uint) => ((m + k) % 3 + 1) as u32,
                                Some(Scalar::Bool) => ((m + k) % 2) as u32,
                                _ => spread(i + m, k).to_bits(),
                            };
                            data[at..at + 4].copy_from_slice(&value.to_le_bytes());
                        }
                    }
                }
            }
            let b = c.create_buffer();
            c.bind_buffer_range(0x8A11, binding, b, 0, 0).unwrap();
            c.buffer_data(0x8A11, &data).unwrap();
            binding += 1;
        }
    }
}

fn attributes(c: &mut Context, e: &Executable) {
    const QUAD: [[f32; 2]; 6] = [[-1., -1.], [1., -1.], [-1., 1.], [-1., 1.], [1., -1.], [1., 1.]];
    // The position: the attribute named like one, else the first.
    let first = e.attributes.iter().find(|a| a.name.contains("pos")).map(|a| a.location).or_else(|| e.attributes.iter().map(|a| a.location).min());
    for a in &e.attributes {
        let rows = a.ty.rows() as u32;
        for column in 0..program::attribute_slots(&a.ty) {
            let location = a.location + column;
            let kind = a.ty.scalar_kind().unwrap_or(Scalar::Float);
            let b = c.create_buffer();
            c.bind_buffer(gl::ARRAY_BUFFER, b).unwrap();
            if matches!(kind, Scalar::Int | Scalar::Uint) {
                let data: Vec<u8> = (0..6 * rows).flat_map(|k| ((k + location) % 4).to_le_bytes()).collect();
                c.buffer_data(gl::ARRAY_BUFFER, &data).unwrap();
                let kind = if kind == Scalar::Int { gl::INT } else { gl::UNSIGNED_INT };
                c.vertex_attrib_i_pointer(location, rows, kind, 0, 0).unwrap();
            } else {
                let mut data = Vec::new();
                for (v, corner) in QUAD.iter().enumerate() {
                    for k in 0..rows as usize {
                        data.push(match k {
                            0 | 1 if Some(a.location) == first && column == 0 => corner[k],
                            2 if Some(a.location) == first && column == 0 => 0.0,
                            3 if Some(a.location) == first && column == 0 => 1.0,
                            _ => spread(location as usize, v * 4 + k),
                        });
                    }
                }
                c.buffer_data(gl::ARRAY_BUFFER, &floats(&data)).unwrap();
                c.vertex_attrib_pointer(location, rows, gl::FLOAT, false, 0, 0).unwrap();
            }
            c.enable_vertex_attrib_array(location, true).unwrap();
        }
    }
}

/// Draws one program and returns every bit it produced.
fn run(e: &Executable, inputs: &Inputs, points: bool) -> Vec<u8> {
    let mut c = Context::new_webgl2(SIDE, SIDE).unwrap();
    for (name, _) in EXTENSIONS {
        c.enable_extension(name);
    }
    c.enable_extension("EXT_color_buffer_float");
    let p = c.create_program();
    for (kind, source) in [(gl::VERTEX_SHADER, &inputs.vs), (gl::FRAGMENT_SHADER, &inputs.fs)] {
        let s = c.create_shader(kind).unwrap();
        c.shader_source(s, source).unwrap();
        c.compile_shader(s).unwrap();
        assert!(c.shader_compile_status(s).unwrap(), "{}\n{source}", c.shader_info_log(s).unwrap());
        c.attach_shader(p, s).unwrap();
    }
    if !inputs.feedback.is_empty() {
        c.transform_feedback_varyings(p, inputs.feedback.clone(), 0x8C8C).unwrap();
    }
    c.link_program(p).unwrap();
    assert!(c.program_link_status(p).unwrap(), "{}\n{}\n{}", c.program_info_log(p).unwrap(), inputs.vs, inputs.fs);
    c.use_program(p).unwrap();
    textures(&mut c);
    uniforms(&mut c, p, e, &inputs.uniforms, inputs.translated);
    uniform_blocks(&mut c, p, e, &inputs.blocks);
    attributes(&mut c, e);

    // One target per draw buffer, of the output's own kind, so that nothing is
    // rounded; and a depth buffer half way.
    let framebuffer = c.create_framebuffer();
    c.bind_framebuffer(gl::FRAMEBUFFER, framebuffer).unwrap();
    c.active_texture(gl::TEXTURE0 + 15).unwrap();
    let mut buffers = [gl::NONE; 4];
    for (i, kind) in e.output_kinds.iter().enumerate() {
        let Some(kind) = kind else { continue };
        let internal = match kind {
            Scalar::Int => gl::RGBA32I,
            Scalar::Uint => gl::RGBA32UI,
            _ => gl::RGBA32F,
        };
        let t = c.create_texture();
        c.bind_texture(gl::TEXTURE_2D, t).unwrap();
        c.tex_storage(gl::TEXTURE_2D, 1, internal, SIDE as i32, SIDE as i32, 1).unwrap();
        c.framebuffer_texture_2d(gl::FRAMEBUFFER, gl::COLOR_ATTACHMENT0 + i as u32, gl::TEXTURE_2D, t, 0).unwrap();
        buffers[i] = gl::COLOR_ATTACHMENT0 + i as u32;
    }
    c.bind_texture(gl::TEXTURE_2D, 0).unwrap();
    let depth = c.create_renderbuffer();
    c.bind_renderbuffer(gl::RENDERBUFFER, depth).unwrap();
    c.renderbuffer_storage(gl::RENDERBUFFER, gl::DEPTH_COMPONENT24, SIDE, SIDE).unwrap();
    c.framebuffer_renderbuffer(gl::FRAMEBUFFER, gl::DEPTH_ATTACHMENT, gl::RENDERBUFFER, depth).unwrap();
    c.draw_buffers(&buffers).unwrap();
    c.clear_depth(0.75);
    c.clear(gl::DEPTH_BUFFER_BIT).unwrap();
    c.enable_depth_test(true);
    c.depth_func(gl::LEQUAL).unwrap();

    let mut feedback = 0;
    if !inputs.feedback.is_empty() {
        let size: usize = e.feedback.iter().map(|v| v.cells as usize * 4).sum::<usize>() * 6;
        feedback = c.create_buffer();
        c.bind_buffer_range(0x8C8E, 0, feedback, 0, 0).unwrap();
        c.buffer_data_size(0x8C8E, size).unwrap();
        c.begin_transform_feedback(if points { gl::POINTS } else { gl::TRIANGLES }).unwrap();
    }
    c.draw_arrays(if points { gl::POINTS } else { gl::TRIANGLES }, 0, 6).unwrap();
    let mut out = Vec::new();
    if feedback != 0 {
        c.end_transform_feedback().unwrap();
        c.bind_buffer(0x8C8E, feedback).unwrap();
        let size: usize = e.feedback.iter().map(|v| v.cells as usize * 4).sum::<usize>() * 6;
        out.extend(c.get_buffer_sub_data(0x8C8E, 0, size).unwrap());
    }
    for (i, b) in buffers.iter().enumerate() {
        if *b == gl::NONE {
            continue;
        }
        c.read_buffer_select(gl::COLOR_ATTACHMENT0 + i as u32).unwrap();
        out.extend(c.read_pixels_wide(0, 0, SIDE, SIDE).unwrap());
    }
    out.extend(c.samples_passed().to_le_bytes());
    out
}

/// [`compare`] for a case that must draw something.
fn same(vs: &str, fs: &str, feedback: &[&str], limit: u32) -> Emitted {
    let (em, samples) = compare(vs, fs, feedback, limit);
    assert!(samples > 0, "nothing was drawn\n{vs}\n{fs}");
    em
}

/// Draws the original and its translation and compares every bit. Also gives
/// the fragments that passed in the triangle draw.
fn compare(vs: &str, fs: &str, feedback: &[&str], limit: u32) -> (Emitted, u64) {
    let (e, em) = translate(vs, fs, feedback, limit).unwrap_or_else(|err| panic!("{err}\n{vs}\n{fs}"));
    let original = Inputs {
        translated: false,
        vs: vs.into(),
        fs: fs.into(),
        uniforms: e.uniforms.iter().map(|s| s.base_name.clone()).collect(),
        blocks: e.blocks.iter().map(|b| b.name.clone()).collect(),
        feedback: feedback.iter().map(|s| s.to_string()).collect(),
    };
    assert_eq!(em.uniforms.iter().map(|u| u.1).collect::<Vec<_>>(), (0..e.uniforms.len()).collect::<Vec<_>>());
    let translated = Inputs {
        translated: true,
        vs: em.vertex.clone(),
        fs: em.fragment.clone(),
        uniforms: em.uniforms.iter().map(|u| u.0.clone()).collect(),
        blocks: em.blocks.iter().map(|b| b.0.clone()).collect(),
        feedback: em.feedback.clone(),
    };
    let mut samples = 0;
    for points in [false, true] {
        let a = run(&e, &original, points);
        let b = run(&e, &translated, points);
        assert_eq!(a.len(), b.len());
        if let Some(at) = a.iter().zip(&b).position(|(x, y)| x != y) {
            panic!("byte {at} differs (points: {points})\n{vs}\n{fs}\n{}\n{}", em.vertex, em.fragment);
        }
        if !points {
            samples = u64::from_le_bytes(a[a.len() - 8..].try_into().unwrap());
        }
    }
    (em, samples)
}

const VS1: &str = "attribute vec4 zqpos; varying vec2 zquv; void main(){ gl_Position=zqpos; gl_PointSize=2.0; zquv=zqpos.xy*0.5+0.5; }";
const VS3: &str = "#version 300 es\nlayout(location=0) in vec4 zqpos; out vec2 zquv; void main(){ gl_Position=zqpos; gl_PointSize=2.0; zquv=zqpos.xy*0.5+0.5; }";
const FS3: &str = "#version 300 es\nprecision highp float; precision highp int; in vec2 zquv; out vec4 zqout; ";

/// A WebGL 1 fragment shader after the common head.
fn one(body: &str) -> Emitted {
    same(VS1, &format!("precision mediump float; varying vec2 zquv; {body}"), &[], LOOP_LIMIT)
}
fn three(body: &str) -> Emitted {
    same(VS3, &format!("{FS3}{body}"), &[], LOOP_LIMIT)
}

#[test]
fn statements_and_functions() {
    one("struct Zqs { float zqa; vec3 zqb[2]; }; uniform Zqs zqu; uniform Zqs zqv[2];
         float zqf(const in float a, out float b, inout vec2 c) { b = a * 2.0; c.yx += vec2(1.0, 2.0); return a + c.x; }
         float zqg(float a) { if (a > 0.5) return 1.0; else if (a > 0.25) return 0.5; else if (a > 0.1) { return 0.25; } return 0.125; }
         void zqn(out float never) {}
         float zqglobal = zqu.zqa * 2.0; float zqunset; vec4 zqlater;
         void main(){ float b; vec2 c = zquv; float q = zqf(zquv.x, b, c); float d = 1.0, e = d + 1.0; float n = 3.0; zqn(n);
           vec3 v = zqu.zqb[1] + zqv[1].zqb[0]; v.zx = v.xz * 0.5; v.zyx.x += 0.1;
           for (int i = 0; i < 4; i++) { if (i == 1) continue; if (i == 3) break; q += float(i); }
           gl_FragColor = vec4(q + b + e + zqglobal + zqunset + n, c + v.xy, v.z) * 0.125 + zqlater + zqg(zquv.y); }");
    three("struct Zqin { int zqi; bool zqb; }; struct Zqout { Zqin zqn[2]; mat2 zqm; float zqlong[20]; };
         const float zqtable[5] = float[5](0.5, -0.0, 1.0e-42, 3.0e38, 1.0);
         const Zqin zqconst = Zqin(3, true);
         uniform int zqk; uniform Zqout zqu;
         Zqout zqmake(float a) { Zqout o; o.zqm = mat2(a); o.zqn[1] = zqconst; o.zqlong[19] = a; return o; }
         float[3] zqarr(float a[3]) { a[1] += 1.0; return a; }
         float zqnone(float a) { }
         void main(){ float a[3] = float[3](1.0, 2.0, 3.0); float big[40]; big[zqk] = 1.0;
           float r[3] = zqarr(a); Zqout o = zqmake(zquv.x); Zqout p = o; bool eq = o == p && r != a;
           int i = 0; while (i < 3) { i++; } do { i += 2; } while (i < 9);
           int w = 0; while (bool more = w < 3) { w++; if (!more) break; }
           float s = 0.0;
           for (int j = 0, k = 2; j < k; ++j) { s += 1.0; }
           switch (zqk) { case 1: float t = 2.0; s += t; case 2: t = 3.0; s += t; break; case 3: s = 9.0; break; default: s -= 1.0; }
           uint u = 7u; switch (u) { case 7u: s += 0.5; break; }
           zqout = vec4(float(i + w) + s, r[1] + big[2] + o.zqm[0].x + p.zqlong[19], eq ? float(o.zqn[1].zqi) : 0.0, zqtable[zqk] + zqtable[zqk + 40] + zqnone(1.0) + float(zqu.zqn[1].zqi) + zqu.zqm[1][0]); }");
    three("out vec4 zqother[2]; void main(){ zqother[0] = vec4(1.0); }"
        .replace("out vec4 zqother[2];", "")
        .as_str()
        .replace("zqother[0] = vec4(1.0);", "vec3 v = vec3(zquv, 1.0); float f = 2.0; f.x += 1.0; zqout = vec4(f.xxx + v, (v.x, v.y));")
        .as_str());
}

#[test]
fn indices_are_clamped() {
    let em = one("uniform int zqi; uniform float zqa[4]; uniform vec4 zqv; uniform mat3 zqm;
         void main(){ int big = zqi * 100; int neg = -big; float l[3]; l[0]=0.1; l[1]=0.2; l[2]=0.3; int n = 0;
           l[big] += 1.0; l[neg] += 2.0; vec3 v = vec3(1.0,2.0,3.0); v[big] = 7.0; mat3 m = zqm; m[neg][big] = 5.0;
           int j = 0; l[j++] += 1.0;
           gl_FragColor = vec4(l[0]+l[1]+l[2]+float(j)+zqa[big]+zqa[neg], v.x+v.y*10.0+v.z*100.0, m[0][2]+zqm[big][neg]+zqv[big], zqv.wzy[big] + zqv.xy[neg]); }");
    assert!(em.fragment.contains("clamp("), "{}", em.fragment);
    // Writes through an indexed swizzle. Not compared with the original: our
    // code generator loses them (it writes a temporary).
    let (color, _) = evaluate("precision highp float; uniform int zqi; void main(){ vec3 v = vec3(1.0, 2.0, 3.0); v.zx[zqi + 9] = 8.0; v.zyx[zqi - 9] += 0.5; gl_FragColor = vec4(v, 1.0); }", LOOP_LIMIT);
    assert_eq!(color, [8.0, 2.0, 3.5, 1.0]);
    let em = three("uniform uint zqi; uniform uint zqa[4]; void main(){ uint l[3] = uint[3](0u, 0u, 0u); l[zqi * 100u] = 3u; l[0u] += 1u; zqout = vec4(float(l[0]), float(l[2]), float(l[zqi - 5u]), float(zqa[zqi * 9u])); }");
    assert!(em.fragment.contains("min("), "{}", em.fragment);
}

#[test]
fn every_builtin() {
    let mut body = String::from("uniform vec4 zqa; uniform vec4 zqb; uniform vec4 zqc; uniform mat3 zqm; uniform ivec4 zqi; uniform uvec4 zqu;
        void main(){ vec4 a = zqa + vec4(zquv, 0.1, 0.2); vec4 b = zqb + 0.5; vec4 c = zqc; vec4 s = vec4(0.0); bvec4 t; int k = 0;\n");
    for f in ["radians", "degrees", "sin", "cos", "tan", "asin", "acos", "atan", "sinh", "cosh", "tanh", "asinh", "acosh", "atanh", "exp", "log", "exp2", "log2", "sqrt", "inversesqrt", "abs", "sign", "floor", "trunc", "round", "roundEven", "ceil", "fract", "normalize", "dFdx", "dFdy", "fwidth"] {
        body.push_str(&format!("s = s * 0.5 + {f}(a.xyz).xyzx;\n"));
    }
    for f in ["pow", "atan", "mod", "min", "max", "step", "reflect"] {
        body.push_str(&format!("s = s * 0.5 + {f}(a, b);\n"));
    }
    for f in ["clamp", "mix", "smoothstep", "faceforward"] {
        body.push_str(&format!("s = s * 0.5 + {f}(a, b, c);\n"));
    }
    for f in ["lessThan", "lessThanEqual", "greaterThan", "greaterThanEqual", "equal", "notEqual"] {
        body.push_str(&format!("t = {f}(a, b); s += vec4(t) + vec4(not(t)); k += int(any(t)) + int(all(t));\n"));
    }
    body.push_str("s += mod(a, b.x) + min(a, b.y) + max(a, b.z) + clamp(a, 0.1, 0.4) + mix(a, b, c.x) + mix(a, b, t) + step(0.5, a) + smoothstep(0.2, 0.8, a);
        s += vec4(length(a), distance(a, b), dot(a, b), refract(a.xy, b.xy, 0.7).x); s.xyz += cross(a.xyz, b.xyz);
        s += vec4(isnan(a)) + vec4(isinf(a / 0.0));
        ivec4 bits = floatBitsToInt(a); uvec4 ub = floatBitsToUint(b); s += intBitsToFloat(bits) + uintBitsToFloat(ub);
        s.xy += unpackSnorm2x16(packSnorm2x16(a.xy)) + unpackUnorm2x16(packUnorm2x16(a.zw)) + unpackHalf2x16(packHalf2x16(b.xy));
        mat3 n = matrixCompMult(zqm, zqm) + outerProduct(a.xyz, b.xyz) + transpose(zqm) + inverse(zqm); s.xyz += n * a.xyz + a.xyz * n; s.w += determinant(zqm);
        mat2x3 r = mat2x3(a, b.xy); mat3x2 q = transpose(r); s.xy += (q * r)[1] + vec2(mat2(n)[1]);
        vec3 whole; vec3 frac = modf(a.xyz * 7.0, whole); s.xyz += frac + whole;
        ivec4 i = zqi + bits % 7 + (bits / 3) + (bits << 2) + (bits >> 3) + (bits & 5) + (bits | 9) + (bits ^ 3) + (~bits) + abs(-bits) + sign(bits) + min(bits, 2) + max(bits, zqi) + clamp(bits, -3, 3);
        uvec4 u = zqu * 4000000000u + ub % 7u + (ub / 3u) + (ub << 2u) + (ub >> 3u) + (~ub) + min(ub, 2u) + uvec4(a);
        int x = int(a.x * 10.0); x++; ++x; x--; --x; x += 3; x *= 2; x -= 1; x /= 2; x %= 5; x <<= 1; x >>= 1; x &= 7; x |= 8; x ^= 1;
        float y = +a.y; y = -y; bool p = !(x > 1 ^^ y < 0.0) || x >= 2 && y <= 1.0;
        zqout = s + vec4(i) * 0.001 + vec4(u) * 1.0e-9 + float(x + k) + float(p) + float(-2147483647 - 1) * 1.0e-9 + float(4294967295u) * 1.0e-9 + (-1.5) + 1.0e30 * 1.0e-30 + 0.1 + 1.0e-7 + 16777216.0; }");
    three(&body);
}

#[test]
fn constants_keep_their_bits() {
    let values = [0.0f32, -0.0, 1.0, -1.0, 0.1, 1.0 / 3.0, 1.0e-7, 1.0e-30, 9.9e-31, 1.0e-45, f32::MIN_POSITIVE, 1.0e30, f32::MAX, f32::INFINITY, -f32::INFINITY, f32::NAN, 16777216.0, 123456.79];
    for v in values {
        let text = float(v.to_bits());
        let source = format!("#version 300 es\nprecision highp float; out vec4 o; void main(){{ o = vec4({text}); }}");
        let c = glsl::compile(&source, false, 300, &limits()).unwrap_or_else(|e| panic!("{text}: {e}"));
        let mut mem = c.memory();
        c.run(&mut mem, &glsl::exec::NoTextures);
        let got = mem[c.find("o").unwrap().addr as usize];
        assert_eq!(got, v.to_bits(), "{v} as {text}");
    }
    assert_eq!(scalar(Scalar::Int, i32::MIN as u32), "(-2147483647 - 1)");
    assert_eq!(scalar(Scalar::Uint, u32::MAX), "4294967295u");
}

#[test]
fn textures_of_both_versions() {
    same(
        "attribute vec4 p; uniform sampler2D zqt; uniform samplerCube zqc; varying vec4 v; void main(){ gl_Position=p; gl_PointSize=3.0; v = texture2DLod(zqt, p.xy, 1.0) + texture2DProjLod(zqt, vec3(p.xy, 2.0), 0.0) + textureCubeLod(zqc, p.xyz, 0.0); }",
        "precision mediump float; uniform sampler2D zqt; uniform samplerCube zqc; varying vec4 v;
         void main(){ gl_FragColor = v + texture2D(zqt, v.xy) + texture2D(zqt, v.xy, 1.0) + texture2DProj(zqt, vec3(v.xy, 2.0)) + texture2DProj(zqt, vec4(v.xy, 0.0, 2.0), 0.5) + textureCube(zqc, v.xyz) + textureCube(zqc, v.xyz, 1.0); }",
        &[],
        LOOP_LIMIT,
    );
    same(
        VS1,
        "#extension GL_EXT_shader_texture_lod : require\nprecision mediump float; varying vec2 zquv; uniform sampler2D zqt; void main(){ gl_FragColor = texture2DLodEXT(zqt, zquv, 1.0) + texture2DProjLodEXT(zqt, vec3(zquv, 1.0), 2.0) + texture2DGradEXT(zqt, zquv, zquv, zquv.yx) + texture2DProjGradEXT(zqt, vec4(zquv, 0.0, 1.0), zquv, zquv); }",
        &[],
        LOOP_LIMIT,
    );
    three("uniform sampler2D zqt; uniform highp sampler3D zq3; uniform samplerCube zqc; uniform highp sampler2DArray zqa;
        uniform highp sampler2DShadow zqs; uniform highp isampler2D zqi; uniform highp usampler2D zqu; uniform int zqk;
        vec4 zqsample(sampler2D s, vec2 p) { return texture(s, p) + texelFetch(s, ivec2(p * 4.0), 0); }
        void main(){ vec2 p = zquv; vec3 q = vec3(zquv, 0.4);
          vec4 r = zqsample(zqt, p) + texture(zqt, p, 1.0) + textureProj(zqt, q) + textureLod(zqt, p, 1.0) + textureOffset(zqt, p, ivec2(1, -1))
            + textureProjOffset(zqt, q, ivec2(1 + 1, 0)) + textureLodOffset(zqt, p, 0.0, ivec2(1)) + textureProjLod(zqt, q, 1.0) + textureProjLodOffset(zqt, q, 0.0, ivec2(1))
            + textureGrad(zqt, p, p, p.yx) + textureGradOffset(zqt, p, p, p, ivec2(1)) + textureProjGrad(zqt, q, p, p) + textureProjGradOffset(zqt, q, p, p, ivec2(1))
            + texture(zq3, q) + texture(zqc, q) + texture(zqa, q) + vec4(texture(zqs, q)) + vec4(texture(zqi, p)) + vec4(texture(zqu, p))
            + texelFetch(zq3, ivec3(1, 0, 1), 0) + texelFetch(zqa, ivec3(1, 1, 0), 0) + vec4(texelFetch(zqi, ivec2(1), 0)) + vec4(texelFetch(zqu, ivec2(1), 0))
            + texelFetchOffset(zqt, ivec2(1), 0, ivec2(1, 0)) + texelFetchOffset(zqa, ivec3(0, 0, 1), 0, ivec2(1, 1));
          ivec2 s = textureSize(zqt, zqk - 1); ivec3 s3 = textureSize(zq3, 0); ivec3 sa = textureSize(zqa, 0); ivec2 sc = textureSize(zqc, 0);
          zqout = r * 0.01 + vec4(vec2(s), float(s3.z + sa.z), float(sc.x)); }");
}

#[test]
fn texel_fetch_out_of_range_reads_zero() {
    let em = three("uniform sampler2D zqt; uniform highp usampler2D zqu; uniform int zqk;
        void main(){ ivec2 p = ivec2(gl_FragCoord.xy) - 2; int l = int(gl_FragCoord.x) - 2;
          vec4 r = texelFetch(zqt, p, 0) + texelFetch(zqt, ivec2(0), l) * 2.0 + texelFetch(zqt, ivec2(1000 * zqk, 0), 0) + texelFetch(zqt, ivec2(0), -zqk) + texelFetch(zqt, ivec2(0), 1000);
          int n = 0; vec4 once = texelFetch(zqt, ivec2(n++, 0), n++);
          zqout = r + once + float(n) + vec4(texelFetch(zqu, p, 0)) + vec4(vec2(textureSize(zqt, l)), 0.0, 0.0); }");
    assert!(em.fragment.contains("texelFetch(s, p, l)"));
}

/// Calling even textureSize outside the bound fails this test, regardless
/// of what an actual driver would return for an absent image.
struct HeldLevels(i32);

impl glsl::Textures for HeldLevels {
    fn sample(&self, _: u32, _: SamplerDim, _: [f32; 3], _: Option<f32>, _: f32, _: [i32; 3], _: Option<f32>, _: Option<([f32; 3], [f32; 3])>) -> [u32; 4] {
        panic!("unexpected filtered lookup")
    }
    fn fetch(&self, _: u32, _: SamplerDim, _: [i32; 3], lod: i32, _: [i32; 3]) -> [u32; 4] {
        assert!((0..=self.0).contains(&lod), "fetch of {lod} past {}", self.0);
        [1.0_f32.to_bits(); 4]
    }
    fn size(&self, _: u32, _: SamplerDim, lod: i32) -> [i32; 3] {
        assert!((0..=self.0).contains(&lod), "size of {lod} past {}", self.0);
        [64 >> lod, 64 >> lod, 1]
    }
}

#[test]
fn the_shader_checks_the_held_levels_before_asking_for_size_or_texels() {
    let fs = format!("{FS3}{}", "uniform highp sampler2D images[2]; uniform int level;
        vec4 readImage(highp sampler2D s, int l) {
            return vec4(texelFetch(s, ivec2(0), l).x, vec2(textureSize(s, l)),
                        texelFetchOffset(s, ivec2(0), l, ivec2(1)).y);
        }
        void main(){ zqout = readImage(images[1], level); }");
    let (e, em) = translate(VS3, &fs, &[], LOOP_LIMIT).unwrap();
    let c = glsl::compile(&em.fragment, false, 300, &limits()).unwrap_or_else(|e| panic!("{e}\n{}", em.fragment));
    let name = |page: &str| &em.uniforms[e.uniforms.iter().position(|u| u.base_name == page).unwrap()].0;
    let state = c.find(&sampler_state(name("images"))).unwrap().addr as usize;
    let level = c.find(name("level")).unwrap().addr as usize;
    let color = c.find("o0").unwrap().addr as usize;
    for last in [-1, 0, 2] {
        for lod in [i32::MIN, -1, 0, 1, 2, 3, 6, i32::MAX] {
            let mut mem = c.memory();
            mem[state] = 6.0_f32.to_bits();
            mem[state + 4] = (last as f32).to_bits();
            mem[level] = lod as u32;
            assert_eq!(c.run(&mut mem, &HeldLevels(last)), glsl::Outcome::Done);
            let got: [f32; 4] = std::array::from_fn(|i| f32::from_bits(mem[color + i]));
            let expected = if (0..=last).contains(&lod) {
                let side = (64 >> lod) as f32;
                [1.0, side, side, 1.0]
            } else {
                [0.0; 4]
            };
            assert_eq!(got, expected, "lod {lod}, last {last}");
        }
    }
}

/// Return the requested LOD and coordinates instead of a colour, so a
/// wrong level cannot hide behind equal texels on adjacent levels. A lookup
/// that leaves the level to GL gives its bias less 100.
struct Footprint;

impl glsl::Textures for Footprint {
    fn sample(&self, _: u32, _: SamplerDim, p: [f32; 3], lod: Option<f32>, bias: f32, offset: [i32; 3], _: Option<f32>, _: Option<([f32; 3], [f32; 3])>) -> [u32; 4] {
        assert!(lod.is_none() || bias == 0.0);
        [lod.unwrap_or(bias - 100.0), p[0], p[1], offset[0] as f32].map(f32::to_bits)
    }
    fn derivative(&self, _: u32, p: [f32; 4]) -> ([f32; 4], [f32; 4]) {
        assert_eq!(&p[..2], &[0.25, 0.5], "differentiate after projection");
        // Footprints of 2 and 4 texels in xy. The third component
        // contributes a footprint of 8 only for a volume texture.
        ([0.03125, 0.0, 1.0, 0.0], [0.0, 0.125, 0.0, 0.0])
    }
    fn fetch(&self, _: u32, _: SamplerDim, _: [i32; 3], _: i32, _: [i32; 3]) -> [u32; 4] {
        panic!("unexpected fetch")
    }
    fn size(&self, _: u32, _: SamplerDim, lod: i32) -> [i32; 3] {
        assert_eq!(lod, 0);
        [64, 32, 8]
    }
}

fn lookup(kind: &str, expression: &str, state: [f32; 4]) -> [f32; 4] {
    let source = format!("{FS3}uniform highp {kind} s; void main(){{ zqout = {expression}; }}");
    let (_, em) = translate(VS3, &source, &[], LOOP_LIMIT).unwrap();
    let c = glsl::compile(&em.fragment, false, 300, &limits()).unwrap_or_else(|e| panic!("{e}\n{}", em.fragment));
    let mut mem = c.memory();
    let start = c.find(&sampler_state(&em.uniforms[0].0)).unwrap().addr as usize;
    mem[start..start + 4].copy_from_slice(&state.map(f32::to_bits));
    assert_eq!(c.run(&mut mem, &Footprint), glsl::Outcome::Done);
    let at = c.find("o0").unwrap().addr as usize;
    std::array::from_fn(|i| f32::from_bits(mem[at + i]))
}

#[test]
fn explicit_levels_follow_software_rounding_bias_and_gradients() {
    let nearest = [5.0, -1000.0, 1000.0, 1.0];
    let linear = [5.0, -1000.0, 1000.0, 2.0];
    let lod = |f: &str, state| lookup("sampler2D", f, state)[0];
    assert_eq!(lod("textureLod(s, vec2(0.0), 1.5)", nearest), 1.0);
    assert_eq!(lod("textureLod(s, vec2(0.0), 1.501)", nearest), 2.0);
    assert_eq!(lod("textureLod(s, vec2(0.0), 1.5)", linear), 1.5);
    assert_eq!(lod("textureLod(s, vec2(0.0), 1.5)", [5.0, 3.0, 2.0, 1.0]), 2.0);
    assert_eq!(lod("textureLod(s, vec2(0.0), 9.0)", linear), 5.0);
    assert_eq!(lod("textureLod(s, vec2(0.0), -3.0)", linear), 0.0);
    assert_eq!(lod("textureGrad(s, vec2(0.0), vec2(0.0), vec2(0.0))", linear), 0.0);
    assert_eq!(lod("textureGrad(s, vec2(0.0), vec2(0.0), vec2(0.125, 0.0))", linear), 3.0);
    assert_eq!(lookup("sampler2D", "textureProjOffset(s, vec4(0.5, 1.0, 0.0, 2.0), ivec2(-1, 0), 0.25)", linear),
               [-99.75, 0.25, 0.5, -1.0]);
    for kind in ["samplerCube", "sampler2DArray", "sampler3D"] {
        assert_eq!(lookup(kind, "texture(s, vec3(0.25, 0.5, 0.75))", nearest)[0], -100.0);
    }
    // A black fallback has no image whose size the shader may query.
    assert_eq!(lookup("sampler2D", "textureLod(s, vec2(0.0), 0.0)", [-1.0, 0.0, 0.0, 0.0]), [0.0, 0.0, 0.0, 1.0]);
}

#[test]
fn independent_lookups_and_side_effects_keep_their_pixels() {
    three("uniform highp sampler2D s;
        vec2 tap(inout int n){ n++; return zquv; }
        void main(){ int n = 0;
            vec4 a = texture(s, tap(n)) + texture(s, zquv * 8.0);
            vec4 b = textureProj(s, vec3(tap(n), 0.5)) + textureLod(s, zquv, 1.5);
            zqout = a + b + float(n);
        }");
    let shadow = format!("{FS3}{}", "uniform highp samplerCubeShadow a; uniform highp sampler2DArrayShadow b;
        void main(){ zqout = vec4(textureGrad(a, vec4(zquv, 1.0, 0.5), vec3(0.1), vec3(0.2)) + textureGrad(b, vec4(zquv, 0.0, 0.5), vec2(0.1), vec2(0.2))); }");
    let (_, em) = translate(VS3, &shadow, &[], LOOP_LIMIT).unwrap();
    assert!(em.fragment.contains("textureGrad(s,"));
    link(&em.vertex, &em.fragment, &[]).unwrap();
}

#[test]
fn sampler_arrays_and_structures() {
    let em = one("uniform sampler2D zqt[3]; struct Zql { sampler2D zqmap; float zqgain; vec2 zqoff[2]; }; uniform Zql zql; uniform Zql zqls[2];
        void main(){ vec4 r = vec4(0.0); for (int i = 0; i < 3; i++) { r += texture2D(zqt[i], zquv) * float(i + 1) + texture2D(zqt[2 - i], zquv, 1.0); }
          r += texture2D(zqt[1], zquv);
          for (int i = 0; i < 2; i++) { r += texture2D(zql.zqmap, zquv + zql.zqoff[i]) * zql.zqgain; }
          gl_FragColor = r * 0.1 + texture2D(zqls[1].zqmap, zquv) * zqls[0].zqgain + zqls[1].zqoff[1].xyxy; }");
    assert!(!em.fragment.contains("zq"), "{}", em.fragment);
    for (body, why) in [
        ("uniform sampler2D zqt[3]; vec4 f(sampler2D s){ return texture2D(s, zquv); } void main(){ for (int i = 0; i < 3; i++) { gl_FragColor = f(zqt[i]); } }", "outside a texture lookup"),
        ("struct Z { sampler2D s; float g; }; uniform Z z[2]; void main(){ for (int i = 0; i < 2; i++) { gl_FragColor = vec4(z[i].g); } }", "indexed with a variable"),
        ("struct Z { sampler2D s; }; uniform Z z; vec4 f(Z a){ return texture2D(a.s, zquv); } void main(){ gl_FragColor = f(z); }", "holding samplers"),
    ] {
        let err = translate(VS1, &format!("precision mediump float; varying vec2 zquv; {body}"), &[], LOOP_LIMIT).unwrap_err();
        assert!(err.contains(why), "{err}");
    }
}

#[test]
fn built_in_variables_and_outputs() {
    same(VS1, "precision mediump float; varying vec2 zquv; void main(){ gl_FragColor = vec4(gl_FragCoord.xy * 0.1, gl_FrontFacing ? 1.0 : 0.0, gl_PointCoord.x); if (zquv.x > 0.5) discard; gl_FragColor.a += gl_DepthRange.diff * 0.0; }", &[], LOOP_LIMIT);
    let em = same(VS1, "#extension GL_EXT_frag_depth : require\nprecision mediump float; varying vec2 zquv; void main(){ gl_FragColor = vec4(1.0); if (zquv.x > 0.3) gl_FragDepthEXT = zquv.y; }", &[], LOOP_LIMIT);
    assert!(em.fragment.contains("gl_FragDepth = gl_FragCoord.z;"));
    for head in ["", "#extension GL_EXT_draw_buffers : require\n"] {
        same(VS1, &format!("{head}precision mediump float; varying vec2 zquv; void main(){{ gl_FragColor = vec4(zquv, 0.5, 1.0); gl_FragColor.b += gl_FragColor.r; }}"), &[], LOOP_LIMIT);
    }
    same(VS1, "#extension GL_EXT_draw_buffers : require\nprecision mediump float; varying vec2 zquv; void main(){ for (int i = 0; i < 3; i++) { gl_FragData[i] = vec4(zquv, float(i), 1.0); } }", &[], LOOP_LIMIT);
    same(VS1, "precision mediump float; varying vec2 zquv; void main(){ gl_FragData[0] = vec4(zquv, 0.0, 1.0); }", &[], LOOP_LIMIT);
    same(VS3, &format!("#version 300 es\nprecision highp float; in vec2 zquv; layout(location=2) out highp ivec4 zqa; layout(location=0) out vec4 zqb[2]; void main(){{ zqa = ivec4(-5, 7, 9, 11); zqb[0] = vec4(0.0); zqb[1] = vec4(1.0); int i = int(zquv.x * 5.0); zqb[i] = zquv.xyxy; }}"), &[], LOOP_LIMIT);
    same("#version 300 es\nvoid main(){ int i = gl_VertexID % 3; gl_Position = vec4(float(i == 1) * 3.0 - 1.0 + float(gl_InstanceID), float(i == 2) * 3.0 - 1.0, 0.0, 1.0); gl_PointSize = 100.0; }", &format!("{FS3}void main(){{ zqout = vec4(gl_PointCoord, gl_FragCoord.z, 1.0); }}").replace("in vec2 zquv;", ""), &[], LOOP_LIMIT);
    // A point size that is only read, or never named.
    for body in ["float s = gl_PointSize; gl_Position = zqpos * (1.0 + s);", "gl_Position = zqpos;"] {
        same(&format!("attribute vec4 zqpos; void main(){{ {body} }}"), "void main(){ gl_FragColor = vec4(0.5); }", &[], LOOP_LIMIT);
    }
}

#[test]
fn interface_blocks_feedback_and_qualifiers() {
    let vs = "#version 300 es
        layout(std140) uniform ZqBlock { mat3 zqm; layout(row_major) mat2x3 zqr; float zqf[3]; ivec2 zqiv; bool zqb; };
        struct ZqS { vec2 zqa; float zqb[2]; };
        layout(std140, row_major) uniform ZqNamed { ZqS zqs[2]; mat4 zqbig; } zqn;
        layout(std140) uniform ZqMany { vec4 zqv; } zqmany[2];
        layout(location=2) in vec4 zqpos; layout(location=0) in mat2 zqmat; layout(location=5) in ivec2 zqint; in uint zqunused;
        invariant gl_Position;
        flat out int zqflat; centroid out vec3 zqcen; invariant out vec4 zqinv; out float zqnoreader[2]; out vec2 zqcaptured; out float zqnever; out mat2 zqmm; out vec3 zqunfed;
        void main(){ gl_Position = zqpos; gl_PointSize = 90.0; zqflat = zqint.x + zqiv.y; zqcen = zqm * vec3(zqpos) + zqr * zqpos.xy + zqf[2];
          zqinv = zqn.zqs[1].zqa.xyxy + zqn.zqbig[2] + zqmany[1].zqv + zqmat[1].xyxy * float(zqb); zqnoreader[1] = 2.0; zqcaptured = zqmat * zqpos.xy + zqnoreader[zqint.y] + zqn.zqs[zqint.x].zqb[zqint.y]; zqmm = zqmat; }";
    let fs = "#version 300 es
        precision highp float; precision highp int;
        layout(std140) uniform ZqMany { vec4 zqv; } zqmany[2];
        flat in int zqflat; centroid in vec3 zqcen; in vec4 zqinv; in mat2 zqmm; in vec3 zqunfed; out vec4 zqout;
        void main(){ zqout = vec4(zqcen, float(zqflat)) + zqinv + zqmany[0].zqv + zqmm[1].xyxy + zqunfed.x; }";
    let em = same(vs, fs, &["gl_Position", "zqcaptured", "gl_PointSize", "zqnever", "zqflat", "zqcen"], LOOP_LIMIT);
    assert_eq!(em.feedback.len(), 6);
    assert_eq!(em.feedback[0], "gl_Position");
    assert!(em.vertex.contains("invariant gl_Position;") && em.vertex.contains("invariant out") && em.vertex.contains("flat out") && em.vertex.contains("centroid out"));
    assert!(em.fragment.contains("centroid in") && em.fragment.contains("flat in") && !em.fragment.contains("invariant"));
    assert!(!em.vertex.contains("zq") && !em.fragment.contains("zq"), "{}\n{}", em.vertex, em.fragment);
}

#[test]
fn names_of_the_page_do_not_appear() {
    let vs = "#define ZqMacro zqlocal\n/* zqcomment */\nattribute vec4 zqpos; uniform float zqshared; varying float zqv; struct ZqStruct { float zqfield; }; uniform ZqStruct zqs;
        float zqfunction(float zqparam) { float ZqMacro = zqparam; return zqlocal; }
        void main(){ gl_Position = zqpos; zqv = zqfunction(zqshared) + zqs.zqfield; }";
    let fs = "precision highp float; uniform float zqshared; varying float zqv; struct ZqStruct { float zqfield; }; uniform ZqStruct zqs;
        void main(){ gl_FragColor = vec4(zqv + zqshared + zqs.zqfield); } // zqtail";
    let em = same(vs, fs, &[], LOOP_LIMIT);
    for text in [&em.vertex, &em.fragment] {
        assert!(!text.to_lowercase().contains("zq"), "{text}");
    }
    // The same page name is the same name in both stages.
    for (name, _) in &em.uniforms {
        let root = name.split(['.', '[']).next().unwrap();
        for text in [&em.vertex, &em.fragment] {
            assert!(text.contains(&format!(" {root};")), "{root}\n{text}");
        }
    }
}

/// Runs a translated fragment stage once and returns the value of output 0.
fn evaluate(fs: &str, limit: u32) -> ([f32; 4], glsl::Outcome) {
    let (_, em) = translate(VS1, fs, &[], limit).unwrap();
    let c = glsl::compile(&em.fragment, false, 300, &limits()).unwrap_or_else(|e| panic!("{e}\n{}", em.fragment));
    let mut mem = c.memory();
    let outcome = c.run(&mut mem, &glsl::exec::NoTextures);
    let at = c.find("o0").unwrap().addr as usize;
    (std::array::from_fn(|i| f32::from_bits(mem[at + i])), outcome)
}

#[test]
fn trigonometry_reduces_large_angles_once_per_component() {
    // A non-constant argument exercises the code the driver actually sees.
    let fs = "precision highp float; uniform vec4 clock;
        void main(){ gl_FragColor = vec4(sin(clock.x), cos(clock.y), tan(clock.z), sin(clock).w); }";
    let (_, em) = translate(VS1, fs, &[], LOOP_LIMIT).unwrap();
    assert_eq!(em.fragment.matches("floor(").count(), 1);
    let c = glsl::compile(&em.fragment, false, 300, &limits()).unwrap_or_else(|e| panic!("{e}\n{}", em.fragment));
    let uniform = c.find(&em.uniforms[0].0).unwrap().addr as usize;
    let at = c.find("o0").unwrap().addr as usize;
    for x in [0.125_f32, 3.0, 1024.0, 366_437.0, 524_288.0] {
        let mut mem = c.memory();
        mem[uniform..uniform + 4].copy_from_slice(&[x, -x, x, -x].map(f32::to_bits));
        assert_eq!(c.run(&mut mem, &glsl::exec::NoTextures), glsl::Outcome::Done);
        let got: [f32; 4] = std::array::from_fn(|i| f32::from_bits(mem[at + i]));
        for (i, expected) in [x.sin(), (-x).cos(), x.tan(), (-x).sin()].into_iter().enumerate() {
            // tan's derivative is 1 + tan^2, so bound the error in radians.
            let slope = if i == 2 { 1.0 + expected * expected } else { 1.0 };
            assert!((got[i] - expected).abs() <= 1.0e-6 * slope, "{x} lane {i}: {} vs {expected}", got[i]);
        }
    }
    let (got, outcome) = evaluate("precision highp float;
        void main(){ float x = 0.0; vec2 a = cos(vec2(x++)); vec3 b = tan(vec3(x++));
        gl_FragColor = vec4(a, b.x, x); }", LOOP_LIMIT);
    assert_eq!(outcome, glsl::Outcome::Done);
    assert_eq!(got, [1.0, 1.0, 1.0_f32.tan(), 2.0]);
}

#[test]
fn loops_leave_at_the_limit() {
    let head = "#version 300 es\nprecision highp float; precision highp int; out vec4 o;";
    let vs = "#version 300 es\nvoid main(){ gl_Position = vec4(0.0); }";
    let go = |body: &str, limit: u32| {
        let fs = format!("{head}{body}");
        let (_, em) = translate(vs, &fs, &[], limit).unwrap();
        let c = glsl::compile(&em.fragment, false, 300, &limits()).unwrap();
        let mut mem = c.memory();
        assert_eq!(c.run(&mut mem, &glsl::exec::NoTextures), glsl::Outcome::Done, "{}", em.fragment);
        let at = c.find("o0").unwrap().addr as usize;
        (f32::from_bits(mem[at]), em.fragment)
    };
    assert_eq!(go("void main(){ int n = 0; for(;;) { n++; continue; } o = vec4(n); }", 100).0, 100.0);
    assert_eq!(go("void main(){ int n = 0; while (true) { n++; continue; } o = vec4(n); }", 100).0, 100.0);
    assert_eq!(go("void main(){ int n = 0; do { n++; continue; } while (true); o = vec4(n); }", 100).0, 100.0);
    assert_eq!(go("void main(){ int n = 0; for(;;) { for(;;) { n++; } } o = vec4(n); }", 100).0, 99.0);
    assert_eq!(go("void f(inout int n) { for(;;) { n++; } } void main(){ int n = 0; for(;;) { f(n); } o = vec4(n); }", 100).0, 99.0);
    assert_eq!(go("void main(){ int n = 0; for (int i = 0; i < 10; i++) { i--; n++; } o = vec4(n); }", 100).0, 100.0);
    // Plainly short loops need no counter; long ones and long nests do.
    for (body, counted) in [
        ("for (int i = 0; i < 64; i++) for (int j = 64; j > 0; j -= 1) o.x += 1.0;", false),
        ("for (float i = 0.0; i <= 1.0; i += 0.25) o.x += 1.0;", false),
        ("for (int i = 0; i < 64; i++) for (int j = 0; j < 65; j++) o.x += 1.0;", true),
        ("for (int i = 0; i < 5000; i++) o.x += 1.0;", true),
        ("for (int i = 0; i != 3; i += 2) { o.x += 1.0; if (o.x > 4.0) break; }", true),
        ("for (float i = 16777216.0; i < 16777220.0; i += 1.0) { o.x += 1.0; if (o.x > 4.0) break; }", true),
    ] {
        let (_, text) = go(&format!("void main(){{ {body} }}"), 100_000);
        assert_eq!(text.contains("lc += 1"), counted, "{body}\n{text}");
    }
    // A short loop called from a long one is not short.
    let (_, text) = go("void f() { for (int i = 0; i < 100; i++) o.x += 1.0; } void main(){ for (int i = 0; i < 100; i++) f(); }", 100_000);
    assert!(text.contains("lc += 1"), "{text}");
    let (_, text) = go("void f() { for (int i = 0; i < 10; i++) o.x += 1.0; } void g() { f(); } void main(){ for (int i = 0; i < 100; i++) g(); }", 100_000);
    assert!(!text.contains("lc"), "{text}");
    let e = link(vs, &format!("{head}void main(){{ for(;;){{}} }}"), &[]).unwrap();
    assert!(program(&e).unwrap().fragment.contains("if (lc >= 1000000) { break; }"));
}

#[test]
fn everything_starts_at_zero() {
    let (color, outcome) = evaluate(
        "precision mediump float; struct S { float a; vec2 b[20]; bool c; }; float g; S s; void f(out float x) {} float n() {} void main(){ float l; int i; mat3 m; float a[30]; vec4 v; float x = 1.0; f(x); gl_FragColor = vec4(g + l + float(i) + m[2][2] + a[29] + v.w, s.a + s.b[19].x + float(s.c), x, n()); }",
        LOOP_LIMIT,
    );
    assert_eq!((color, outcome), ([0.0; 4], glsl::Outcome::Done));
    // An output nothing writes is still written.
    let (color, _) = evaluate("precision mediump float; void main(){ if (gl_FragCoord.x < -1.0) gl_FragColor = vec4(1.0); }", LOOP_LIMIT);
    assert_eq!(color, [0.0; 4]);
}

#[test]
fn limits_are_refused() {
    glsl::on_service_stack(check_limits);
}

fn check_limits() {
    let vs = "attribute vec4 p; void main(){ gl_Position = p; }";
    let deep = |n: usize| format!("precision mediump float; uniform float u; void main(){{ gl_FragColor = vec4({}u{}); }}", "abs(".repeat(n), ")".repeat(n));
    assert!(translate(vs, &deep(190), &[], LOOP_LIMIT).is_ok());
    assert!(translate(vs, &deep(250), &[], LOOP_LIMIT).unwrap_err().contains("deeply"));
    let chain = |n: usize| format!("precision mediump float; uniform float u; void main(){{ {} {{ gl_FragColor = vec4(1.0); }} }}", "if (u > 1.0) { } else ".repeat(n));
    assert!(translate(vs, &chain(400), &[], LOOP_LIMIT).is_ok());
    // Short source, long text. Keep the two limits independent: a stage
    // can run out of storage, or fit in storage but need too much text.
    let declarations: String = (0..1200).map(|i| format!("mat4 m{i}[16];")).collect();
    let long = format!("precision mediump float; void main(){{ {declarations} gl_FragColor = vec4(1.0); }}");
    assert!(link(vs, &long, &[]).unwrap_err().contains("cell limit"));
    let types = "struct A { float x; }; struct B { A a; }; struct C { B b; }; struct D { C c; };";
    let declarations: String = (0..3400).map(|i| format!("D v{i}[16];")).collect();
    let long = format!("precision mediump float; {types} void main(){{ {declarations} gl_FragColor = vec4(1.0); }}");
    let err = program(&link(vs, &long, &[]).unwrap()).unwrap_err();
    assert!(err.contains("too long"), "{}", &err[..err.len().min(300)]);
    // No tree, no text.
    let v = glsl::compile(vs, true, 100, &glsl::Limits::default()).unwrap();
    let f = glsl::compile("void main(){}", false, 100, &glsl::Limits::default()).unwrap();
    let e = program::link(v, f, &BTreeMap::new(), &mut 1, 8).unwrap();
    assert!(program(&e).unwrap_err().contains("not kept"));
}

/// The string literals of a Rust source file.
fn literals(source: &str) -> Vec<String> {
    let b: Vec<char> = source.chars().collect();
    let (mut i, mut out) = (0, Vec::new());
    while i < b.len() {
        match b[i] {
            '/' if b.get(i + 1) == Some(&'/') => while i < b.len() && b[i] != '\n' { i += 1 },
            '\'' if b.get(i + 2) == Some(&'\'') => i += 2,
            '\'' if b.get(i + 1) == Some(&'\\') => i += 3,
            'r' if matches!(b.get(i + 1), Some('"' | '#')) && (i == 0 || !b[i - 1].is_alphanumeric()) => {
                let hashes = b[i + 1..].iter().take_while(|c| **c == '#').count();
                let mut j = i + 2 + hashes;
                let start = j;
                while j < b.len() && !(b[j] == '"' && b[j + 1..].iter().take(hashes).filter(|c| **c == '#').count() == hashes) {
                    j += 1;
                }
                out.push(b[start.min(j)..j].iter().collect());
                i = j + hashes;
            }
            '"' => {
                let mut s = String::new();
                i += 1;
                while i < b.len() && b[i] != '"' {
                    if b[i] == '\\' {
                        i += 1;
                        match b[i] {
                            'n' => s.push('\n'),
                            't' => s.push('\t'),
                            '\n' => while b.get(i + 1).is_some_and(|c| c.is_whitespace()) { i += 1 },
                            c => s.push(c),
                        }
                    } else {
                        s.push(b[i]);
                    }
                    i += 1;
                }
                out.push(s);
            }
            _ => {}
        }
        i += 1;
    }
    out
}

/// The other stage for a shader found on its own.
fn partner(c: &Compiled, source: &str) -> (String, String) {
    let es3 = c.version >= 300;
    let head = if es3 { "#version 300 es\n" } else { "" };
    let (mut declarations, mut body) = (String::new(), String::new());
    let mut sum = String::from("vec4(0.25)");
    for v in c.interface.iter().filter(|v| v.storage == Storage::Varying) {
        let element = v.ty.element();
        let t = element.name();
        let size = v.ty.array.map_or(String::new(), |n| format!("[{n}]"));
        let flat = if v.flat { "flat " } else { "" };
        let word = match (es3, c.vertex) {
            (false, _) => "varying",
            (true, true) => "in",
            (true, false) => "out",
        };
        let invariant = if v.invariant && !es3 { "invariant " } else { "" };
        declarations.push_str(&format!("{invariant}{flat}{word} highp {t} {}{size};\n", v.name));
        for i in 0..v.ty.array.unwrap_or(1) {
            let name = if v.ty.is_array() { format!("{}[{i}]", v.name) } else { v.name.clone() };
            if c.vertex {
                let first = if element.is_matrix() { format!("{name}[0][0]") } else { format!("{}({name})", "float") };
                sum.push_str(&format!(" + vec4(float({first}))"));
            } else if element.scalar_kind() == Some(Scalar::Float) {
                body.push_str(&format!("{name} = {t}(zqp.x * 0.5 + 0.5);\n"));
            } else {
                body.push_str(&format!("{name} = {t}(1);\n"));
            }
        }
    }
    if c.vertex {
        let out = if es3 { "out highp vec4 zqo;\n" } else { "" };
        let target = if es3 { "zqo" } else { "gl_FragColor" };
        (source.into(), format!("{head}precision highp float; precision highp int;\n{declarations}{out}void main(){{ {target} = {sum}; }}"))
    } else {
        let position = if es3 { "layout(location = 0) in" } else { "attribute" };
        (format!("{head}precision highp float; precision highp int;\n{position} vec4 zqp;\n{declarations}void main(){{ gl_Position = zqp; gl_PointSize = 2.0;\n{body}}}"), source.into())
    }
}

/// Every shader written out in the crate's tests and examples is translated and
/// drawn against a partner made for it.
#[test]
fn shaders_of_the_test_suites() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files: Vec<_> = ["tests", "examples"].iter().flat_map(|d| std::fs::read_dir(root.join(d)).unwrap()).map(|f| f.unwrap().path()).collect();
    files.sort();
    let (mut drawn, mut covered, mut found, mut refused) = (0, 0, 0, Vec::new());
    for file in &files {
        for source in literals(&std::fs::read_to_string(file).unwrap()) {
            if !source.contains("void main") {
                continue;
            }
            let vertex = source.contains("gl_Position");
            let Ok(c) = glsl::compile(&source, vertex, 300, &limits()) else { continue };
            let (vs, fs) = partner(&c, &source);
            if link(&vs, &fs, &[]).is_err() {
                continue;
            }
            found += 1;
            match translate(&vs, &fs, &[], LOOP_LIMIT) {
                Err(e) => refused.push(format!("{}: {e}\n{source}", file.display())),
                Ok(_) => {
                    covered += (compare(&vs, &fs, &[], LOOP_LIMIT).1 > 0) as u32;
                    drawn += 1;
                }
            }
        }
    }
    println!("{found} programs from the suites, {drawn} compared ({covered} with fragments), {} refused", refused.len());
    assert!(refused.is_empty(), "{}", refused.join("\n---\n"));
    assert!(drawn > 40 && covered > 30, "{covered} of {drawn} of {found}");
}

#[test]
fn loops_are_judged_short_only_in_exact_arithmetic() {
    let vs = "attribute vec4 p; void main(){ gl_Position = p; }";
    let text = |head: &str| {
        let fs = format!("precision mediump float; precision mediump int; void main(){{ float a = 0.0; for ({head}) {{ a += 1.0; }} gl_FragColor = vec4(a); }}");
        let (_, emitted) = translate(vs, &fs, &[], LOOP_LIMIT).unwrap();
        emitted.fragment
    };
    // Sixteen bits never get from 256 to 256.1.
    for head in ["float i = 0.0; i < 400.0; i += 0.1", "float i = 0.0; i < 1.0; i += 0.25", "float i = 0.5; i < 4.0; i++"] {
        assert!(text(head).contains("lc += 1;"), "{head}");
    }
    // Counted here in 32 bits, so declared with 32.
    for head in ["int i = 0; i < 40000; i += 1000", "float i = 0.0; i < 4.0; i++"] {
        let t = text(head);
        assert!(!t.contains("lc += 1;"), "{head}\n{t}");
        assert!(t.contains("for (highp "), "{head}\n{t}");
    }
}

/// Count the calls independently by parsing small pieces of the emitted
/// text again. This deliberately does not go through the driver dump.
fn calls_in_text(text: &str) -> u64 {
    let c = glsl::compile(text, false, 300, &limits()).unwrap();
    let m = c.tree.as_ref().unwrap();
    let mut calls = 0u64;
    let mut stack = vec![m.main];
    while let Some(f) = stack.pop() {
        for s in m.funcs[f].body.iter().flatten() {
            walk(Node::S(s), |n, _| {
                if let Node::E(Expr { kind: ExprKind::Call(g, _), .. }) = n {
                    stack.push(*g);
                    calls += 1;
                }
            });
        }
    }
    calls
}

fn fragment_cost(vs: &str, fs: &str) -> R<(String, Expansion)> {
    let e = link(vs, fs, &[])?;
    let mut names = Names::default();
    let tree = e.fragment.tree.as_ref().unwrap();
    Stage::new(&e, &e.fragment, tree, &mut names, LOOP_LIMIT)?.write()
}

#[test]
fn inline_cost_matches_calls_in_the_generated_text() {
    let vs = "attribute vec4 p; void main(){ gl_Position = p; }";
    let fs = "precision highp float; uniform float x; float y = cos(x);
        vec4 wave(vec4 p){return sin(p) + tan(p.x);}
        void main(){gl_FragColor = wave(vec4(x)) + wave(vec4(y));}";
    let (text, cost) = fragment_cost(vs, fs).unwrap();
    assert_eq!(calls_in_text(&text), 1 + 1 + 2 * (1 + 5 + 1));
    assert_eq!(cost.calls, calls_in_text(&text));

    let fs = format!("{FS3}{}", "uniform highp sampler2D s;
        void main(){zqout = texture(s, zquv) + textureLod(s, zquv, 1.0) + textureLod(s, zquv, 2.0)
            + texelFetch(s, ivec2(0), 0) + vec4(vec2(textureSize(s, 0)), 0.0, 0.0);}");
    let (text, cost) = fragment_cost(VS3, &fs).unwrap();
    assert_eq!(calls_in_text(&text), 1 + 1 + 2 * 2 + 1 + 1);
    assert_eq!(cost.calls, calls_in_text(&text));

    let fs = "precision highp float; uniform sampler2D images[3];
        void main(){for (int i = 0; i < 3; i++) gl_FragColor += texture2D(images[i], vec2(0.0));}";
    let (text, cost) = fragment_cost(vs, fs).unwrap();
    // The static text has one selector with three arms. It can be unrolled.
    assert_eq!(calls_in_text(&text), 1 + (1 + 3));
    assert_eq!(cost.calls, 1 + 3 * (1 + 3));

    let fs = format!("{FS3}{}", "void wave(){for (int j = 0; j < 4; ++j) zqout += cos(zqout);}
        void main(){for (int i = 0; i < 3; ++i) wave(); wave();}");
    let (text, cost) = fragment_cost(VS3, &fs).unwrap();
    assert_eq!(calls_in_text(&text), 1 + 2 * (1 + 5));
    assert_eq!(cost.calls, 1 + (3 + 1) * (1 + 4 * 5));
}

#[test]
fn plain_loops_use_the_expanded_call_and_scalar_budgets() {
    let shader = |trips: u32, body: &str| fragment_cost(VS3, &format!(
        "{FS3}uniform mat4 m; void main(){{for(int i = 0; i < {trips}; ++i){{ {body} }} }}"
    ));
    let wave = "zqout += sin(zqout);";
    assert_eq!(shader(819, wave).unwrap().1.calls, MAX_CALLS);
    assert!(shader(820, wave).unwrap_err().contains("expand"));
    // A counter prevents the same expansion for a non-plain loop.
    let (text, cost) = shader(5000, wave).unwrap();
    assert!(text.contains("lc += 1;"));
    assert_eq!(cost.calls, 1 + 5);
    for body in [
        "zqout += vec4(determinant(m));",
        "zqout += inverse(m)[0];",
        "vec4 values[256]; zqout += values[0];",
    ] {
        assert!(shader(2, body).is_ok(), "{body}");
        assert!(shader(400, body).unwrap_err().contains("expand"), "{body}");
    }
}

#[test]
fn calls_that_expand_without_bound_are_refused() {
    let vs = "attribute vec4 p; void main(){ gl_Position = p; }";
    let tower = |n: usize| {
        let mut s = String::from("precision mediump float; uniform float u; float f0(){ return u; }");
        for i in 1..=n {
            s.push_str(&format!("float f{i}(){{ return f{}() + f{}(); }}", i - 1, i - 1));
        }
        format!("{s} void main(){{ gl_FragColor = vec4(f{n}()); }}")
    };
    assert!(translate(vs, &tower(8), &[], LOOP_LIMIT).is_ok());
    for n in [30, 90] {
        assert!(translate(vs, &tower(n), &[], LOOP_LIMIT).unwrap_err().contains("expand"));
    }
    // A large unreachable body costs nothing. Calling the same smaller
    // function in two live statements charges it twice.
    let source = tower(30);
    let (functions, _) = source.split_once(" void main").unwrap();
    let main = |body: &str| format!("{functions} void main(){{ {body} }}");
    let once = main("gl_FragColor = vec4(f11());");
    assert!(program(&link(vs, &once, &[]).unwrap()).is_ok());
    let (_, cost) = fragment_cost(vs, &once).unwrap();
    assert_eq!(cost.calls, MAX_CALLS);
    let twice = main("float a = f11(); gl_FragColor = vec4(a + f11());");
    assert!(translate(vs, &twice, &[], LOOP_LIMIT).unwrap_err().contains("expand"));

    // User calls in global initializers are refused by the front end.
    let global = format!("#version 300 es\n{functions} float v = f30(); out vec4 o; void main(){{ o = vec4(v); }}");
    let e = glsl::compile(&global, false, 300, &limits()).unwrap_err();
    assert!(e.contains("function calls are not allowed in global initializers"), "{e}");
}

#[test]
fn long_chains_are_one_level() {
    glsl::on_service_stack(check_long_chains);
}

fn check_long_chains() {
    let vs = "attribute vec4 zqpos; void main(){ gl_Position = zqpos; }";
    for (op, start) in [("+ u * 0.5", "u"), ("- u + u", "u"), ("* 1.01 / 1.01", "u"), (", u", "u")] {
        let fs = format!("precision mediump float; uniform float u; void main(){{ float a = ({start}{}); gl_FragColor = vec4(a * 0.001); }}", format!(" {op}").repeat(240));
        same(vs, &fs, &[], LOOP_LIMIT);
    }
    for op in ["&&", "||"] {
        let fs = format!("precision mediump float; uniform float u; void main(){{ gl_FragColor = vec4(u > 0.0{} ? 1.0 : 0.5); }}", format!(" {op} u < 9.0").repeat(400));
        same(vs, &fs, &[], LOOP_LIMIT);
    }
    let fs = format!("precision mediump float; uniform float u; void main(){{ gl_FragColor = vec4({}u{}); }}", "abs(".repeat(250), ")".repeat(250));
    let v = glsl::compile(vs, true, 100, &limits()).unwrap();
    let f = glsl::compile(&fs, false, 100, &limits()).unwrap();
    let e = program::link(v, f, &BTreeMap::new(), &mut 1, 8).unwrap();
    assert!(program(&e).unwrap_err().contains("deeply"));
}
