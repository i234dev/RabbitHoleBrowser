use super::*;
use crate::gl;
use crate::wire::tests::{any_of_each, Rng};

/// A context with objects of every sort under small ids.
fn busy() -> Context {
    let mut c = Context::new_webgl2(4, 4).unwrap();
    let program = c.create_program();
    for (kind, source) in [
        (gl::VERTEX_SHADER, "#version 300 es\nin vec2 p;uniform float z;void main(){gl_Position=vec4(p,z,1.0);}"),
        (gl::FRAGMENT_SHADER, "#version 300 es\nprecision mediump float;uniform vec4 t;out vec4 o;void main(){o=t;}"),
    ] {
        let shader = c.create_shader(kind).unwrap();
        c.shader_source(shader, source).unwrap();
        c.compile_shader(shader).unwrap();
        c.attach_shader(program, shader).unwrap();
    }
    c.link_program(program).unwrap();
    assert!(c.program_link_status(program).unwrap());
    c.use_program(program).unwrap();
    let buffer = c.create_buffer();
    c.bind_buffer(gl::ARRAY_BUFFER, buffer).unwrap();
    c.buffer_data(gl::ARRAY_BUFFER, &[0; 64]).unwrap();
    let texture = c.create_texture();
    c.bind_texture(gl::TEXTURE_2D, texture).unwrap();
    c.create_sampler();
    c.create_vertex_array().unwrap();
    c.create_framebuffer();
    let renderbuffer = c.create_renderbuffer();
    c.bind_renderbuffer(gl::RENDERBUFFER, renderbuffer).unwrap();
    c
}

#[test]
fn what_is_not_a_state_change_leaves_the_context_alone() {
    let mut context = busy();
    let before = format!("{context:?}");
    let counters = (context.next_id, context.next_location);
    let mut rng = Rng(0xc1a55);
    let mut succeeded = 0;
    for _ in 0..1500 {
        for command in any_of_each(&mut rng) {
            if command.changes_state() {
                continue;
            }
            assert_ne!(command.is_query(), command.needs_pixels());
            let text = format!("{command:?}");
            succeeded += usize::from(command.execute(&mut context, true).is_ok());
            assert_eq!((context.next_id, context.next_location), counters, "{text}");
        }
    }
    assert!(succeeded > 1000, "only {succeeded} reached an object");
    assert_eq!(format!("{context:?}"), before);
}

#[test]
fn reading_without_an_alpha_channel_is_opaque_inside_the_buffer() {
    for alpha in [false, true] {
        let mut c = Context::new(1, 1).unwrap();
        let Ok(Reply::Bytes(bytes)) = Command::ReadPixels(0, 0, 2, 1).execute(&mut c, alpha) else { panic!() };
        assert_eq!(bytes[3], if alpha { 0 } else { 255 });
        assert_eq!(bytes[7], 0, "outside the buffer");
    }
}
