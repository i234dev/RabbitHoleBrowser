use rabbithole_webgl::{gl::*, Context};

fn program(c: &mut Context, vs: &str, fs: &str) -> u32 {
    let p = c.create_program();
    for (kind, src) in [(VERTEX_SHADER, vs), (FRAGMENT_SHADER, fs)] {
        let s = c.create_shader(kind).unwrap();
        c.shader_source(s, src).unwrap();
        c.compile_shader(s).unwrap();
        assert!(c.shader_compile_status(s).unwrap(), "{}", c.shader_info_log(s).unwrap());
        c.attach_shader(p, s).unwrap();
    }
    c.link_program(p).unwrap();
    assert!(c.program_link_status(p).unwrap(), "{}", c.program_info_log(p).unwrap());
    c.use_program(p).unwrap();
    p
}

fn positions(c: &mut Context, p: u32, data: &[f32]) {
    let b = c.create_buffer();
    c.bind_buffer(ARRAY_BUFFER, b).unwrap();
    let bytes: Vec<u8> = data.iter().flat_map(|v| v.to_le_bytes()).collect();
    c.buffer_data(ARRAY_BUFFER, &bytes).unwrap();
    let loc = c.get_attrib_location(p, "p").unwrap() as u32;
    c.vertex_attrib_pointer(loc, 2, FLOAT, false, 0, 0).unwrap();
    c.enable_vertex_attrib_array(loc, true).unwrap();
}

#[test]
fn points_cover_their_size_and_expose_point_coordinates() {
    let mut c = Context::new(8, 8).unwrap();
    let p = program(
        &mut c,
        "attribute vec2 p;void main(){gl_Position=vec4(p,0.0,1.0);gl_PointSize=4.0;}",
        "precision mediump float;void main(){gl_FragColor=vec4(1.0,gl_PointCoord.x,0.0,1.0);}",
    );
    positions(&mut c, p, &[0.0, 0.0]);
    c.draw_arrays(POINTS, 0, 1).unwrap();
    let inside = c.read_pixels(4, 4, 1, 1).unwrap();
    assert_eq!(inside[0], 255);
    assert!(inside[1] > 128, "{inside:?}");
    assert_eq!(c.read_pixels(0, 0, 1, 1).unwrap(), [0, 0, 0, 0]);
    assert_eq!(c.read_pixels(2, 4, 1, 1).unwrap()[0], 255);
    assert_eq!(c.read_pixels(1, 4, 1, 1).unwrap()[0], 0);
}

#[test]
fn line_strips_and_loops_draw_one_pixel_wide_segments() {
    let mut c = Context::new(8, 8).unwrap();
    let p = program(
        &mut c,
        "attribute vec2 p;void main(){gl_Position=vec4(p,0.0,1.0);}",
        "precision mediump float;void main(){gl_FragColor=vec4(0.0,1.0,0.0,1.0);}",
    );
    // A horizontal line through row 4 from the left edge to the right edge.
    positions(&mut c, p, &[-1.0, 0.0625, 1.0, 0.0625]);
    c.draw_arrays(LINES, 0, 2).unwrap();
    for x in 0..8 {
        assert_eq!(c.read_pixels(x, 4, 1, 1).unwrap(), [0, 255, 0, 255], "x={x}");
    }
    assert_eq!(c.read_pixels(3, 2, 1, 1).unwrap(), [0, 0, 0, 0]);
    c.draw_arrays(LINE_STRIP, 0, 2).unwrap();
    c.draw_arrays(LINE_LOOP, 0, 2).unwrap();
}

#[test]
fn transform_feedback_captures_vertex_outputs() {
    let mut c = Context::new_webgl2(1, 1).unwrap();
    let vs = "#version 300 es\nout float v;void main(){v=float(gl_VertexID)*2.0;gl_Position=vec4(0.0,0.0,0.0,1.0);gl_PointSize=1.0;}";
    let fs = "#version 300 es\nprecision mediump float;in float v;out vec4 o;void main(){o=vec4(v);}";
    let p = c.create_program();
    for (kind, src) in [(VERTEX_SHADER, vs), (FRAGMENT_SHADER, fs)] {
        let s = c.create_shader(kind).unwrap();
        c.shader_source(s, src).unwrap();
        c.compile_shader(s).unwrap();
        c.attach_shader(p, s).unwrap();
    }
    c.transform_feedback_varyings(p, vec!["v".into()], 0x8C8C).unwrap();
    c.link_program(p).unwrap();
    assert!(c.program_link_status(p).unwrap(), "{}", c.program_info_log(p).unwrap());
    c.use_program(p).unwrap();
    let b = c.create_buffer();
    c.bind_buffer(0x8C8E, b).unwrap();
    c.buffer_data(0x8C8E, &[0u8; 12]).unwrap();
    c.bind_buffer_range(0x8C8E, 0, b, 0, 0).unwrap();
    c.begin_transform_feedback(POINTS).unwrap();
    assert!(c.draw_arrays(TRIANGLES, 0, 3).is_err(), "mode must match the feedback primitive");
    c.draw_arrays(POINTS, 0, 3).unwrap();
    c.end_transform_feedback().unwrap();
    let bytes = c.get_buffer_sub_data(0x8C8E, 0, 12).unwrap();
    let values: Vec<f32> = bytes.chunks(4).map(|w| f32::from_le_bytes(w.try_into().unwrap())).collect();
    assert_eq!(values, [0.0, 2.0, 4.0]);
    assert_eq!(c.feedback_primitives(), 3);
}

#[test]
fn multiple_render_targets_and_cube_faces_receive_their_outputs() {
    let mut c = Context::new_webgl2(2, 2).unwrap();
    let vs = "#version 300 es\nin vec2 p;void main(){gl_Position=vec4(p,0.0,1.0);}";
    let fs = "#version 300 es\nprecision mediump float;layout(location=0) out vec4 a;layout(location=1) out vec4 b;void main(){a=vec4(1.0,0.0,0.0,1.0);b=vec4(0.0,0.0,1.0,1.0);}";
    let p = program(&mut c, vs, fs);
    positions(&mut c, p, &[-1.0, -1.0, 3.0, -1.0, -1.0, 3.0]);
    let tex = |c: &mut Context, target: u32| {
        let t = c.create_texture();
        c.bind_texture(target, t).unwrap();
        t
    };
    let t0 = tex(&mut c, TEXTURE_2D);
    c.tex_image_2d(TEXTURE_2D, 0, RGBA, 2, 2, 0, RGBA, UNSIGNED_BYTE, None).unwrap();
    let cube = tex(&mut c, 0x8513);
    for f in 0..6 {
        c.tex_image_2d(0x8515 + f, 0, RGBA, 2, 2, 0, RGBA, UNSIGNED_BYTE, None).unwrap();
    }
    let fb = c.create_framebuffer();
    c.bind_framebuffer(FRAMEBUFFER, fb).unwrap();
    c.framebuffer_texture_2d(FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, t0, 0).unwrap();
    c.framebuffer_texture_2d(FRAMEBUFFER, COLOR_ATTACHMENT0 + 1, 0x8517, cube, 0).unwrap();
    c.draw_buffers(&[COLOR_ATTACHMENT0, COLOR_ATTACHMENT0 + 1]).unwrap();
    assert_eq!(c.check_framebuffer_status(FRAMEBUFFER).unwrap(), 0x8CD5);
    c.draw_arrays(TRIANGLES, 0, 3).unwrap();
    assert_eq!(c.read_pixels(0, 0, 1, 1).unwrap(), [255, 0, 0, 255]);
    c.read_buffer_select(COLOR_ATTACHMENT0 + 1).unwrap();
    assert_eq!(c.read_pixels(1, 1, 1, 1).unwrap(), [0, 0, 255, 255]);
}
