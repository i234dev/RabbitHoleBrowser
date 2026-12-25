//! Deterministic frame benchmark for the software WebGL renderer: a 760x760
//! buffer, a 1024x1600 mipmapped texture read twice per fragment, a lit and
//! iridescent fragment shader (normalize, pow, cos, mixes) and four indexed
//! meshes covering about 40 % of the buffer, drawn after a clear.
//!
//! Run: cargo run --release -p rabbithole-webgl --example frame_bench [frames]
//! Prints ms/frame and a checksum of the last frame (it must not change when
//! only performance work is done).
use rabbithole_webgl::{gl::*, Context};
use std::time::Instant;

const VS: &str = "#version 300 es
precision highp float;
layout(location=0) in vec3 position;
layout(location=1) in vec3 normal;
layout(location=2) in vec2 uv;
uniform mat4 modelViewMatrix;
uniform mat4 projectionMatrix;
uniform mat3 normalMatrix;
out vec2 vUv;
out vec3 vNormal;
out vec3 vViewPos;
void main() {
  vUv = uv;
  vNormal = normalize(normalMatrix * normal);
  vec4 mv = modelViewMatrix * vec4(position, 1.0);
  vViewPos = mv.xyz;
  gl_Position = projectionMatrix * mv;
}";

const FS: &str = "#version 300 es
precision highp float;
uniform sampler2D map;
uniform sampler2D detailMap;
uniform float uTime;
uniform vec3 uLight;
uniform float uMix;
in vec2 vUv;
in vec3 vNormal;
in vec3 vViewPos;
out vec4 fragColor;
void main() {
  float facing = gl_FrontFacing ? 1.0 : -1.0;
  vec3 n = normalize(vNormal) * facing;
  float crimp = 1.0 - step(0.045, vUv.y) * step(vUv.y, 0.955);
  n = normalize(n + vec3(sin(vUv.x * 420.0) * 0.5 * crimp, 0.0, 0.0));
  vec3 v = normalize(-vViewPos);
  vec3 l = normalize(uLight);
  float ndl = max(dot(n, l), 0.0);
  vec3 hv = normalize(l + v);
  float spec = pow(max(dot(n, hv), 0.0), 48.0);
  float ndv = max(dot(n, v), 0.0);
  float fres = pow(1.0 - ndv, 3.0);
  vec3 base = texture(map, vUv).rgb;
  float foil = texture(detailMap, vUv).r;
  vec3 irid = 0.5 + 0.5 * cos(6.28318 * (ndv * 1.7 + vUv.y * 0.9 - vUv.x * 0.5 + uTime * 0.04 + vec3(0.0, 0.33, 0.67)));
  irid = mix(irid, vec3(1.0, 0.84, 0.42) * (0.75 + 0.45 * irid.g), uMix);
  vec3 lit = base * (0.6 + 0.55 * ndl) + spec * 0.16;
  vec3 foilC = (base * 0.35 + irid * 0.75) * (0.5 + 0.75 * ndl) + spec * 1.4;
  vec3 col = mix(lit, foilC, foil);
  col += fres * 0.07;
  float d = abs(vUv.y - 0.5);
  float dash = step(0.5, fract(vUv.x * 14.0 - uTime * 0.9));
  col = mix(col, vec3(0.02), uMix * 0.92 * (1.0 - smoothstep(0.011, 0.016, d)));
  col = mix(col, vec3(1.0), uMix * dash * (1.0 - smoothstep(0.004, 0.0085, d)));
  fragColor = vec4(col, 1.0);
}";

fn compile(c: &mut Context) -> u32 {
    let p = c.create_program();
    for (kind, src) in [(VERTEX_SHADER, VS), (FRAGMENT_SHADER, FS)] {
        let s = c.create_shader(kind).unwrap();
        c.shader_source(s, src).unwrap();
        c.compile_shader(s).unwrap();
        assert!(c.shader_compile_status(s).unwrap(), "{}", c.shader_info_log(s).unwrap());
        c.attach_shader(p, s).unwrap();
    }
    c.link_program(p).unwrap();
    assert!(c.program_link_status(p).unwrap());
    p
}

fn texture(c: &mut Context, unit: u32, w: u32, h: u32, seed: u32) {
    c.active_texture(TEXTURE0 + unit).unwrap();
    let t = c.create_texture();
    c.bind_texture(TEXTURE_2D, t).unwrap();
    let mut x = seed;
    let data: Vec<u8> = (0..w * h * 4)
        .map(|i| {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            if i % 4 == 3 { 255 } else { ((x >> 24) as u8) / 2 + ((i / 4 % w) as u8) / 2 }
        })
        .collect();
    c.tex_image_2d(TEXTURE_2D, 0, RGBA, w, h, 0, RGBA, UNSIGNED_BYTE, Some(&data)).unwrap();
    c.generate_mipmap(TEXTURE_2D).unwrap();
    c.tex_parameter_i(TEXTURE_2D, TEXTURE_MIN_FILTER, LINEAR_MIPMAP_LINEAR as i32).unwrap();
    c.tex_parameter_i(TEXTURE_2D, TEXTURE_MAG_FILTER, LINEAR as i32).unwrap();
}

/// Grid mesh: `nx` x `ny` quads on the unit rectangle with a gentle bulge.
fn grid(nx: usize, ny: usize) -> (Vec<f32>, Vec<u32>) {
    let mut v = Vec::new();
    for j in 0..=ny {
        for i in 0..=nx {
            let (u, w) = (i as f32 / nx as f32, j as f32 / ny as f32);
            let (x, y) = (u * 2.0 - 1.0, w * 2.0 - 1.0);
            let z = 0.2 * (1.0 - x * x) * (1.0 - y * y);
            v.extend([x, y, z, x * 0.3, y * 0.3, 1.0, u, w]);
        }
    }
    let mut idx = Vec::new();
    for j in 0..ny {
        for i in 0..nx {
            let a = (j * (nx + 1) + i) as u32;
            let b = a + 1;
            let c = a + (nx + 1) as u32;
            let d = c + 1;
            idx.extend([a, b, c, b, d, c]);
        }
    }
    (v, idx)
}

fn main() {
    let frames: usize = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(30);
    let (w, h) = (760u32, 760u32);
    let mut c = Context::new_webgl2(w, h).unwrap();
    let p = compile(&mut c);
    c.use_program(p).unwrap();
    texture(&mut c, 0, 1024, 1600, 1);
    texture(&mut c, 1, 1024, 1600, 7);
    let loc = |c: &Context, n: &str| c.get_uniform_location(p, n).unwrap().unwrap();
    let (l_mv, l_pr, l_nm, l_time, l_light, l_mix, l_map, l_det) = (
        loc(&c, "modelViewMatrix"), loc(&c, "projectionMatrix"), loc(&c, "normalMatrix"), loc(&c, "uTime"),
        loc(&c, "uLight"), loc(&c, "uMix"), loc(&c, "map"), loc(&c, "detailMap"),
    );
    c.uniform_i32(l_map, &[0]).unwrap();
    c.uniform_i32(l_det, &[1]).unwrap();
    c.uniform_f32(l_light, &[0.4, 0.8, 1.4]).unwrap();
    c.uniform_f32(l_mix, &[0.3]).unwrap();
    let (verts, idx) = grid(48, 64);
    let vb = c.create_buffer();
    c.bind_buffer(ARRAY_BUFFER, vb).unwrap();
    c.buffer_data(ARRAY_BUFFER, &verts.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<_>>()).unwrap();
    for (i, (size, off)) in [(3, 0usize), (3, 12), (2, 24)].into_iter().enumerate() {
        c.vertex_attrib_pointer(i as u32, size, FLOAT, false, 32, off).unwrap();
        c.enable_vertex_attrib_array(i as u32, true).unwrap();
    }
    let eb = c.create_buffer();
    c.bind_buffer(ELEMENT_ARRAY_BUFFER, eb).unwrap();
    c.buffer_data(ELEMENT_ARRAY_BUFFER, &idx.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<_>>()).unwrap();
    c.enable_depth_test(true);
    c.viewport(0, 0, w, h).unwrap();
    c.clear_color([0.05, 0.05, 0.08, 1.0]);
    // Perspective projection (fov ~ 40 degrees), meshes placed 4.5 units away.
    let f = 1.0 / (20f32.to_radians()).tan();
    let (n, fa) = (0.1f32, 50.0f32);
    let proj = [f, 0., 0., 0., 0., f, 0., 0., 0., 0., (fa + n) / (n - fa), -1., 0., 0., 2. * fa * n / (n - fa), 0.];
    let places = [(-0.75f32, 0.75f32, 0.62f32, 0.35f32), (0.75, 0.75, 0.62, -0.3), (-0.75, -0.75, 0.62, -0.2), (0.75, -0.75, 0.62, 0.25)];
    let mut sum = 0u64;
    let mut total = 0f64;
    for frame in 0..frames + 1 {
        let t0 = Instant::now();
        c.uniform_f32(l_time, &[frame as f32 * 0.016]).unwrap();
        c.clear(COLOR_BUFFER_BIT | DEPTH_BUFFER_BIT).unwrap();
        for (k, &(tx, ty, s, ang)) in places.iter().enumerate() {
            let a = ang + frame as f32 * 0.01 * (k as f32 + 1.0);
            let (sn, cs) = (a.sin(), a.cos());
            // scale s, rotate about Y by a, translate (tx, ty, -4.5)
            let m = [s * cs, 0., -s * sn, 0., 0., s, 0., 0., s * sn, 0., s * cs, 0., tx * 1.6, ty * 1.6, -4.5, 1.];
            c.uniform_matrix4fv(l_mv, false, &m).unwrap();
            c.uniform_matrix4fv(l_pr, false, &proj).unwrap();
            c.uniform_matrix3fv(l_nm, false, &[cs, 0., -sn, 0., 1., 0., sn, 0., cs]).unwrap();
            c.draw_elements(TRIANGLES, idx.len() as u32, UNSIGNED_INT, 0).unwrap();
        }
        let px = c.read_pixels(0, 0, w, h).unwrap();
        let dt = t0.elapsed().as_secs_f64() * 1000.0;
        if frame > 0 {
            total += dt;
        }
        if frame == frames {
            let lit = px.chunks(4).filter(|p| p[..3] != [13, 13, 20]).count();
            sum = px.iter().fold(1469598103934665603u64, |h, &b| (h ^ b as u64).wrapping_mul(1099511628211));
            println!("coverage {:.1} %", lit as f64 * 100.0 / (w * h) as f64);
        }
    }
    println!("frames {frames}  ms/frame {:.2}  checksum {sum:016x}", total / frames as f64);
}
