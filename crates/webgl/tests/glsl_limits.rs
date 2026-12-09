use rabbithole_webgl::{gl::*, Context, MAX_TEXTURE_UNITS, MAX_VERTEX_ATTRIBS};

/// Renders with a fragment shader that is green only when `condition` holds, and reports whether it was.
fn holds(c: &mut Context, es3: bool, condition: &str) -> bool {
    let (vs, fs) = if es3 {
        ("#version 300 es\nin vec2 p;void main(){gl_Position=vec4(p,0.0,1.0);}".to_string(),
         format!("#version 300 es\nprecision mediump float;out vec4 o;void main(){{o=({condition})?vec4(0.0,1.0,0.0,1.0):vec4(1.0,0.0,0.0,1.0);}}"))
    } else {
        ("attribute vec2 p;void main(){gl_Position=vec4(p,0.0,1.0);}".to_string(),
         format!("precision mediump float;void main(){{gl_FragColor=({condition})?vec4(0.0,1.0,0.0,1.0):vec4(1.0,0.0,0.0,1.0);}}"))
    };
    let p = c.create_program();
    for (kind, src) in [(VERTEX_SHADER, vs), (FRAGMENT_SHADER, fs)] {
        let s = c.create_shader(kind).unwrap();
        c.shader_source(s, &src).unwrap();
        c.compile_shader(s).unwrap();
        assert!(c.shader_compile_status(s).unwrap(), "{condition}: {}", c.shader_info_log(s).unwrap());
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
    c.draw_arrays(TRIANGLE_STRIP, 0, 4).unwrap();
    c.read_pixels(0, 0, 1, 1).unwrap() == [0, 255, 0, 255]
}

#[test]
fn shader_built_in_limits_match_the_values_getparameter_reports() {
    assert_eq!(MAX_TEXTURE_UNITS, 16);
    let units = MAX_TEXTURE_UNITS;
    // The same values script/src/js/webgl.js returns from getParameter.
    let common = [
        ("gl_MaxVertexAttribs", MAX_VERTEX_ATTRIBS as i32), ("gl_MaxVertexUniformVectors", 256), ("gl_MaxFragmentUniformVectors", 224),
        ("gl_MaxTextureImageUnits", units as i32), ("gl_MaxVertexTextureImageUnits", units as i32), ("gl_MaxCombinedTextureImageUnits", units as i32),
    ];
    let mut c = Context::new(1, 1).unwrap();
    for (name, value) in common.iter().chain(&[("gl_MaxVaryingVectors", 8), ("gl_MaxDrawBuffers", 1)]) {
        assert!(holds(&mut c, false, &format!("{name}=={value}")), "WebGL 1 {name} should be {value}");
        assert!(!holds(&mut c, false, &format!("{name}=={}", value + 1)));
    }
    let mut c = Context::new_webgl2(1, 1).unwrap();
    // MAX_VERTEX_OUTPUT_COMPONENTS 64 / 4, MAX_FRAGMENT_INPUT_COMPONENTS 60 / 4, MIN/MAX_PROGRAM_TEXEL_OFFSET -8 / 7, MAX_DRAW_BUFFERS 4.
    let es3 = [("gl_MaxVertexOutputVectors", 16), ("gl_MaxFragmentInputVectors", 15), ("gl_MinProgramTexelOffset", -8), ("gl_MaxProgramTexelOffset", 7), ("gl_MaxDrawBuffers", 4)];
    for (name, value) in common.iter().chain(&es3) {
        assert!(holds(&mut c, true, &format!("{name}=={value}")), "WebGL 2 {name} should be {value}");
        assert!(!holds(&mut c, true, &format!("{name}=={}", value + 1)));
    }
}
