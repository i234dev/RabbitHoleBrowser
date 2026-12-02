use rabbithole_webgl::{gl::*, Context};

fn setup(size: u32, version: u32, fs: &str) -> (Context, u32) {
    let mut c = if version == 300 { Context::new_webgl2(size, size) } else { Context::new(size, size) }.unwrap();
    let vs = if version == 300 {
        "#version 300 es\nin vec2 p;out vec2 uv;void main(){uv=p*0.5+0.5;gl_Position=vec4(p,0.0,1.0);}"
    } else {
        "attribute vec2 p;varying vec2 uv;void main(){uv=p*0.5+0.5;gl_Position=vec4(p,0.0,1.0);}"
    };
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
    let b = c.create_buffer();
    c.bind_buffer(ARRAY_BUFFER, b).unwrap();
    let bytes: Vec<u8> = [-1f32, -1., 1., -1., -1., 1., 1., 1.].iter().flat_map(|v| v.to_le_bytes()).collect();
    c.buffer_data(ARRAY_BUFFER, &bytes).unwrap();
    let loc = c.get_attrib_location(p, "p").unwrap() as u32;
    c.vertex_attrib_pointer(loc, 2, FLOAT, false, 0, 0).unwrap();
    c.enable_vertex_attrib_array(loc, true).unwrap();
    (c, p)
}

#[test]
fn implicit_level_of_detail_selects_mipmaps_by_screen_footprint() {
    let fs = "precision mediump float;uniform sampler2D t;varying vec2 uv;void main(){gl_FragColor=texture2D(t,uv);}";
    for (size, expected) in [(8u32, [255, 0, 0, 255]), (4, [0, 255, 0, 255]), (2, [0, 0, 255, 255])] {
        let (mut c, _) = setup(size, 100, fs);
        let t = c.create_texture();
        c.bind_texture(TEXTURE_2D, t).unwrap();
        for (level, (dim, color)) in [(8u32, [255u8, 0, 0, 255]), (4, [0, 255, 0, 255]), (2, [0, 0, 255, 255]), (1, [255, 255, 0, 255])].into_iter().enumerate() {
            let data: Vec<u8> = (0..dim * dim).flat_map(|_| color).collect();
            c.tex_image_2d(TEXTURE_2D, level as i32, RGBA, dim, dim, 0, RGBA, UNSIGNED_BYTE, Some(&data)).unwrap();
        }
        c.tex_parameter_i(TEXTURE_2D, TEXTURE_MIN_FILTER, NEAREST_MIPMAP_NEAREST as i32).unwrap();
        c.tex_parameter_i(TEXTURE_2D, TEXTURE_MAG_FILTER, NEAREST as i32).unwrap();
        c.draw_arrays(TRIANGLE_STRIP, 0, 4).unwrap();
        // Sample a pixel that has left and lower neighbours inside the quad.
        let at = (size - 1) as i32;
        assert_eq!(c.read_pixels(at, at, 1, 1).unwrap(), expected, "target {size}");
    }
}

#[test]
fn screen_space_derivatives_of_linear_values() {
    let fs = "#version 300 es\nprecision highp float;in vec2 uv;out vec4 o;void main(){o=vec4(dFdx(gl_FragCoord.x),dFdy(gl_FragCoord.y),fwidth(uv.x)*4.0,1.0);}";
    let (mut c, _) = setup(8, 300, fs);
    c.draw_arrays(TRIANGLE_STRIP, 0, 4).unwrap();
    assert_eq!(c.read_pixels(5, 5, 1, 1).unwrap(), [255, 255, 128, 255]);
}
