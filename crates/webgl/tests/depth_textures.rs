//! WEBGL_depth_texture and WEBGL_color_buffer_float in a WebGL 1 context.
use rabbithole_webgl::{gl::*, Context, Error};

const DEPTH: &str = "WEBGL_depth_texture";
const VS: &str = "attribute vec3 p;varying vec2 uv;void main(){uv=p.xy*0.5+0.5;gl_Position=vec4(p,1.0);gl_PointSize=2.0;}";
const FORMATS: [(u32, u32, u32); 3] = [
    (DEPTH_COMPONENT, UNSIGNED_SHORT, DEPTH_ATTACHMENT),
    (DEPTH_COMPONENT, UNSIGNED_INT, DEPTH_ATTACHMENT),
    (DEPTH_STENCIL, UNSIGNED_INT_24_8, DEPTH_STENCIL_ATTACHMENT),
];

fn context(extensions: &[&str]) -> Context {
    let mut c = Context::new(4, 4).unwrap();
    extensions.iter().for_each(|e| c.enable_extension(e));
    c
}
fn program(c: &mut Context, fs: &str) -> u32 {
    let p = c.create_program();
    for (kind, src) in [(VERTEX_SHADER, VS), (FRAGMENT_SHADER, fs)] {
        let s = c.create_shader(kind).unwrap();
        c.shader_source(s, src).unwrap();
        c.compile_shader(s).unwrap();
        assert!(c.shader_compile_status(s).unwrap(), "{}", c.shader_info_log(s).unwrap());
        c.attach_shader(p, s).unwrap();
    }
    c.bind_attrib_location(p, 0, "p").unwrap();
    c.link_program(p).unwrap();
    assert!(c.program_link_status(p).unwrap(), "{}", c.program_info_log(p).unwrap());
    c.use_program(p).unwrap();
    p
}
fn vertices(c: &mut Context, v: &[f32]) {
    let b = c.create_buffer();
    c.bind_buffer(ARRAY_BUFFER, b).unwrap();
    c.buffer_data(ARRAY_BUFFER, &v.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>()).unwrap();
    c.vertex_attrib_pointer(0, 3, FLOAT, false, 0, 0).unwrap();
    c.enable_vertex_attrib_array(0, true).unwrap();
}
/// A bound 2D texture without mipmaps.
fn texture(c: &mut Context, filter: u32) -> u32 {
    let t = c.create_texture();
    c.bind_texture(TEXTURE_2D, t).unwrap();
    for (name, value) in [(TEXTURE_MIN_FILTER, filter), (TEXTURE_MAG_FILTER, filter), (TEXTURE_WRAP_S, CLAMP_TO_EDGE), (TEXTURE_WRAP_T, CLAMP_TO_EDGE)] {
        c.tex_parameter_i(TEXTURE_2D, name, value as i32).unwrap();
    }
    t
}
fn status(c: &Context) -> u32 {
    c.check_framebuffer_status(FRAMEBUFFER).unwrap()
}
const SHOW: &str = "precision highp float;uniform sampler2D t;varying vec2 uv;void main(){gl_FragColor=vec4(texture2D(t,uv).r,0.0,0.0,1.0);}";
const QUAD: [f32; 12] = [-1., -1., 0., 1., -1., 0., -1., 1., 0., 1., 1., 0.];

#[test]
fn the_formats_need_the_extension() {
    for (format, ty, _) in FORMATS {
        let mut c = context(&[]);
        texture(&mut c, NEAREST);
        assert!(matches!(c.tex_image_2d(TEXTURE_2D, 0, format, 1, 1, 0, format, ty, None), Err(Error::InvalidEnum | Error::InvalidValue)));
        c.enable_extension(DEPTH);
        c.tex_image_2d(TEXTURE_2D, 0, format, 1, 1, 0, format, ty, None).unwrap();
    }
}

#[test]
fn only_an_empty_level_zero_of_a_2d_texture_is_allowed() {
    for (format, ty, _) in FORMATS {
        let mut c = context(&[DEPTH]);
        let refused = Err(Error::InvalidOperation);
        let cube = c.create_texture();
        c.bind_texture(TEXTURE_CUBE_MAP, cube).unwrap();
        for face in 0..6 {
            assert_eq!(c.tex_image_2d(TEXTURE_CUBE_MAP_POSITIVE_X + face, 0, format, 1, 1, 0, format, ty, None), refused);
        }
        texture(&mut c, NEAREST);
        assert_eq!(c.tex_image_2d(TEXTURE_2D, 1, format, 1, 1, 0, format, ty, None), refused);
        assert_eq!(c.tex_image_2d(TEXTURE_2D, 0, format, 1, 1, 0, format, ty, Some(&[0; 4])), refused);
        assert_eq!(c.tex_image_rgba8(TEXTURE_2D, 0, format, format, ty, 1, 1, 1, &[0; 4], false, false), refused);
        assert_eq!(c.copy_tex_image_2d(TEXTURE_2D, 0, format, 0, 0, 1, 1, 0), refused);
        c.tex_image_2d(TEXTURE_2D, 0, format, 3, 5, 0, format, ty, None).unwrap();
        assert_eq!(c.tex_sub_image_2d(TEXTURE_2D, 0, 0, 0, 1, 1, format, ty, &[0; 4]), refused);
        assert_eq!(c.tex_sub_image_rgba8(TEXTURE_2D, 0, 0, 0, 0, 1, 1, 1, format, ty, &[0; 4], false, false), refused);
        assert_eq!(c.copy_tex_sub_image(TEXTURE_2D, 0, 0, 0, 0, 0, 0, 1, 1), refused);
        assert_eq!(c.generate_mipmap(TEXTURE_2D), refused);
        assert_eq!(c.tex_image_2d(TEXTURE_2D, 0, format, 4097, 1, 0, format, ty, None), Err(Error::InvalidValue));
    }
}

#[test]
fn format_and_type_must_belong_together() {
    let mut c = context(&[DEPTH, "OES_texture_float"]);
    texture(&mut c, NEAREST);
    for (format, ty) in [
        (DEPTH_COMPONENT, UNSIGNED_BYTE),
        (DEPTH_COMPONENT, FLOAT),
        (DEPTH_COMPONENT, UNSIGNED_INT_24_8),
        (DEPTH_STENCIL, UNSIGNED_SHORT),
        (DEPTH_STENCIL, UNSIGNED_INT),
        (RGBA, UNSIGNED_SHORT),
        (RGBA, UNSIGNED_INT),
        (RGBA, UNSIGNED_INT_24_8),
    ] {
        assert_eq!(c.tex_image_2d(TEXTURE_2D, 0, format, 1, 1, 0, format, ty, None), Err(Error::InvalidOperation), "{format:#x} {ty:#x}");
    }
    assert_eq!(c.tex_image_2d(TEXTURE_2D, 0, DEPTH_COMPONENT, 1, 1, 0, DEPTH_STENCIL, UNSIGNED_INT_24_8, None), Err(Error::InvalidOperation));
    // The sized formats belong to WebGL 2.
    assert_eq!(c.tex_image_2d(TEXTURE_2D, 0, DEPTH_COMPONENT16, 1, 1, 0, DEPTH_COMPONENT, UNSIGNED_SHORT, None), Err(Error::InvalidValue));
}

#[test]
fn each_format_completes_its_own_attachment_point_only() {
    for (format, ty, point) in FORMATS {
        let mut c = context(&[DEPTH]);
        let t = texture(&mut c, NEAREST);
        c.tex_image_2d(TEXTURE_2D, 0, format, 2, 2, 0, format, ty, None).unwrap();
        let color = texture(&mut c, NEAREST);
        c.tex_image_2d(TEXTURE_2D, 0, RGBA, 2, 2, 0, RGBA, UNSIGNED_BYTE, None).unwrap();
        let f = c.create_framebuffer();
        c.bind_framebuffer(FRAMEBUFFER, f).unwrap();
        c.framebuffer_texture_2d(FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, color, 0).unwrap();
        for other in [DEPTH_ATTACHMENT, STENCIL_ATTACHMENT, DEPTH_STENCIL_ATTACHMENT] {
            c.framebuffer_texture_2d(FRAMEBUFFER, other, TEXTURE_2D, t, 0).unwrap();
            assert_eq!(status(&c) == FRAMEBUFFER_COMPLETE, other == point, "{format:#x} at {other:#x}");
            assert_eq!(c.clear(DEPTH_BUFFER_BIT).is_ok(), other == point);
            c.framebuffer_texture_2d(FRAMEBUFFER, other, TEXTURE_2D, 0, 0).unwrap();
        }
        c.framebuffer_texture_2d(FRAMEBUFFER, point, TEXTURE_2D, t, 0).unwrap();
        c.bind_texture(TEXTURE_2D, t).unwrap();
        c.tex_image_2d(TEXTURE_2D, 0, format, 2, 3, 0, format, ty, None).unwrap();
        assert_eq!(status(&c), FRAMEBUFFER_INCOMPLETE_DIMENSIONS);
    }
}

#[test]
fn a_shader_reads_the_depth_that_was_drawn() {
    for (format, ty, point) in FORMATS {
        for filter in [NEAREST, LINEAR] {
            let mut c = context(&[DEPTH]);
            let depth = texture(&mut c, filter);
            // (Not a power of two.)
            c.tex_image_2d(TEXTURE_2D, 0, format, 3, 3, 0, format, ty, None).unwrap();
            let f = c.create_framebuffer();
            c.bind_framebuffer(FRAMEBUFFER, f).unwrap();
            c.framebuffer_texture_2d(FRAMEBUFFER, point, TEXTURE_2D, depth, 0).unwrap();
            assert_eq!(status(&c), FRAMEBUFFER_COMPLETE);
            c.viewport(0, 0, 3, 3).unwrap();
            c.clear_depth(1.0);
            c.clear(DEPTH_BUFFER_BIT).unwrap();
            c.enable_depth_test(true);
            program(&mut c, SHOW);
            // A quad at depth 0.25; drawing with the texture bound is a feedback loop.
            vertices(&mut c, &QUAD.chunks(3).flat_map(|v| [v[0], v[1], -0.5]).collect::<Vec<_>>());
            assert_eq!(c.draw_arrays(TRIANGLE_STRIP, 0, 4), Err(Error::InvalidOperation));
            c.bind_texture(TEXTURE_2D, 0).unwrap();
            c.draw_arrays(TRIANGLE_STRIP, 0, 4).unwrap();
            c.bind_framebuffer(FRAMEBUFFER, 0).unwrap();
            c.bind_texture(TEXTURE_2D, depth).unwrap();
            c.viewport(0, 0, 4, 4).unwrap();
            c.draw_arrays(TRIANGLE_STRIP, 0, 4).unwrap();
            for (x, y) in [(0, 0), (2, 1), (3, 3)] {
                assert_eq!(c.read_pixels(x, y, 1, 1).unwrap(), [64, 0, 0, 255], "{format:#x} {ty:#x} {filter:#x}");
            }
        }
    }
}

/// Points into a float image and a depth texture, their depth kept in the
/// alpha channel, then a full-screen pass that shades and writes the depth.
#[test]
fn points_drawn_into_a_float_target_are_shown_by_a_second_pass() {
    let mut c = context(&[DEPTH, "OES_texture_float", "EXT_frag_depth"]);
    let color = texture(&mut c, NEAREST);
    c.tex_image_2d(TEXTURE_2D, 0, RGBA, 4, 4, 0, RGBA, FLOAT, None).unwrap();
    let depth = texture(&mut c, NEAREST);
    c.tex_image_2d(TEXTURE_2D, 0, DEPTH_COMPONENT, 4, 4, 0, DEPTH_COMPONENT, UNSIGNED_INT, None).unwrap();
    let f = c.create_framebuffer();
    c.bind_framebuffer(FRAMEBUFFER, f).unwrap();
    c.framebuffer_texture_2d(FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, color, 0).unwrap();
    c.framebuffer_texture_2d(FRAMEBUFFER, DEPTH_ATTACHMENT, TEXTURE_2D, depth, 0).unwrap();
    assert_eq!(status(&c), FRAMEBUFFER_COMPLETE);
    c.bind_texture(TEXTURE_2D, 0).unwrap();
    c.clear_depth(1.0);
    c.clear(COLOR_BUFFER_BIT | DEPTH_BUFFER_BIT).unwrap();
    c.enable_depth_test(true);
    program(&mut c, "precision highp float;void main(){gl_FragColor=vec4(0.0,1.0,0.0,9.5+gl_FragCoord.z);}");
    // The farther point comes second and must lose.
    vertices(&mut c, &[-0.5, -0.5, 0.0, -0.5, -0.5, 0.5]);
    c.draw_arrays(POINTS, 0, 2).unwrap();
    let wide = c.read_pixels_wide(0, 0, 1, 1).unwrap();
    assert_eq!(wide.chunks(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect::<Vec<_>>(), [0., 1., 0., 10.]);
    c.bind_framebuffer(FRAMEBUFFER, 0).unwrap();
    c.bind_texture(TEXTURE_2D, color).unwrap();
    c.clear_color([0., 0., 1., 1.]);
    c.clear(COLOR_BUFFER_BIT | DEPTH_BUFFER_BIT).unwrap();
    program(&mut c, "#extension GL_EXT_frag_depth : enable\nprecision highp float;uniform sampler2D t;varying vec2 uv;void main(){vec4 c=texture2D(t,uv);gl_FragColor=vec4(c.rgb*(c.a/20.0),1.0);gl_FragDepthEXT=0.5;if(c.a==0.0){discard;}}");
    vertices(&mut c, &QUAD);
    c.draw_arrays(TRIANGLE_STRIP, 0, 4).unwrap();
    assert_eq!(c.read_pixels(0, 0, 1, 1).unwrap(), [0, 128, 0, 255]);
    assert_eq!(c.read_pixels(3, 3, 1, 1).unwrap(), [0, 0, 255, 255]);
}

/// A framebuffer with a 2x2 image of `format` and `ty`; whether it is complete.
fn target(c: &mut Context, format: u32, ty: u32) -> bool {
    let t = texture(c, NEAREST);
    c.tex_image_2d(TEXTURE_2D, 0, format, 2, 2, 0, format, ty, None).unwrap();
    let f = c.create_framebuffer();
    c.bind_framebuffer(FRAMEBUFFER, f).unwrap();
    c.framebuffer_texture_2d(FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, t, 0).unwrap();
    status(c) == FRAMEBUFFER_COMPLETE
}

#[test]
fn float_images_are_drawn_into_with_their_extensions_only() {
    for (textures, targets, ty, sized, other) in [
        ("OES_texture_float", "WEBGL_color_buffer_float", FLOAT, RGBA32F, RGBA16F),
        ("OES_texture_half_float", "EXT_color_buffer_half_float", HALF_FLOAT_OES, RGBA16F, RGBA32F),
    ] {
        let mut c = context(&[textures]);
        for format in [RGB, LUMINANCE, LUMINANCE_ALPHA, ALPHA] {
            assert!(!target(&mut c, format, ty));
        }
        assert!(target(&mut c, RGBA, ty));
        // Renderbuffers and the component type need the extension by name.
        let r = c.create_renderbuffer();
        c.bind_renderbuffer(RENDERBUFFER, r).unwrap();
        assert_eq!(c.renderbuffer_storage(RENDERBUFFER, sized, 2, 2), Err(Error::InvalidEnum));
        assert_eq!(c.framebuffer_attachment_parameter(FRAMEBUFFER, COLOR_ATTACHMENT0, 0x8211), Err(Error::InvalidEnum));
        c.enable_extension(targets);
        assert_eq!(c.framebuffer_attachment_parameter(FRAMEBUFFER, COLOR_ATTACHMENT0, 0x8211), Ok(FLOAT));
        c.renderbuffer_storage(RENDERBUFFER, sized, 2, 2).unwrap();
        c.framebuffer_renderbuffer(FRAMEBUFFER, COLOR_ATTACHMENT0, RENDERBUFFER, r).unwrap();
        assert_eq!(status(&c), FRAMEBUFFER_COMPLETE);
        for format in [other, RGB16F, R32F, RGBA8, DEPTH_COMPONENT24] {
            assert_eq!(c.renderbuffer_storage(RENDERBUFFER, format, 2, 2), Err(Error::InvalidEnum), "{format:#x}");
        }
    }
}

#[test]
fn float_targets_blend_and_copy_into_float_textures() {
    for (extension, ty) in [("OES_texture_float", FLOAT), ("OES_texture_half_float", HALF_FLOAT_OES)] {
        let mut c = context(&[extension]);
        assert!(target(&mut c, RGBA, ty));
        c.bind_texture(TEXTURE_2D, 0).unwrap();
        c.clear_color([8., 16., 32., 4.]);
        c.clear(COLOR_BUFFER_BIT).unwrap();
        program(&mut c, "precision highp float;void main(){gl_FragColor=vec4(2.0,4.0,8.0,16.0);}");
        vertices(&mut c, &QUAD);
        c.viewport(0, 0, 2, 2).unwrap();
        c.enable_blend(true);
        c.blend_func(ONE, ONE).unwrap();
        c.draw_arrays(TRIANGLE_STRIP, 0, 4).unwrap();
        c.enable_blend(false);
        let source = c.framebuffer_binding(FRAMEBUFFER).unwrap();
        c.viewport(0, 0, 4, 4).unwrap();
        for (format, shown) in [(RGBA, [10., 20., 40., 20.]), (RGB, [10., 20., 40., 1.]), (LUMINANCE, [10., 10., 10., 1.]), (LUMINANCE_ALPHA, [10., 10., 10., 20.]), (ALPHA, [0., 0., 0., 20.])] {
            c.bind_framebuffer(FRAMEBUFFER, source).unwrap();
            texture(&mut c, NEAREST);
            c.copy_tex_image_2d(TEXTURE_2D, 0, format, 0, 0, 2, 2, 0).unwrap();
            c.copy_tex_sub_image(TEXTURE_2D, 0, 0, 0, 0, 1, 1, 1, 1).unwrap();
            c.bind_framebuffer(FRAMEBUFFER, 0).unwrap();
            program(&mut c, "precision highp float;uniform sampler2D t;void main(){gl_FragColor=texture2D(t,vec2(0.1))/80.0;}");
            c.draw_arrays(TRIANGLE_STRIP, 0, 4).unwrap();
            assert_eq!(c.read_pixels(0, 0, 1, 1).unwrap(), shown.map(|v: f32| (v / 80. * 255.).round() as u8), "{format:#x} {ty:#x}");
        }
    }
}

#[test]
fn part_of_a_float_texture_can_be_replaced() {
    let mut c = context(&[]);
    texture(&mut c, NEAREST);
    for ty in [FLOAT, HALF_FLOAT_OES] {
        assert_eq!(c.tex_image_2d(TEXTURE_2D, 0, RGBA, 1, 1, 0, RGBA, ty, None), Err(Error::InvalidEnum));
    }
    let mut c = context(&["OES_texture_float", "OES_texture_half_float"]);
    texture(&mut c, NEAREST);
    c.tex_image_2d(TEXTURE_2D, 0, RGBA, 2, 2, 0, RGBA, FLOAT, None).unwrap();
    c.tex_sub_image_2d(TEXTURE_2D, 0, 1, 1, 1, 1, RGBA, FLOAT, &[0; 16]).unwrap();
    for ty in [UNSIGNED_BYTE, HALF_FLOAT_OES] {
        assert_eq!(c.tex_sub_image_2d(TEXTURE_2D, 0, 0, 0, 1, 1, RGBA, ty, &[0; 16]), Err(Error::InvalidOperation));
    }
    c.tex_image_2d(TEXTURE_2D, 0, RGBA, 2, 2, 0, RGBA, UNSIGNED_BYTE, None).unwrap();
    assert_eq!(c.tex_sub_image_2d(TEXTURE_2D, 0, 0, 0, 1, 1, RGBA, FLOAT, &[0; 16]), Err(Error::InvalidOperation));
}
