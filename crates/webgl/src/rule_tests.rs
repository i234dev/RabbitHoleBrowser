//! The rules that read formats and sizes agree with the rules they replace,
//! which read the software planes.
use super::*;
use crate::format;
use crate::gl;

/// Every internal format any storage call accepts (and some it refuses).
pub(crate) fn formats() -> Vec<u32> {
    let mut out: Vec<u32> = (0x8000..0x9100).filter(|&f| format::sized(f).is_some()).collect();
    out.extend([gl::RGBA4, gl::RGB565, gl::RGB5_A1, gl::STENCIL_INDEX8, gl::DEPTH_STENCIL, gl::RGBA, gl::RGB]);
    out.sort_unstable();
    out.dedup();
    out
}

#[test]
fn renderbuffer_rules_match_the_planes() {
    let mut stored = 0;
    for webgl2 in [false, true] {
        for float in [false, true] {
            for format in formats() {
                for (w, h) in [(0, 0), (0, 1), (1, 0), (1, 1), (2, 3)] {
                    for samples in [0, 1] {
                        let mut c = if webgl2 { Context::new_webgl2(1, 1) } else { Context::new(1, 1) }.unwrap();
                        if float {
                            c.enable_extension("EXT_color_buffer_float");
                            c.enable_extension("WEBGL_color_buffer_float");
                            c.enable_extension("EXT_color_buffer_half_float");
                        }
                        let rb = c.create_renderbuffer();
                        c.bind_renderbuffer(gl::RENDERBUFFER, rb).unwrap();
                        if c.renderbuffer_storage_multisample(gl::RENDERBUFFER, samples, format, w, h).is_err() {
                            continue;
                        }
                        stored += 1;
                        c.check_renderbuffer_rules(rb);
                    }
                }
            }
        }
    }
    assert!(stored > 500, "{stored}");
    // Storage never set.
    let mut c = Context::new(1, 1).unwrap();
    let rb = c.create_renderbuffer();
    c.check_renderbuffer_rules(rb);
}

#[test]
fn default_stencil_and_texture_sizes_match_the_planes() {
    for (w, h) in [(0, 0), (0, 1), (1, 0), (1, 1), (4, 2)] {
        let mut c = Context::new_webgl2(w, h).unwrap();
        for on in [false, true, false] {
            c.set_stencil_channel(on);
            let bits = c.framebuffer_attachment_parameter(gl::FRAMEBUFFER, gl::STENCIL, 0x8217);
            if on {
                assert_eq!(bits, Ok(if c.stencil.is_empty() { 0 } else { 8 }), "{w}x{h}");
            }
        }
    }
    let mut checked = 0;
    for format in formats() {
        for target in [gl::TEXTURE_2D, gl::TEXTURE_CUBE_MAP, gl::TEXTURE_3D, gl::TEXTURE_2D_ARRAY] {
            for (w, h, levels) in [(1, 1, 1), (4, 4, 3), (4, 2, 2)] {
                let mut c = Context::new_webgl2(1, 1).unwrap();
                let t = c.create_texture();
                c.bind_texture(target, t).unwrap();
                if c.tex_storage(target, levels, format, w, h, 2).is_err() {
                    continue;
                }
                checked += 1;
                let t = &c.textures[&t];
                let planes = t.faces.iter().flatten().flatten().map(|l| l.texels.len() * 16).sum::<usize>() + t.pixels.len();
                assert_eq!(t.bytes(), planes, "{format:#x} {target:#x} {w}x{h}");
                assert_eq!(c.texture_bytes, planes);
            }
        }
    }
    assert!(checked > 300, "{checked}");
}
