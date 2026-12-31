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

#[test]
fn uniform_blocks_read_std140_buffer_data() {
    let fs = "#version 300 es\nprecision highp float;layout(std140) uniform Params { float gain; vec3 tint; mat2 m; } p;in vec2 uv;out vec4 o;void main(){o=vec4(p.tint*p.gain,(p.m*vec2(1.0,0.0)).y);}";
    let (mut c, prog) = setup(2, 300, fs);
    let index = c.uniform_block_index(prog, "Params").unwrap();
    assert_eq!(index, 0);
    assert_eq!(c.active_uniform_block_parameter(prog, 0, 0x8A40).unwrap(), [64.0]);
    // gain at 0, tint at 16, m columns at 32 and 48.
    let mut data = [0f32; 16];
    data[0] = 0.5;
    data[4..7].copy_from_slice(&[1.0, 0.5, 0.0]);
    data[8..10].copy_from_slice(&[0.0, 1.0]);
    let bytes: Vec<u8> = data.iter().flat_map(|v| v.to_le_bytes()).collect();
    let b = c.create_buffer();
    c.bind_buffer(0x8A11, b).unwrap();
    c.buffer_data(0x8A11, &bytes).unwrap();
    c.uniform_block_binding(prog, 0, 3).unwrap();
    assert!(c.draw_arrays(TRIANGLE_STRIP, 0, 4).is_err(), "unbound block must fail the draw");
    c.bind_buffer_range(0x8A11, 3, b, 0, 0).unwrap();
    c.draw_arrays(TRIANGLE_STRIP, 0, 4).unwrap();
    assert_eq!(c.read_pixels(1, 1, 1, 1).unwrap(), [128, 64, 0, 255]);
}

/// Large draws shade bands of rows on several threads; derivatives on the
/// first row of each band still see the row below it.
#[test]
fn derivatives_are_continuous_across_parallel_bands() {
    let fs = "#version 300 es\nprecision highp float;in vec2 uv;out vec4 o;void main(){o=vec4(dFdx(uv.x)*256.0,dFdy(uv.y)*256.0,0.0,1.0);}";
    let size = 1024;
    let (mut c, _) = setup(size, 300, fs);
    c.draw_arrays(TRIANGLE_STRIP, 0, 4).unwrap();
    let pixels = c.read_pixels(0, 0, size, 200).unwrap();
    // uv changes by 1/1024 per pixel in both directions: 0.25 after scaling.
    // Skip each triangle's first row and column, and the shared diagonal.
    for y in 1..200usize {
        for x in 2..(size as usize - y - 2) {
            let at = (y * size as usize + x) * 4;
            assert_eq!(&pixels[at..at + 4], &[64, 64, 0, 255], "pixel ({x}, {y})");
        }
    }
}

#[test]
fn the_extension_picks_levels_by_gradient_and_checks_its_arguments() {
    let head = "#extension GL_EXT_shader_texture_lod : enable\nprecision highp float;uniform sampler2D t;uniform samplerCube k;varying vec2 uv;void main(){gl_FragColor=";
    let compiles = |extension: bool, call: &str| {
        let mut c = Context::new(1, 1).unwrap();
        if extension {
            c.enable_extension("EXT_shader_texture_lod");
        }
        let s = c.create_shader(FRAGMENT_SHADER).unwrap();
        c.shader_source(s, &format!("{head}{call};}}")).unwrap();
        c.compile_shader(s).unwrap();
        c.shader_compile_status(s).unwrap()
    };
    for call in ["texture2DGradEXT(t,uv,uv,uv)", "texture2DProjGradEXT(t,vec3(uv,1.0),uv,uv)", "texture2DProjGradEXT(t,vec4(uv,1.0,1.0),uv,uv)", "textureCubeGradEXT(k,vec3(uv,1.0),vec3(uv,1.0),vec3(uv,1.0))"] {
        assert!(compiles(true, call), "{call}");
        assert!(!compiles(false, call), "{call}");
    }
    for call in ["texture2DGradEXT(t,uv,uv)", "texture2DGradEXT(t,uv,uv,1.0)", "texture2DGradEXT(t)", "texture2DGradEXT(k,uv,uv,uv)", "textureCubeGradEXT(k,vec3(uv,1.0),uv,uv)"] {
        assert!(!compiles(true, call), "{call}");
    }
    // Slopes of one, two and four texels of an 8x8 image.
    for (slope, expected) in [("0.125", [255, 0, 0, 255]), ("0.25", [0, 255, 0, 255]), ("0.5", [0, 0, 255, 255])] {
        let mut c = Context::new(4, 4).unwrap();
        c.enable_extension("EXT_shader_texture_lod");
        let p = c.create_program();
        for (kind, source) in [(VERTEX_SHADER, "attribute vec2 p;void main(){gl_Position=vec4(p,0.0,1.0);}".to_string()), (FRAGMENT_SHADER, format!("#extension GL_EXT_shader_texture_lod : enable\nprecision highp float;uniform sampler2D t;void main(){{gl_FragColor=texture2DGradEXT(t,vec2(0.5),vec2({slope},0.0),vec2(0.0));}}"))] {
            let s = c.create_shader(kind).unwrap();
            c.shader_source(s, &source).unwrap();
            c.compile_shader(s).unwrap();
            c.attach_shader(p, s).unwrap();
        }
        c.link_program(p).unwrap();
        c.use_program(p).unwrap();
        let t = c.create_texture();
        c.bind_texture(TEXTURE_2D, t).unwrap();
        for (level, (dim, color)) in [(8u32, [255u8, 0, 0, 255]), (4, [0, 255, 0, 255]), (2, [0, 0, 255, 255]), (1, [255, 255, 0, 255])].into_iter().enumerate() {
            let data: Vec<u8> = (0..dim * dim).flat_map(|_| color).collect();
            c.tex_image_2d(TEXTURE_2D, level as i32, RGBA, dim, dim, 0, RGBA, UNSIGNED_BYTE, Some(&data)).unwrap();
        }
        c.tex_parameter_i(TEXTURE_2D, TEXTURE_MIN_FILTER, NEAREST_MIPMAP_NEAREST as i32).unwrap();
        let b = c.create_buffer();
        c.bind_buffer(ARRAY_BUFFER, b).unwrap();
        c.buffer_data(ARRAY_BUFFER, &[-1f32, -1., 3., -1., -1., 3.].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>()).unwrap();
        c.vertex_attrib_pointer(0, 2, FLOAT, false, 0, 0).unwrap();
        c.enable_vertex_attrib_array(0, true).unwrap();
        c.draw_arrays(TRIANGLES, 0, 3).unwrap();
        assert_eq!(c.read_pixels(1, 1, 1, 1).unwrap(), expected, "{slope}");
    }
}
