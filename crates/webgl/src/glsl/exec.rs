//! Interpreter for [`ir::Program`].
use super::builtins::{self, Builtin, Tex};
use super::ir::*;
use super::types::{Base, SamplerDim, Scalar, Type};

/// Texture access supplied by the pipeline.
pub(crate) trait Textures {
    /// Filtered lookup. `coord` holds the (already projected) coordinates:
    /// s,t[,r or layer]; `compare` is the shadow reference; `lod` an explicit
    /// level or `None` for implicit (base level plus `bias`).
    #[allow(clippy::too_many_arguments)]
    fn sample(&self, unit: u32, dim: SamplerDim, coord: [f32; 3], lod: Option<f32>, bias: f32, offset: [i32; 3], compare: Option<f32>, grad: Option<([f32; 3], [f32; 3])>) -> [u32; 4];
    /// Screen-space derivatives (d/dx, d/dy) of the value `v` computed at instruction `site`
    /// for the current fragment; zero outside fragment shading.
    fn derivative(&self, _site: u32, _v: [f32; 4]) -> ([f32; 4], [f32; 4]) {
        ([0.0; 4], [0.0; 4])
    }
    fn fetch(&self, unit: u32, dim: SamplerDim, coord: [i32; 3], lod: i32, offset: [i32; 3]) -> [u32; 4];
    fn size(&self, unit: u32, dim: SamplerDim, lod: i32) -> [i32; 3];
}

pub(crate) struct NoTextures;
impl Textures for NoTextures {
    fn sample(&self, _: u32, _: SamplerDim, _: [f32; 3], _: Option<f32>, _: f32, _: [i32; 3], _: Option<f32>, _: Option<([f32; 3], [f32; 3])>) -> [u32; 4] {
        [0, 0, 0, 1f32.to_bits()]
    }
    fn fetch(&self, _: u32, _: SamplerDim, _: [i32; 3], _: i32, _: [i32; 3]) -> [u32; 4] {
        [0; 4]
    }
    fn size(&self, _: u32, _: SamplerDim, _: i32) -> [i32; 3] {
        [0; 3]
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Done,
    Discarded,
    /// The instruction budget ran out (runaway loop).
    Aborted,
}

fn f(c: u32) -> f32 {
    f32::from_bits(c)
}
fn fb(v: f32) -> u32 {
    v.to_bits()
}

fn conv(c: u32, from: Scalar, to: Scalar) -> u32 {
    if from == to {
        return c;
    }
    match (from, to) {
        (Scalar::Float, Scalar::Int) => {
            let v = f(c);
            if v.is_nan() { 0 } else { v as i32 as u32 }
        }
        (Scalar::Float, Scalar::Uint) => {
            let v = f(c);
            if v.is_nan() { 0 } else if v < 0.0 { v as i32 as u32 } else { v as u32 }
        }
        (Scalar::Float, Scalar::Bool) => (f(c) != 0.0) as u32,
        (Scalar::Int, Scalar::Float) => fb(c as i32 as f32),
        (Scalar::Uint, Scalar::Float) => fb(c as f32),
        (Scalar::Bool, Scalar::Float) => fb(if c != 0 { 1.0 } else { 0.0 }),
        (Scalar::Int | Scalar::Uint, Scalar::Bool) => (c != 0) as u32,
        (Scalar::Bool, _) => (c != 0) as u32,
        _ => c,
    }
}

fn arith(op: AOp, k: Scalar, x: u32, y: u32) -> u32 {
    match k {
        Scalar::Float => {
            let (a, b) = (f(x), f(y));
            fb(match op {
                AOp::Add => a + b,
                AOp::Sub => a - b,
                AOp::Mul => a * b,
                AOp::Div => a / b,
                _ => 0.0,
            })
        }
        Scalar::Int => {
            let (a, b) = (x as i32, y as i32);
            (match op {
                AOp::Add => a.wrapping_add(b),
                AOp::Sub => a.wrapping_sub(b),
                AOp::Mul => a.wrapping_mul(b),
                AOp::Div => if b == 0 { 0 } else { a.wrapping_div(b) },
                AOp::Mod => if b == 0 { 0 } else { a.wrapping_rem(b) },
                AOp::Shl => a.wrapping_shl(y),
                AOp::Shr => a.wrapping_shr(y),
                AOp::And => a & b,
                AOp::Or => a | b,
                AOp::Xor => a ^ b,
            }) as u32
        }
        _ => match op {
            AOp::Add => x.wrapping_add(y),
            AOp::Sub => x.wrapping_sub(y),
            AOp::Mul => x.wrapping_mul(y),
            AOp::Div => x.checked_div(y).unwrap_or(0),
            AOp::Mod => x.checked_rem(y).unwrap_or(0),
            AOp::Shl => x.wrapping_shl(y),
            AOp::Shr => x.wrapping_shr(y),
            AOp::And => x & y,
            AOp::Or => x | y,
            AOp::Xor => x ^ y,
        },
    }
}

/// Copies `n` cells from `s` to `d` (ranges may overlap). Shader values are
/// one to four cells almost always; fixed-size moves avoid a memmove call.
#[inline(always)]
fn mov(mem: &mut [u32], d: usize, s: usize, n: usize) {
    match n {
        1 => mem[d] = mem[s],
        2 => {
            let t: [u32; 2] = mem[s..s + 2].try_into().unwrap();
            mem[d..d + 2].copy_from_slice(&t);
        }
        3 => {
            let t: [u32; 3] = mem[s..s + 3].try_into().unwrap();
            mem[d..d + 3].copy_from_slice(&t);
        }
        4 => {
            let t: [u32; 4] = mem[s..s + 4].try_into().unwrap();
            mem[d..d + 4].copy_from_slice(&t);
        }
        _ => mem.copy_within(s..s + n, d),
    }
}

/// Writes the first `n` cells of `t` at `d`.
#[inline(always)]
fn put<const N: usize>(mem: &mut [u32], d: usize, t: &[u32; N], n: usize) {
    match n {
        1 => mem[d] = t[0],
        2 => mem[d..d + 2].copy_from_slice(&t[..2]),
        3 => mem[d..d + 3].copy_from_slice(&t[..3]),
        4 => mem[d..d + 4].copy_from_slice(&t[..4]),
        _ => mem[d..d + n].copy_from_slice(&t[..n]),
    }
}

/// Runs `prog` from `prog.entry` on `mem`, which must start as (or be reset from) `prog.init`.
pub(crate) fn run(prog: &Program, mem: &mut [u32], tex: &dyn Textures, budget: u64) -> Outcome {
    let code = &prog.code;
    let mut pc = prog.entry as usize;
    // Return addresses of active calls; a fixed array, as this runs once per fragment.
    let mut stack = [0usize; 64];
    let mut depth = 0usize;
    let mut steps = 0u64;
    loop {
        steps += 1;
        if steps > budget {
            return Outcome::Aborted;
        }
        let op = &code[pc];
        pc += 1;
        match op {
            Op::Copy { dst, src, n } => {
                mov(mem, *dst as usize, *src as usize, *n as usize);
            }
            Op::Conv { dst, src, n, from, to, splat } => {
                for i in 0..*n as usize {
                    let s = if *splat { *src as usize } else { *src as usize + i };
                    mem[*dst as usize + i] = conv(mem[s], *from, *to);
                }
            }
            Op::Swz { dst, src, comps, n } => {
                let mut t = [0u32; 4];
                for i in 0..*n as usize {
                    t[i] = mem[*src as usize + comps[i] as usize];
                }
                put(mem, *dst as usize, &t, *n as usize);
            }
            Op::Arith { op, k, dst, a, b, n, sa, sb } => {
                for i in 0..*n as usize {
                    let x = mem[*a as usize + if *sa { 0 } else { i }];
                    let y = mem[*b as usize + if *sb { 0 } else { i }];
                    mem[*dst as usize + i] = arith(*op, *k, x, y);
                }
            }
            Op::Neg { k, dst, a, n } => {
                for i in 0..*n as usize {
                    let x = mem[*a as usize + i];
                    mem[*dst as usize + i] = match k {
                        Scalar::Float => fb(-f(x)),
                        _ => (x as i32).wrapping_neg() as u32,
                    };
                }
            }
            Op::Not { dst, a } => mem[*dst as usize] = (mem[*a as usize] == 0) as u32,
            Op::BitNot { dst, a, n } => {
                for i in 0..*n as usize {
                    mem[*dst as usize + i] = !mem[*a as usize + i];
                }
            }
            Op::Cmp { op, k, dst, a, b } => {
                let (x, y) = (mem[*a as usize], mem[*b as usize]);
                let ord = match k {
                    Scalar::Float => f(x).partial_cmp(&f(y)),
                    Scalar::Int => Some((x as i32).cmp(&(y as i32))),
                    _ => Some(x.cmp(&y)),
                };
                use std::cmp::Ordering::*;
                mem[*dst as usize] = match op {
                    COp::Lt => ord == Some(Less),
                    COp::Le => matches!(ord, Some(Less | Equal)),
                    COp::Gt => ord == Some(Greater),
                    COp::Ge => matches!(ord, Some(Greater | Equal)),
                } as u32;
            }
            Op::Eq { dst, a, b, kinds, ne } => {
                let eq = kinds.iter().enumerate().all(|(i, k)| {
                    let (x, y) = (mem[*a as usize + i], mem[*b as usize + i]);
                    match k {
                        Scalar::Float => f(x) == f(y),
                        Scalar::Bool => (x != 0) == (y != 0),
                        _ => x == y,
                    }
                });
                mem[*dst as usize] = (eq != *ne) as u32;
            }
            Op::LogicalXor { dst, a, b } => mem[*dst as usize] = ((mem[*a as usize] != 0) != (mem[*b as usize] != 0)) as u32,
            Op::MatMul { dst, a, b, r, k, c } => {
                let (r, k, c) = (*r as usize, *k as usize, *c as usize);
                let mut out = [0f32; 16];
                for col in 0..c {
                    for row in 0..r {
                        let mut s = 0.0;
                        for i in 0..k {
                            s += f(mem[*a as usize + i * r + row]) * f(mem[*b as usize + col * k + i]);
                        }
                        out[col * r + row] = s;
                    }
                }
                for i in 0..r * c {
                    mem[*dst as usize + i] = fb(out[i]);
                }
            }
            Op::MatResize { dst, src, sc, sr, dc, dr } => {
                let mut out = [0u32; 16];
                for col in 0..*dc as usize {
                    for row in 0..*dr as usize {
                        out[col * *dr as usize + row] = if col < *sc as usize && row < *sr as usize {
                            mem[*src as usize + col * *sr as usize + row]
                        } else {
                            fb(if col == row { 1.0 } else { 0.0 })
                        };
                    }
                }
                let n = (*dc * *dr) as usize;
                mem[*dst as usize..*dst as usize + n].copy_from_slice(&out[..n]);
            }
            Op::MatDiag { dst, src, c, r } => {
                let v = mem[*src as usize];
                for col in 0..*c as usize {
                    for row in 0..*r as usize {
                        mem[*dst as usize + col * *r as usize + row] = if col == row { v } else { 0 };
                    }
                }
            }
            Op::Call1 { b, dst, args, ret } => {
                // Arguments are read in place: results go to `out` first.
                let m: &[u32] = mem;
                let mut views: [(&[u32], &Type); 3] = [(&[], ret); 3];
                for (i, (a, t)) in args.iter().enumerate() {
                    views[i] = (&m[*a as usize..*a as usize + t.cells()], t);
                }
                let views = &views[..args.len()];
                let n = ret.cells();
                let mut out = [0u32; 16];
                if matches!(b, Builtin::Dfdx | Builtin::Dfdy | Builtin::Fwidth) {
                    let mut v = [0f32; 4];
                    for (i, c) in views[0].0.iter().enumerate().take(4) {
                        v[i] = f(*c);
                    }
                    let (dx, dy) = tex.derivative((pc - 1) as u32, v);
                    for i in 0..n {
                        out[i] = fb(match b {
                            Builtin::Dfdx => dx[i],
                            Builtin::Dfdy => dy[i],
                            _ => dx[i].abs() + dy[i].abs(),
                        });
                    }
                } else {
                    builtins::eval(*b, views, ret, &mut out[..n]);
                }
                put(mem, *dst as usize, &out, n);
            }
            Op::Tex { t, b, dst, args, result, shadow } => {
                let v = texture(*t, *b, args, mem, tex, *result, *shadow, (pc - 1) as u32);
                let n = if *shadow && *b != Builtin::TextureSize { 1 } else if *b == Builtin::TextureSize { args_size_len(args) } else { 4 };
                put(mem, *dst as usize, &v, n);
            }
            Op::Index { acc, idx, stride, len, unsigned, first } => {
                let raw = mem[*idx as usize];
                let i = if *unsigned { (raw as i64).min(*len as i64 - 1) } else { (raw as i32 as i64).clamp(0, *len as i64 - 1) };
                let v = i as u32 * stride;
                mem[*acc as usize] = if *first { v } else { mem[*acc as usize] + v };
            }
            Op::Load { dst, base, off, n, comps } => {
                let at = *base as usize + off.map_or(0, |o| mem[o as usize] as usize);
                match comps {
                    Some((c, k)) => {
                        let mut t = [0u32; 4];
                        for i in 0..*k as usize {
                            t[i] = mem[at + c[i] as usize];
                        }
                        put(mem, *dst as usize, &t, *k as usize);
                    }
                    None => mov(mem, *dst as usize, at, *n as usize),
                }
            }
            Op::Store { base, off, src, n, comps } => {
                let at = *base as usize + off.map_or(0, |o| mem[o as usize] as usize);
                match comps {
                    Some((c, k)) => {
                        let mut t = [0u32; 4];
                        t[..*k as usize].copy_from_slice(&mem[*src as usize..*src as usize + *k as usize]);
                        for i in 0..*k as usize {
                            mem[at + c[i] as usize] = t[i];
                        }
                    }
                    None => mov(mem, at, *src as usize, *n as usize),
                }
            }
            Op::Jmp(t) => pc = *t as usize,
            Op::Jz(c, t) => {
                if mem[*c as usize] == 0 {
                    pc = *t as usize;
                }
            }
            Op::Jnz(c, t) => {
                if mem[*c as usize] != 0 {
                    pc = *t as usize;
                }
            }
            Op::Call(t) => {
                if depth >= stack.len() {
                    return Outcome::Aborted;
                }
                stack[depth] = pc;
                depth += 1;
                pc = *t as usize;
            }
            Op::Ret => {
                if depth == 0 {
                    return Outcome::Done;
                }
                depth -= 1;
                pc = stack[depth];
            }
            Op::Discard => return Outcome::Discarded,
            Op::Halt => return Outcome::Done,
            Op::Switch { sel, unsigned, cases, default } => {
                let raw = mem[*sel as usize];
                let v = if *unsigned { raw as i64 } else { raw as i32 as i64 };
                pc = cases.iter().find(|(c, _)| *c == v).map_or(*default, |(_, t)| *t) as usize;
            }
        }
    }
}

fn args_size_len(args: &[(Addr, Type)]) -> usize {
    match &args[0].1.base {
        super::types::Base::Sampler { dim: super::types::SamplerDim::D2 | super::types::SamplerDim::Cube, .. } => 2,
        _ => 3,
    }
}

#[allow(clippy::too_many_arguments)]
fn texture(t: Tex, b: Builtin, args: &[(Addr, Type)], mem: &[u32], tex: &dyn Textures, _result: Scalar, shadow: bool, site: u32) -> [u32; 4] {
    let unit = mem[args[0].0 as usize];
    let dim = match args[0].1.base {
        Base::Sampler { dim, .. } => dim,
        _ => SamplerDim::D2,
    };
    let cells = |i: usize| -> &[u32] {
        let (a, ty) = &args[i];
        &mem[*a as usize..*a as usize + ty.cells()]
    };
    let ints = |i: usize| -> [i32; 3] {
        let c = cells(i);
        [c.first().map_or(0, |v| *v as i32), c.get(1).map_or(0, |v| *v as i32), c.get(2).map_or(0, |v| *v as i32)]
    };
    match b {
        Builtin::TextureSize => {
            let lod = mem[args[1].0 as usize] as i32;
            let s = tex.size(unit, dim, lod);
            return [s[0] as u32, s[1] as u32, s[2] as u32, 0];
        }
        Builtin::TexelFetch | Builtin::TexelFetchOffset => {
            let lod = mem[args[2].0 as usize] as i32;
            let off = if b == Builtin::TexelFetchOffset { ints(3) } else { [0; 3] };
            return tex.fetch(unit, dim, ints(1), lod, off);
        }
        _ => {}
    }
    // Texture coordinates are at most four cells (projective cube/array lookups).
    let mut c = [0f32; 4];
    let n = cells(1).len().min(4);
    for (d, x) in c.iter_mut().zip(cells(1)) {
        *d = f(*x);
    }
    let dims = if dim == SamplerDim::D2 { 2 } else { 3 };
    let mut coord = [0f32; 3];
    let mut compare = None;
    if t.proj {
        let q = c[n - 1];
        for i in 0..dims {
            coord[i] = c[i] / q;
        }
        if shadow {
            compare = Some(c[2] / q);
        }
    } else {
        coord[..dims].copy_from_slice(&c[..dims]);
        if shadow {
            compare = Some(c[dims]);
        }
    }
    let mut i = 2;
    let mut lod = None;
    let mut bias = 0.0;
    if t.lod {
        lod = Some(f(mem[args[i].0 as usize]));
        i += 1;
    }
    let mut grad = None;
    if t.grad {
        let g = |k: usize| -> [f32; 3] {
            let c = cells(k);
            [c.first().map_or(0.0, |v| f(*v)), c.get(1).map_or(0.0, |v| f(*v)), c.get(2).map_or(0.0, |v| f(*v))]
        };
        grad = Some((g(i), g(i + 1)));
        i += 2;
    }
    let offset = if t.offset {
        let o = ints(i);
        i += 1;
        o
    } else {
        [0; 3]
    };
    if t.bias {
        bias = f(mem[args[i].0 as usize]);
    }
    if lod.is_none() && grad.is_none() {
        // Implicit level of detail from the coordinate's screen-space derivatives.
        let (dx, dy) = tex.derivative(site, [coord[0], coord[1], coord[2], 0.0]);
        grad = Some(([dx[0], dx[1], dx[2]], [dy[0], dy[1], dy[2]]));
    }
    let v = tex.sample(unit, dim, coord, lod, bias, offset, compare, grad);
    if shadow {
        return [v[0], 0, 0, 0];
    }
    v
}
