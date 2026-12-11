use rabbithole_webgl::{gl::*, Context, Error};

const COLOR_ATTACHMENT1: u32 = COLOR_ATTACHMENT0 + 1;
const COLOR_ATTACHMENT2: u32 = COLOR_ATTACHMENT0 + 2;
const COLOR_ATTACHMENT3: u32 = COLOR_ATTACHMENT0 + 3;
const VS: &str = "attribute vec2 p;void main(){gl_Position=vec4(p,0.0,1.0);}";

fn compile(c: &mut Context, kind: u32, source: &str) -> Result<u32, String> {
    let s = c.create_shader(kind).unwrap();
    c.shader_source(s, source).unwrap();
    c.compile_shader(s).unwrap();
    if c.shader_compile_status(s).unwrap() { Ok(s) } else { Err(c.shader_info_log(s).unwrap().to_string()) }
}

fn use_program(c: &mut Context, fs: &str) {
    let p = c.create_program();
    for (kind, src) in [(VERTEX_SHADER, VS), (FRAGMENT_SHADER, fs)] {
        let s = compile(c, kind, src).unwrap();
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
}

/// A framebuffer with `n` 2x2 RGBA textures on COLOR_ATTACHMENT0..n, and one framebuffer per texture for readback.
fn targets(c: &mut Context, n: usize) -> (u32, Vec<u32>) {
    let f = c.create_framebuffer();
    c.bind_framebuffer(FRAMEBUFFER, f).unwrap();
    let mut readers = Vec::new();
    for i in 0..n {
        let t = c.create_texture();
        c.bind_texture(TEXTURE_2D, t).unwrap();
        c.tex_image_2d(TEXTURE_2D, 0, RGBA, 2, 2, 0, RGBA, UNSIGNED_BYTE, None).unwrap();
        c.framebuffer_texture_2d(FRAMEBUFFER, COLOR_ATTACHMENT0 + i as u32, TEXTURE_2D, t, 0).unwrap();
        let r = c.create_framebuffer();
        c.bind_framebuffer(FRAMEBUFFER, r).unwrap();
        c.framebuffer_texture_2d(FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, t, 0).unwrap();
        readers.push(r);
        c.bind_framebuffer(FRAMEBUFFER, f).unwrap();
    }
    (f, readers)
}

fn read(c: &mut Context, reader: u32) -> Vec<u8> {
    c.bind_framebuffer(FRAMEBUFFER, reader).unwrap();
    c.read_pixels(0, 0, 1, 1).unwrap()
}

const MRT: &str = "#extension GL_EXT_draw_buffers : require\nprecision mediump float;\nvoid main(){gl_FragData[0]=vec4(1.0,0.0,0.0,1.0);gl_FragData[1]=vec4(0.0,1.0,0.0,1.0);gl_FragData[2]=vec4(0.0,0.0,1.0,1.0);gl_FragData[3]=vec4(1.0,1.0,0.0,1.0);}";

#[test]
fn shaders_need_the_extension_enabled_and_see_four_draw_buffers_with_it() {
    let mut c = Context::new(2, 2).unwrap();
    assert!(compile(&mut c, FRAGMENT_SHADER, MRT).is_err(), "require must fail before getExtension");
    assert!(compile(&mut c, FRAGMENT_SHADER, "#extension GL_EXT_draw_buffers : enable\nprecision mediump float;void main(){gl_FragData[0]=vec4(1.0);}").is_ok(), "#extension enable alone is harmless");
    let wide = "precision mediump float;void main(){gl_FragData[1]=vec4(1.0);}";
    assert!(compile(&mut c, FRAGMENT_SHADER, wide).is_err());
    c.enable_extension("WEBGL_draw_buffers");
    assert!(compile(&mut c, FRAGMENT_SHADER, MRT).is_ok());
    // Without the #extension line the shader still sees a single draw buffer.
    assert!(compile(&mut c, FRAGMENT_SHADER, wide).is_err());
    let defined = "#ifndef GL_EXT_draw_buffers\n#error missing macro\n#endif\nprecision mediump float;void main(){gl_FragColor=vec4(1.0);}";
    assert!(compile(&mut c, FRAGMENT_SHADER, defined).is_ok());
    let limit = "#extension GL_EXT_draw_buffers : require\nprecision mediump float;void main(){gl_FragData[0]=vec4(gl_MaxDrawBuffers==4?1.0:0.0);}";
    assert!(compile(&mut c, FRAGMENT_SHADER, limit).is_ok());
    let mut plain = Context::new(2, 2).unwrap();
    assert!(compile(&mut plain, FRAGMENT_SHADER, "#ifdef GL_EXT_draw_buffers\n#error present\n#endif\nvoid main(){}").is_ok());
}

#[test]
fn fragment_data_reaches_the_draw_buffer_with_the_same_index() {
    let mut c = Context::new(2, 2).unwrap();
    assert_eq!(c.draw_buffers(&[NONE]), Err(Error::InvalidOperation));
    c.enable_extension("WEBGL_draw_buffers");
    use_program(&mut c, MRT);
    let (f, readers) = targets(&mut c, 4);
    c.bind_framebuffer(FRAMEBUFFER, f).unwrap();
    c.draw_buffers(&[COLOR_ATTACHMENT0, COLOR_ATTACHMENT1, COLOR_ATTACHMENT2, COLOR_ATTACHMENT3]).unwrap();
    c.draw_arrays(TRIANGLE_STRIP, 0, 4).unwrap();
    assert_eq!(read(&mut c, readers[0]), [255, 0, 0, 255]);
    assert_eq!(read(&mut c, readers[1]), [0, 255, 0, 255]);
    assert_eq!(read(&mut c, readers[2]), [0, 0, 255, 255]);
    assert_eq!(read(&mut c, readers[3]), [255, 255, 0, 255]);
}

#[test]
fn none_entries_leave_their_attachments_alone_and_selection_errors_follow_the_spec() {
    let mut c = Context::new(2, 2).unwrap();
    c.enable_extension("WEBGL_draw_buffers");
    use_program(&mut c, MRT);
    let (f, readers) = targets(&mut c, 3);
    c.bind_framebuffer(FRAMEBUFFER, f).unwrap();
    c.draw_buffers(&[COLOR_ATTACHMENT0, NONE, COLOR_ATTACHMENT2]).unwrap();
    assert_eq!(c.draw_buffer_selection_at(1).unwrap(), NONE);
    assert_eq!(c.draw_buffer_selection_at(2).unwrap(), COLOR_ATTACHMENT2);
    c.draw_arrays(TRIANGLE_STRIP, 0, 4).unwrap();
    assert_eq!(read(&mut c, readers[0]), [255, 0, 0, 255]);
    assert_eq!(read(&mut c, readers[1]), [0, 0, 0, 0]);
    assert_eq!(read(&mut c, readers[2]), [0, 0, 255, 255]);
    c.bind_framebuffer(FRAMEBUFFER, f).unwrap();
    assert_eq!(c.draw_buffers(&[COLOR_ATTACHMENT1]), Err(Error::InvalidOperation));
    assert_eq!(c.draw_buffers(&[BACK]), Err(Error::InvalidOperation));
    assert_eq!(c.draw_buffers(&[COLOR_ATTACHMENT0; 5]), Err(Error::InvalidValue));
    assert_eq!(c.draw_buffers(&[123]), Err(Error::InvalidEnum));
    c.bind_framebuffer(FRAMEBUFFER, 0).unwrap();
    assert_eq!(c.draw_buffers(&[COLOR_ATTACHMENT0]), Err(Error::InvalidOperation));
    c.draw_buffers(&[NONE]).unwrap();
    c.draw_buffers(&[BACK]).unwrap();
}

#[test]
fn fragment_color_is_broadcast_to_every_draw_buffer() {
    let mut c = Context::new(2, 2).unwrap();
    c.enable_extension("WEBGL_draw_buffers");
    use_program(&mut c, "#extension GL_EXT_draw_buffers : require\nprecision mediump float;void main(){gl_FragColor=vec4(0.0,1.0,1.0,1.0);}");
    let (f, readers) = targets(&mut c, 3);
    c.bind_framebuffer(FRAMEBUFFER, f).unwrap();
    c.draw_buffers(&[COLOR_ATTACHMENT0, COLOR_ATTACHMENT1, COLOR_ATTACHMENT2]).unwrap();
    c.draw_arrays(TRIANGLE_STRIP, 0, 4).unwrap();
    for r in readers {
        assert_eq!(read(&mut c, r), [0, 255, 255, 255]);
    }
}

#[test]
fn webgl1_attachments_beyond_zero_need_the_extension() {
    let mut c = Context::new(2, 2).unwrap();
    let f = c.create_framebuffer();
    c.bind_framebuffer(FRAMEBUFFER, f).unwrap();
    let t = c.create_texture();
    c.bind_texture(TEXTURE_2D, t).unwrap();
    c.tex_image_2d(TEXTURE_2D, 0, RGBA, 2, 2, 0, RGBA, UNSIGNED_BYTE, None).unwrap();
    assert!(c.framebuffer_texture_2d(FRAMEBUFFER, COLOR_ATTACHMENT1, TEXTURE_2D, t, 0).is_err());
    c.enable_extension("WEBGL_draw_buffers");
    c.framebuffer_texture_2d(FRAMEBUFFER, COLOR_ATTACHMENT1, TEXTURE_2D, t, 0).unwrap();
}
