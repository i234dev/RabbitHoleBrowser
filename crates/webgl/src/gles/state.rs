//! The raster state of one draw, clear or blit, and applying it with a memory of
//! what was set last, so that only what changed reaches the driver.
use crate::{gl, Context};
use glow::HasContext;

const SCISSOR_TEST: u32 = 0x0C11;
const DITHER: u32 = 0x0BD0;
const RASTERIZER_DISCARD: u32 = 0x8C89;
const PRIMITIVE_RESTART_FIXED_INDEX: u32 = 0x8D69;
const POLYGON_OFFSET_FILL: u32 = 0x8037;

/// What the draw framebuffer has: tests and masks for planes that are not there
/// are off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    pub default: bool,
    pub depth: bool,
    pub stencil: bool,
}

/// Every piece of GL state that decides how fragments are written. Floats are
/// kept as bits so that states compare exactly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Raster {
    pub viewport: [i32; 4],
    pub scissor: Option<[i32; 4]>,
    pub depth_test: Option<u32>,
    pub depth_mask: bool,
    pub depth_range: [u32; 2],
    pub stencil_test: bool,
    /// Per face (front, back): func, ref, value mask, fail, zfail, zpass, write mask.
    pub stencil: [[u32; 7]; 2],
    pub cull: Option<u32>,
    pub front_face: u32,
    pub polygon_offset: Option<[u32; 2]>,
    pub blend: bool,
    pub blend_factors: [u32; 4],
    pub blend_equations: [u32; 2],
    pub blend_constant: [u32; 4],
    pub color_mask: [bool; 4],
    pub discard: bool,
    pub restart: bool,
}

fn to_i32(v: i64) -> i32 {
    v.clamp(i32::MIN as i64, i32::MAX as i64) as i32
}
fn rect(r: [i64; 4]) -> [i32; 4] {
    [to_i32(r[0]), to_i32(r[1]), to_i32(r[2].max(0)), to_i32(r[3].max(0))]
}

impl Raster {
    pub fn of(cx: &Context, target: Target) -> Self {
        let mut color_mask = cx.color_mask;
        if target.default {
            if !cx.default_draw_color {
                color_mask = [false; 4];
            }
            // Without an alpha channel the stored alpha stays 1.
            color_mask[3] &= cx.alpha_channel;
        }
        let mut stencil = cx.stencil_ops;
        for face in &mut stencil {
            face[1] = (face[1] as i32).clamp(0, 255) as u32;
        }
        Raster {
            viewport: rect(cx.viewport),
            scissor: cx.scissor_enabled.then(|| rect(cx.scissor)),
            depth_test: (cx.depth_test && target.depth).then_some(cx.depth_func),
            depth_mask: cx.depth_mask && target.depth,
            depth_range: [cx.depth_range.0.to_bits(), cx.depth_range.1.to_bits()],
            stencil_test: cx.stencil_test && target.stencil,
            stencil,
            cull: cx.cull.then_some(cx.cull_mode),
            front_face: cx.front_face,
            polygon_offset: cx.polygon_offset.then(|| [cx.polygon_offset_values.0.to_bits(), cx.polygon_offset_values.1.to_bits()]),
            blend: cx.blend_enabled(),
            blend_factors: cx.blend_functions(),
            blend_equations: cx.blend_equations(),
            blend_constant: cx.blend_constant().map(f32::to_bits),
            color_mask,
            discard: cx.rasterizer_discard,
            restart: cx.context_version == 2,
        }
    }
}

/// Groups of GL calls that must be made to go from `old` to `new`.
pub(crate) mod change {
    pub const VIEWPORT: u32 = 1;
    pub const SCISSOR: u32 = 1 << 1;
    pub const DEPTH: u32 = 1 << 2;
    pub const STENCIL: u32 = 1 << 3;
    pub const CULL: u32 = 1 << 4;
    pub const OFFSET: u32 = 1 << 5;
    pub const BLEND: u32 = 1 << 6;
    pub const MASK: u32 = 1 << 7;
    pub const DISCARD: u32 = 1 << 8;
    pub const RESTART: u32 = 1 << 9;
    pub const ALL: u32 = (1 << 10) - 1;
}

pub(crate) fn changes(old: Option<&Raster>, new: &Raster) -> u32 {
    let Some(old) = old else { return change::ALL };
    let mut out = 0;
    let mut mark = |differs: bool, bit: u32| out |= if differs { bit } else { 0 };
    mark(old.viewport != new.viewport, change::VIEWPORT);
    mark(old.scissor != new.scissor, change::SCISSOR);
    mark((old.depth_test, old.depth_mask, old.depth_range) != (new.depth_test, new.depth_mask, new.depth_range), change::DEPTH);
    mark((old.stencil_test, old.stencil) != (new.stencil_test, new.stencil), change::STENCIL);
    mark((old.cull, old.front_face) != (new.cull, new.front_face), change::CULL);
    mark(old.polygon_offset != new.polygon_offset, change::OFFSET);
    mark((old.blend, old.blend_factors, old.blend_equations, old.blend_constant) != (new.blend, new.blend_factors, new.blend_equations, new.blend_constant), change::BLEND);
    mark(old.color_mask != new.color_mask, change::MASK);
    mark(old.discard != new.discard, change::DISCARD);
    mark(old.restart != new.restart, change::RESTART);
    out
}

unsafe fn enable(g: &glow::Context, cap: u32, on: bool) {
    if on {
        g.enable(cap)
    } else {
        g.disable(cap)
    }
}

/// State that never changes: set once, after the context is made.
pub(crate) unsafe fn fixed(g: &glow::Context) {
    g.disable(DITHER);
    g.line_width(1.0);
}

/// Applies `new` over `last`, which is then `new`. The caller forgets `last`
/// whenever it changes any of this state by hand.
pub(crate) unsafe fn apply(g: &glow::Context, last: &mut Option<Raster>, new: Raster) {
    let what = changes(last.as_ref(), &new);
    if what & change::VIEWPORT != 0 {
        let v = new.viewport;
        g.viewport(v[0], v[1], v[2], v[3]);
    }
    if what & change::SCISSOR != 0 {
        enable(g, SCISSOR_TEST, new.scissor.is_some());
        if let Some(s) = new.scissor {
            g.scissor(s[0], s[1], s[2], s[3]);
        }
    }
    if what & change::DEPTH != 0 {
        enable(g, glow::DEPTH_TEST, new.depth_test.is_some());
        if let Some(func) = new.depth_test {
            g.depth_func(func);
        }
        g.depth_mask(new.depth_mask);
        g.depth_range_f32(f32::from_bits(new.depth_range[0]), f32::from_bits(new.depth_range[1]));
    }
    if what & change::STENCIL != 0 {
        enable(g, glow::STENCIL_TEST, new.stencil_test);
        for (face, f) in [gl::FRONT, gl::BACK].into_iter().zip(new.stencil) {
            g.stencil_func_separate(face, f[0], f[1] as i32, f[2]);
            g.stencil_op_separate(face, f[3], f[4], f[5]);
            g.stencil_mask_separate(face, f[6]);
        }
    }
    if what & change::CULL != 0 {
        enable(g, glow::CULL_FACE, new.cull.is_some());
        if let Some(mode) = new.cull {
            g.cull_face(mode);
        }
        g.front_face(new.front_face);
    }
    if what & change::OFFSET != 0 {
        enable(g, POLYGON_OFFSET_FILL, new.polygon_offset.is_some());
        if let Some([factor, units]) = new.polygon_offset {
            g.polygon_offset(f32::from_bits(factor), f32::from_bits(units));
        }
    }
    if what & change::BLEND != 0 {
        enable(g, gl::BLEND, new.blend);
        let f = new.blend_factors;
        g.blend_func_separate(f[0], f[1], f[2], f[3]);
        g.blend_equation_separate(new.blend_equations[0], new.blend_equations[1]);
        let c = new.blend_constant.map(f32::from_bits);
        g.blend_color(c[0], c[1], c[2], c[3]);
    }
    if what & change::MASK != 0 {
        let m = new.color_mask;
        g.color_mask(m[0], m[1], m[2], m[3]);
    }
    if what & change::DISCARD != 0 {
        enable(g, RASTERIZER_DISCARD, new.discard);
    }
    if what & change::RESTART != 0 {
        enable(g, PRIMITIVE_RESTART_FIXED_INDEX, new.restart);
    }
    *last = Some(new);
}

#[cfg(test)]
mod tests {
    use super::*;
    const WINDOW: Target = Target { default: true, depth: true, stencil: false };

    #[test]
    fn only_what_changed_is_set_again() {
        let mut cx = Context::new(4, 4).unwrap();
        let first = Raster::of(&cx, WINDOW);
        assert_eq!(changes(None, &first), change::ALL);
        assert_eq!(changes(Some(&first), &first), 0);
        cx.enable_blend(true);
        cx.color_mask([true, false, true, true]);
        let second = Raster::of(&cx, WINDOW);
        assert_eq!(changes(Some(&first), &second), change::BLEND | change::MASK);
    }

    #[test]
    fn missing_planes_and_channels_turn_their_state_off() {
        let mut cx = Context::new(4, 4).unwrap();
        cx.enable_depth_test(true);
        cx.enable_stencil(true);
        cx.set_alpha_channel(false);
        let r = Raster::of(&cx, WINDOW);
        assert_eq!((r.depth_test, r.stencil_test, r.color_mask), (Some(gl::LESS), false, [true, true, true, false]));
        let r = Raster::of(&cx, Target { default: false, depth: false, stencil: true });
        assert_eq!((r.depth_test, r.depth_mask, r.stencil_test, r.color_mask), (None, false, true, [true; 4]));
    }
}
