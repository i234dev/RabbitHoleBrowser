//! Before a driver blurs what is shown, it blurs a small picture whose result is known: the plan
//! of that picture is drawn off screen by the same code as a frame, read back and compared with
//! what the CPU gives. A driver that refuses, or draws something else, is not asked again.

use std::sync::Arc;

use glow::HasContext;
use rabbithole_engine::layout::paint::LiveBackdrop;
use rabbithole_engine::style::FilterOp;

use super::array_backend::ArrayBackend;
use super::exec::execute;
use super::gl::GlBackend;
use super::scene::{Blend, IRect, Needed, PlanBackdrop, PlanStats, Quad, ScenePlan, Source};
use super::tile_cache::{CacheConfig, TileCache};

const SIZE: (u32, u32) = (128, 96);
/// Levels of a channel a pixel may be away from the CPU's (two on the drivers seen).
const NEAR: u32 = 6;

/// Bars and squares of strong colors below two boxes: one blurred at full size, one on a reduced
/// copy with a change of color; round corners stand for both as rows shown in part.
pub(super) fn picture() -> ScenePlan {
    let quad = |source, (x, y, w, h): (i32, i32, i32, i32), blend, opacity| Quad { source, dest: IRect::new(x, y, w, h), src: (x, y), blend, opacity, xf: None };
    let solid = |c: u32, r| quad(Source::Solid(c), r, Blend::Opaque, 1.0);
    let mut quads = vec![solid(0x20_60_c0, (0, 0, 128, 96))];
    for i in 0..8 { quads.push(solid([0xff_ffff, 0, 0xe0_3010, 0x10_c040][i as usize % 4], (i * 16 + 3, 0, 7, 96))); }
    quads.push(solid(0xff_f000, (30, 20, 40, 9)));
    let area = IRect::new(0, 0, SIZE.0 as i32, SIZE.1 as i32);
    let mut backdrops = Vec::new();
    for (at, (w, h), filters) in [((4, 4), (120u32, 24u32), vec![FilterOp::Blur(2.0)]), ((8, 36), (100, 56), vec![FilterOp::Saturate(1.5), FilterOp::Blur(9.0)])] {
        let live = LiveBackdrop { x: 0, y: 0, w, h, filters, cover: vec![(w * 2, 128), (w * (h - 2), 255)] };
        let Some(blur) = live.gpu_blur(w.min(h), 1.0) else { continue };
        let n = Source::Backdrop(backdrops.len() as u16);
        for &(x, y, w, h, c) in &blur.cover {
            quads.push(quad(n, (at.0 + x as i32, at.1 + y as i32, w as i32, h as i32), if c == 255 { Blend::Opaque } else { Blend::Over }, c as f32 / 255.0));
        }
        backdrops.push(PlanBackdrop { dest: IRect::new(at.0, at.1, w as i32, h as i32), blur, live: Arc::new(live), at, scale: 1.0 });
        quads.push(solid(0x80_80_80, (at.0 + 20, at.1 + 10, 6, 6)));
    }
    ScenePlan { target: SIZE, area, quads, needed: Needed::default(), backdrops, cpu: None, stats: PlanStats::default(), zoom: None }
}

/// Does this driver blur as it should? (`array`: the frame's own; nothing of the window changes.)
pub fn check(array: &mut ArrayBackend, gl: &mut GlBackend) -> Result<(), String> {
    let plan = picture();
    let (w, h) = (SIZE.0 as usize, SIZE.1 as usize);
    let want = super::soft::compose(&plan, &vec![0; w * h], w, h).ok_or("no picture to compare with")?;
    let mut bytes = vec![0u8; w * h * 4];
    let mut viewport = [0i32; 4];
    let before = gl.target_framebuffer();
    // SAFETY: the caller's context is current on this thread; the objects are made and deleted here.
    let (texture, fbo) = unsafe {
        let ctx = gl.context();
        ctx.get_parameter_i32_slice(glow::VIEWPORT, &mut viewport);
        let texture = ctx.create_texture()?;
        ctx.active_texture(glow::TEXTURE0);
        ctx.bind_texture(glow::TEXTURE_2D, Some(texture));
        ctx.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::NEAREST as i32);
        ctx.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, w as i32, h as i32, 0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(None));
        let fbo = ctx.create_framebuffer()?;
        ctx.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
        ctx.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(texture), 0);
        ctx.viewport(0, 0, w as i32, h as i32);
        (texture, fbo)
    };
    gl.set_target_framebuffer(Some(fbo));
    let error = {
        let mut pass = array.frame(gl, SIZE, (0, 0), None);
        let drawn = execute(&mut TileCache::new(CacheConfig { capacity_slots: 1, prefetch_per_frame: 0 }), &plan, 0, &mut pass);
        pass.take_error().or(drawn.err().map(|e| format!("{e:?}")))
    };
    gl.set_target_framebuffer(before);
    gl.textures_moved();
    // SAFETY: as above.
    let code = unsafe {
        let ctx = gl.context();
        ctx.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
        ctx.read_pixels(0, 0, w as i32, h as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut bytes)));
        let code = ctx.get_error();
        ctx.bind_framebuffer(glow::FRAMEBUFFER, before);
        ctx.viewport(viewport[0], viewport[1], viewport[2], viewport[3]);
        ctx.delete_framebuffer(fbo);
        ctx.delete_texture(texture);
        code
    };
    if let Some(e) = error { return Err(e); }
    if code != glow::NO_ERROR { return Err(format!("GL error 0x{code:x} in the trial blur")); }
    let mut worst = (0, 0, 0);
    for (i, want) in want.iter().enumerate() {
        let (x, y) = (i % w, i / w);
        let got = &bytes[((h - 1 - y) * w + x) * 4..][..3];
        for (k, shift) in [16, 8, 0].into_iter().enumerate() {
            worst = worst.max((((want >> shift) & 255).abs_diff(got[k] as u32), x, y));
        }
    }
    if worst.0 > NEAR { return Err(format!("the trial blur is {} levels off at {},{}", worst.0, worst.1, worst.2)); }
    super::log(&format!("live boxes: the trial blur is within {} levels", worst.0));
    Ok(())
}
