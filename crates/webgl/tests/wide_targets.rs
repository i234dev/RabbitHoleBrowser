//! Integer and floating-point color attachments (WebGL 2, EXT_color_buffer_float).
use rabbithole_webgl::{gl::*, Context, Error, Unpack};
const VS: &str = "#version 300 es\nin vec2 position;void main(){gl_Position=vec4(position,0.0,1.0);}";
fn program(c: &mut Context, fs: &str) {
    let v = c.create_shader(VERTEX_SHADER).unwrap();
    c.shader_source(v, VS).unwrap();
    c.compile_shader(v).unwrap();
    let f = c.create_shader(FRAGMENT_SHADER).unwrap();
    c.shader_source(f, fs).unwrap();
    c.compile_shader(f).unwrap();
    assert!(c.shader_compile_status(f).unwrap(), "{}", c.shader_info_log(f).unwrap());
    let p = c.create_program();
    c.attach_shader(p, v).unwrap();
    c.attach_shader(p, f).unwrap();
    c.bind_attrib_location(p, 0, "position").unwrap();
    c.link_program(p).unwrap();
    assert!(c.program_link_status(p).unwrap(), "{}", c.program_info_log(p).unwrap());
    c.use_program(p).unwrap();
    let b = c.create_buffer();
    c.bind_buffer(ARRAY_BUFFER, b).unwrap();
    let quad: Vec<u8> = [-1f32, -1., 3., -1., -1., 3.].iter().flat_map(|v| v.to_le_bytes()).collect();
    c.buffer_data(ARRAY_BUFFER, &quad).unwrap();
    c.vertex_attrib_pointer(0, 2, FLOAT, false, 0, 0).unwrap();
    c.enable_vertex_attrib_array(0, true).unwrap();
}
fn target(c: &mut Context, internal: u32, format: u32, ty: u32) -> u32 {
    let t = c.create_texture();
    c.bind_texture(TEXTURE_2D, t).unwrap();
    c.tex_image(TEXTURE_2D, 0, internal, 2, 2, 1, 0, format, ty, None, &Unpack::default()).unwrap();
    let f = c.create_framebuffer();
    c.bind_framebuffer(FRAMEBUFFER, f).unwrap();
    c.framebuffer_texture_2d(FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, t, 0).unwrap();
    f
}
fn words(bytes: &[u8]) -> Vec<u32> {
    bytes.chunks_exact(4).map(|w| u32::from_le_bytes(w.try_into().unwrap())).collect()
}
#[test]
fn integer_targets_draw_clear_and_read_texels() {
    let mut c = Context::new_with_glsl_version(4, 4, 300).unwrap();
    target(&mut c, RGBA32I, RGBA_INTEGER, INT);
    assert_eq!(c.check_framebuffer_status(FRAMEBUFFER).unwrap(), FRAMEBUFFER_COMPLETE);
    assert_eq!(c.clear(COLOR_BUFFER_BIT), Err(Error::InvalidOperation));
    c.clear_buffer(COLOR, 0, &[-7., 8., 9., 10.], 0., 1).unwrap();
    assert_eq!(words(&c.read_pixels_wide(0, 0, 1, 1).unwrap()), vec![-7i32 as u32, 8, 9, 10]);
    assert_eq!(c.clear_buffer(COLOR, 0, &[1., 2., 3., 4.], 0., 0), Err(Error::InvalidOperation));
    program(&mut c, "#version 300 es\nout highp ivec4 o;void main(){o=ivec4(-3,40000,5,-6);}");
    c.draw_arrays(TRIANGLES, 0, 3).unwrap();
    assert_eq!(words(&c.read_pixels_wide(1, 1, 1, 1).unwrap()), vec![-3i32 as u32, 40000, 5, -6i32 as u32]);
    // A float output cannot write an integer buffer.
    program(&mut c, "#version 300 es\nprecision mediump float;out vec4 o;void main(){o=vec4(1.0);}");
    assert_eq!(c.draw_arrays(TRIANGLES, 0, 3), Err(Error::InvalidOperation));
}
#[test]
fn eight_bit_integer_outputs_keep_their_low_bits() {
    let mut c = Context::new_with_glsl_version(4, 4, 300).unwrap();
    target(&mut c, RGBA8UI, RGBA_INTEGER, UNSIGNED_BYTE);
    program(&mut c, "#version 300 es\nout highp uvec4 o;void main(){o=uvec4(300u,255u,1u,7u);}");
    c.draw_arrays(TRIANGLES, 0, 3).unwrap();
    assert_eq!(words(&c.read_pixels_wide(0, 0, 1, 1).unwrap()), vec![44, 255, 1, 7]);
}
#[test]
fn float_targets_need_the_extension_and_keep_unclamped_values() {
    let mut c = Context::new_with_glsl_version(4, 4, 300).unwrap();
    target(&mut c, RGBA32F, RGBA, FLOAT);
    assert_ne!(c.check_framebuffer_status(FRAMEBUFFER).unwrap(), FRAMEBUFFER_COMPLETE);
    c.enable_extension("EXT_color_buffer_float");
    assert_eq!(c.check_framebuffer_status(FRAMEBUFFER).unwrap(), FRAMEBUFFER_COMPLETE);
    program(&mut c, "#version 300 es\nprecision highp float;out vec4 o;void main(){o=vec4(2.5,-1.0,0.25,1.0);}");
    c.draw_arrays(TRIANGLES, 0, 3).unwrap();
    let px: Vec<f32> = words(&c.read_pixels_wide(0, 0, 1, 1).unwrap()).into_iter().map(f32::from_bits).collect();
    assert_eq!(px, vec![2.5, -1.0, 0.25, 1.0]);
    c.clear_color([4.0, 0.5, 0.0, 1.0]);
    c.clear(COLOR_BUFFER_BIT).unwrap();
    let px: Vec<f32> = words(&c.read_pixels_wide(1, 1, 1, 1).unwrap()).into_iter().map(f32::from_bits).collect();
    assert_eq!(px, vec![4.0, 0.5, 0.0, 1.0]);
}
