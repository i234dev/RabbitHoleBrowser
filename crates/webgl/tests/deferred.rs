//! Deferred draws give, bit for bit, what immediate draws give.
use rabbithole_webgl::{default_framebuffer_rasters as rasters, gl::*, Context, Error};

const VERTEX: &str = "attribute vec2 position; uniform vec2 offset; varying vec2 uv; void main(){uv=position*0.5+0.5;gl_Position=vec4(position*0.6+offset,0.0,1.0);}";
const FRAGMENT: &str = "precision mediump float; uniform vec4 tint; uniform sampler2D image; varying vec2 uv; void main(){gl_FragColor=tint*0.5+texture2D(image,uv)*0.5;}";

struct Scene {
    ctx: Context,
    program: u32,
    buffer: u32,
    texture: u32,
    offset: i32,
    tint: i32,
}

fn bytes(v: &[f32]) -> Vec<u8> {
    v.iter().copied().flat_map(f32::to_le_bytes).collect()
}

fn triangle(k: f32) -> Vec<u8> {
    bytes(&[-1., -1., 1., -1. + k, -1. + k, 1.])
}

fn scene() -> Scene {
    let mut ctx = Context::new(16, 16).unwrap();
    let program = ctx.create_program();
    for (kind, source) in [(VERTEX_SHADER, VERTEX), (FRAGMENT_SHADER, FRAGMENT)] {
        let shader = ctx.create_shader(kind).unwrap();
        ctx.shader_source(shader, source).unwrap();
        ctx.compile_shader(shader).unwrap();
        ctx.attach_shader(program, shader).unwrap();
    }
    ctx.link_program(program).unwrap();
    ctx.use_program(program).unwrap();
    let buffer = ctx.create_buffer();
    ctx.bind_buffer(ARRAY_BUFFER, buffer).unwrap();
    ctx.buffer_data(ARRAY_BUFFER, &triangle(0.)).unwrap();
    let attribute = ctx.get_attrib_location(program, "position").unwrap() as u32;
    ctx.vertex_attrib_pointer(attribute, 2, FLOAT, false, 0, 0).unwrap();
    ctx.enable_vertex_attrib_array(attribute, true).unwrap();
    let texture = ctx.create_texture();
    ctx.bind_texture(TEXTURE_2D, texture).unwrap();
    let offset = ctx.get_uniform_location(program, "offset").unwrap().unwrap();
    let tint = ctx.get_uniform_location(program, "tint").unwrap().unwrap();
    let mut scene = Scene { ctx, program, buffer, texture, offset, tint };
    scene.texel([40, 200, 90, 255]);
    scene.ctx.tex_parameter_i(TEXTURE_2D, TEXTURE_MIN_FILTER, NEAREST as i32).unwrap();
    scene.tint([1., 0., 0., 1.]);
    scene
}

impl Scene {
    fn tint(&mut self, v: [f32; 4]) {
        self.ctx.uniform_f32(self.tint, &v).unwrap();
    }
    fn texel(&mut self, v: [u8; 4]) {
        self.ctx.tex_image_2d(TEXTURE_2D, 0, RGBA, 1, 1, 0, RGBA, UNSIGNED_BYTE, Some(&v)).unwrap();
    }
    fn draw(&mut self) {
        self.ctx.draw_arrays(TRIANGLES, 0, 3).unwrap();
    }
    fn pixels(&mut self) -> Vec<u8> {
        self.ctx.flush_deferred();
        self.ctx.framebuffer_rgba().to_vec()
    }
}

#[test]
fn a_deferred_draw_rasterises_only_when_flushed() {
    let mut now = scene();
    now.draw();
    let mut later = scene();
    later.ctx.set_defer_draws(true);
    let before = rasters();
    later.ctx.clear(COLOR_BUFFER_BIT).unwrap();
    later.draw();
    assert_eq!(rasters(), before, "nothing was rasterised");
    assert_eq!(later.ctx.deferred_commands(), 2);
    assert!(later.ctx.framebuffer_rgba().iter().all(|&b| b == 0));
    assert_eq!(later.pixels(), now.pixels());
    assert_eq!(later.ctx.deferred_commands(), 0);
}

thread_local! {
    static DRAWS_UNTIL_STOP: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

/// A page that is closed does not go through all the draws that wait first.
#[test]
fn a_stop_ends_the_replay_between_two_draws() {
    rabbithole_webgl::set_stop_check(|| DRAWS_UNTIL_STOP.with(|left| match left.get() {
        Some(0) => true,
        Some(n) => {
            left.set(Some(n - 1));
            false
        }
        None => false,
    }));
    let mut later = scene();
    later.ctx.set_defer_draws(true);
    for _ in 0..50 {
        later.draw();
    }
    let before = rasters();
    DRAWS_UNTIL_STOP.with(|left| left.set(Some(3)));
    later.ctx.flush_deferred();
    assert_eq!(rasters() - before, 3);
    assert_eq!(later.ctx.deferred_commands(), 0, "the rest is dropped");
    DRAWS_UNTIL_STOP.with(|left| left.set(None));
    let mut now = scene();
    now.draw();
    later.ctx.set_defer_draws(false);
    later.ctx.clear(COLOR_BUFFER_BIT).unwrap();
    later.draw();
    assert_eq!(later.pixels(), now.pixels(), "the context can still be used");
}

#[test]
fn state_changed_after_a_deferred_draw_does_not_alter_it() {
    let mut now = scene();
    now.draw();
    let expected = now.pixels();
    let mut later = scene();
    later.ctx.set_defer_draws(true);
    later.draw();
    later.tint([0., 1., 0., 1.]);
    later.texel([255, 255, 255, 255]);
    later.ctx.buffer_sub_data(ARRAY_BUFFER, 0, &triangle(1.)).unwrap();
    later.ctx.buffer_data(ARRAY_BUFFER, &triangle(2.)).unwrap();
    later.ctx.uniform_f32(later.offset, &[0.4, 0.4]).unwrap();
    later.ctx.tex_parameter_i(TEXTURE_2D, TEXTURE_WRAP_S, CLAMP_TO_EDGE as i32).unwrap();
    later.ctx.viewport(0, 0, 3, 3).unwrap();
    later.ctx.delete_buffer(later.buffer).unwrap();
    later.ctx.delete_texture(later.texture).unwrap();
    later.ctx.use_program(0).unwrap();
    later.ctx.delete_program(later.program).unwrap();
    assert_eq!(later.pixels(), expected);
}

#[test]
fn a_mix_of_deferred_and_forced_draws_equals_drawing_at_once() {
    for seed in 1..40u64 {
        let mut now = scene();
        let mut later = scene();
        let mut state = seed.wrapping_mul(0x9e3779b97f4a7c15);
        let mut next = move |n: u32| {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((state >> 33) % n as u64) as u32
        };
        let mut defer = true;
        for _ in 0..60 {
            let (op, a, b) = (next(12), next(256), next(256));
            let f = |v: u32| v as f32 / 255.;
            for (s, lazy) in [(&mut now, false), (&mut later, true)] {
                s.ctx.set_defer_draws(lazy && defer);
                match op {
                    0 => s.tint([f(a), f(b), f(a ^ b), 1.]),
                    1 => s.texel([a as u8, b as u8, (a + b) as u8, 255]),
                    2 => s.ctx.uniform_f32(s.offset, &[f(a) - 0.5, f(b) - 0.5]).unwrap(),
                    3 => s.ctx.buffer_sub_data(ARRAY_BUFFER, 0, &triangle(f(a))).unwrap(),
                    4 => {
                        s.ctx.clear_color([f(a), f(b), 0., 1.]);
                        s.ctx.clear(COLOR_BUFFER_BIT).unwrap();
                    }
                    5 => s.ctx.enable_scissor(a & 1 != 0),
                    6 => s.ctx.scissor((a % 8) as i32, (b % 8) as i32, 9, 9).unwrap(),
                    7 => {
                        // A read in the middle of the frame.
                        if lazy {
                            s.ctx.flush_deferred();
                        }
                        s.ctx.read_pixels(0, 0, 16, 16).unwrap();
                    }
                    _ => s.draw(),
                }
            }
            if op == 7 {
                assert_eq!(now.ctx.read_pixels(0, 0, 16, 16).unwrap(), later.ctx.read_pixels(0, 0, 16, 16).unwrap(), "seed {seed}");
            }
            if a % 16 == 0 {
                // Presentation: both buffers are cleared for the next frame.
                let presented = now.ctx.framebuffer_rgba().to_vec();
                let drew = now.ctx.default_framebuffer_drawn();
                // Without a deferred picture the planes held the frame, which
                // the embedder copies before presenting.
                let planes = later.ctx.default_framebuffer_drawn().then(|| later.ctx.framebuffer_rgba().to_vec());
                now.ctx.present_drawing_buffer();
                later.ctx.present_drawing_buffer();
                if drew {
                    let seen = later.ctx.take_deferred_presentation().map(Result::unwrap).or(planes);
                    assert_eq!(seen, Some(presented), "seed {seed}");
                }
                defer = b & 3 != 0;
            }
        }
        assert_eq!(later.pixels(), now.pixels(), "seed {seed}");
    }
}

#[test]
fn a_presented_frame_is_replayed_over_a_cleared_buffer() {
    let mut now = scene();
    now.draw();
    let first = now.pixels();
    let mut later = scene();
    later.ctx.set_defer_draws(true);
    later.draw();
    let before = rasters();
    later.ctx.present_drawing_buffer();
    assert!(later.ctx.has_deferred_presentation());
    assert_eq!(rasters(), before);
    // The next frame is already being drawn, and reads back cleared until then.
    assert!(later.ctx.read_pixels(0, 0, 16, 16).unwrap().iter().all(|&b| b == 0));
    later.tint([0., 0., 1., 1.]);
    later.draw();
    assert_eq!(later.ctx.take_deferred_presentation().map(Result::unwrap), Some(first));
    assert!(!later.ctx.has_deferred_presentation());
    assert_eq!(later.ctx.deferred_commands(), 1, "the frame being drawn is untouched");
    // Presenting a frame that drew nothing keeps the earlier picture.
    later.ctx.present_drawing_buffer();
    later.ctx.present_drawing_buffer();
    now.ctx.present_drawing_buffer();
    now.tint([0., 0., 1., 1.]);
    now.draw();
    assert_eq!(later.ctx.take_deferred_presentation().map(Result::unwrap), Some(now.pixels()));
}

#[test]
fn a_deferred_draw_reports_the_same_errors_and_records_nothing() {
    let mut s = scene();
    s.ctx.set_defer_draws(true);
    let before = rasters();
    assert_eq!(s.ctx.clear(0x1), Err(Error::InvalidValue));
    assert_eq!(s.ctx.draw_arrays(0x77, 0, 3), Err(Error::InvalidEnum));
    assert_eq!(s.ctx.draw_elements(TRIANGLES, 3, 0x1234, 0), Err(Error::InvalidEnum));
    // Reading past the end of the vertex buffer.
    assert_eq!(s.ctx.draw_arrays(TRIANGLES, 0, 30), Err(Error::InvalidOperation));
    s.ctx.use_program(0).unwrap();
    assert_eq!(s.ctx.draw_arrays(TRIANGLES, 0, 3), Err(Error::InvalidOperation));
    assert_eq!((s.ctx.deferred_commands(), rasters()), (0, before));
}

#[test]
fn a_frame_of_too_many_commands_is_rasterised() {
    let mut s = scene();
    s.ctx.set_defer_draws(true);
    let before = rasters();
    for _ in 0..2048 {
        s.ctx.clear(COLOR_BUFFER_BIT).unwrap();
    }
    assert_eq!((s.ctx.deferred_commands(), rasters() - before), (2048, 0));
    s.ctx.clear(COLOR_BUFFER_BIT).unwrap();
    assert_eq!((s.ctx.deferred_commands(), rasters() - before), (0, 2049));
    // Until the next presentation the frame goes on unrecorded.
    s.ctx.clear(COLOR_BUFFER_BIT).unwrap();
    assert_eq!(s.ctx.deferred_commands(), 0);
}

#[test]
fn a_frame_holding_too_many_old_versions_is_rasterised() {
    let mut s = scene();
    let mut large = triangle(0.);
    large.resize(8 << 20, 0);
    s.ctx.buffer_data(ARRAY_BUFFER, &large).unwrap();
    s.ctx.set_defer_draws(true);
    let before = rasters();
    // Re-uploading between draws keeps one old version alive per draw.
    for _ in 0..9 {
        s.ctx.buffer_data(ARRAY_BUFFER, &large).unwrap();
        s.draw();
    }
    assert_eq!(rasters(), before);
    s.ctx.buffer_data(ARRAY_BUFFER, &large).unwrap();
    s.draw();
    assert_eq!((s.ctx.deferred_commands(), rasters() - before), (0, 10));
}
