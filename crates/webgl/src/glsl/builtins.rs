//! Built-in functions (ESSL 1.00 §8, ESSL 3.00 §8): overload resolution and evaluation.
use super::types::{Base, SamplerDim, Scalar, Type};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Builtin {
    Radians, Degrees, Sin, Cos, Tan, Asin, Acos, Atan, Atan2, Sinh, Cosh, Tanh, Asinh, Acosh, Atanh,
    Pow, Exp, Log, Exp2, Log2, Sqrt, InverseSqrt,
    Abs, Sign, Floor, Trunc, Round, RoundEven, Ceil, Fract, Mod, Modf, Min, Max, Clamp, Mix, MixBool, Step, Smoothstep,
    IsNan, IsInf, FloatBitsToInt, FloatBitsToUint, IntBitsToFloat, UintBitsToFloat,
    PackSnorm2x16, UnpackSnorm2x16, PackUnorm2x16, UnpackUnorm2x16, PackHalf2x16, UnpackHalf2x16,
    Length, Distance, Dot, Cross, Normalize, FaceForward, Reflect, Refract,
    MatrixCompMult, OuterProduct, Transpose, Determinant, Inverse,
    LessThan, LessThanEqual, GreaterThan, GreaterThanEqual, Equal, NotEqual, Any, All, Not,
    /// Texture lookups; see [`Tex`].
    Texture(Tex),
    TextureSize,
    TexelFetch, TexelFetchOffset,
    Dfdx, Dfdy, Fwidth,
}

/// Shape of a texture lookup call.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Tex {
    pub proj: bool,
    pub lod: bool,
    pub bias: bool,
    pub grad: bool,
    pub offset: bool,
}

impl Tex {
    /// An offset follows the coordinates and any explicit LOD or gradients.
    /// An optional bias comes after the offset.
    pub(super) fn offset_argument(self) -> Option<usize> {
        self.offset.then_some(2 + self.lod as usize + 2 * self.grad as usize)
    }
}

fn gen(t: &Type, s: Scalar) -> bool {
    t.scalar_kind() == Some(s) && !t.is_matrix() && t.array.is_none()
}
fn genf(t: &Type) -> bool {
    gen(t, Scalar::Float)
}
fn same(a: &Type, b: &Type) -> bool {
    a == b
}

/// Resolves a call of built-in `name` with argument types `args`.
/// Returns `None` if `name` is not a built-in of this version and stage,
/// `Some(Err)` if it is but no overload matches.
pub(crate) fn resolve(name: &str, args: &[Type], version: u32, vertex: bool, ext: super::Ext) -> Option<Result<(Builtin, Type), String>> {
    use Builtin::*;
    let v3 = version >= 300;
    let n = args.len();
    let a0 = args.first();
    let bad = || Some(Err(format!("no matching overload for built-in {name}")));
    // Component-wise float functions of one genType argument.
    let unary_f = |b: Builtin| -> Option<Result<(Builtin, Type), String>> {
        if n == 1 && genf(&args[0]) { Some(Ok((b, args[0].clone()))) } else { bad() }
    };
    let unary_f3 = |b: Builtin| if v3 { unary_f(b) } else { None };
    Some(Ok(match name {
        "radians" => return unary_f(Radians),
        "degrees" => return unary_f(Degrees),
        "sin" => return unary_f(Sin),
        "cos" => return unary_f(Cos),
        "tan" => return unary_f(Tan),
        "asin" => return unary_f(Asin),
        "acos" => return unary_f(Acos),
        "atan" => {
            if n == 2 && genf(&args[0]) && same(&args[0], &args[1]) {
                (Atan2, args[0].clone())
            } else {
                return unary_f(Atan);
            }
        }
        "sinh" => return unary_f3(Sinh),
        "cosh" => return unary_f3(Cosh),
        "tanh" => return unary_f3(Tanh),
        "asinh" => return unary_f3(Asinh),
        "acosh" => return unary_f3(Acosh),
        "atanh" => return unary_f3(Atanh),
        "pow" => {
            if n == 2 && genf(&args[0]) && same(&args[0], &args[1]) { (Pow, args[0].clone()) } else { return bad() }
        }
        "exp" => return unary_f(Exp),
        "log" => return unary_f(Log),
        "exp2" => return unary_f(Exp2),
        "log2" => return unary_f(Log2),
        "sqrt" => return unary_f(Sqrt),
        "inversesqrt" => return unary_f(InverseSqrt),
        "abs" | "sign" => {
            let b = if name == "abs" { Abs } else { Sign };
            if n == 1 && (genf(&args[0]) || (v3 && gen(&args[0], Scalar::Int))) { (b, args[0].clone()) } else { return bad() }
        }
        "floor" => return unary_f(Floor),
        "trunc" => return unary_f3(Trunc),
        "round" => return unary_f3(Round),
        "roundEven" => return unary_f3(RoundEven),
        "ceil" => return unary_f(Ceil),
        "fract" => return unary_f(Fract),
        "mod" => {
            if n == 2 && genf(&args[0]) && (same(&args[0], &args[1]) || args[1] == Type::float()) {
                (Mod, args[0].clone())
            } else {
                return bad();
            }
        }
        "modf" if v3 => {
            if n == 2 && genf(&args[0]) && same(&args[0], &args[1]) { (Modf, args[0].clone()) } else { return bad() }
        }
        "min" | "max" => {
            let b = if name == "min" { Min } else { Max };
            let ok_kind = |t: &Type| genf(t) || (v3 && (gen(t, Scalar::Int) || gen(t, Scalar::Uint)));
            if n == 2 && ok_kind(&args[0]) && (same(&args[0], &args[1]) || args[1] == args[0].element().with_scalar_one()) {
                (b, args[0].clone())
            } else {
                return bad();
            }
        }
        "clamp" => {
            let ok_kind = |t: &Type| genf(t) || (v3 && (gen(t, Scalar::Int) || gen(t, Scalar::Uint)));
            let s = args.first().map(|t| t.with_scalar_one());
            if n == 3
                && ok_kind(&args[0])
                && ((same(&args[0], &args[1]) && same(&args[0], &args[2]))
                    || (Some(&args[1]) == s.as_ref() && Some(&args[2]) == s.as_ref()))
            {
                (Clamp, args[0].clone())
            } else {
                return bad();
            }
        }
        "mix" => {
            if n == 3 && genf(&args[0]) && same(&args[0], &args[1]) && (same(&args[0], &args[2]) || args[2] == Type::float()) {
                (Mix, args[0].clone())
            } else if v3 && n == 3 && genf(&args[0]) && same(&args[0], &args[1]) && args[2] == args[0].with_scalar(Scalar::Bool) {
                (MixBool, args[0].clone())
            } else {
                return bad();
            }
        }
        "step" => {
            if n == 2 && genf(&args[1]) && (same(&args[0], &args[1]) || args[0] == Type::float()) {
                (Step, args[1].clone())
            } else {
                return bad();
            }
        }
        "smoothstep" => {
            if n == 3
                && genf(&args[2])
                && ((same(&args[0], &args[2]) && same(&args[1], &args[2])) || (args[0] == Type::float() && args[1] == Type::float()))
            {
                (Smoothstep, args[2].clone())
            } else {
                return bad();
            }
        }
        "isnan" | "isinf" if v3 => {
            let b = if name == "isnan" { IsNan } else { IsInf };
            if n == 1 && genf(&args[0]) { (b, args[0].with_scalar(Scalar::Bool)) } else { return bad() }
        }
        "floatBitsToInt" | "floatBitsToUint" if v3 => {
            let (b, s) = if name == "floatBitsToInt" { (FloatBitsToInt, Scalar::Int) } else { (FloatBitsToUint, Scalar::Uint) };
            if n == 1 && genf(&args[0]) { (b, args[0].with_scalar(s)) } else { return bad() }
        }
        "intBitsToFloat" if v3 => {
            if n == 1 && gen(&args[0], Scalar::Int) { (IntBitsToFloat, args[0].with_scalar(Scalar::Float)) } else { return bad() }
        }
        "uintBitsToFloat" if v3 => {
            if n == 1 && gen(&args[0], Scalar::Uint) { (UintBitsToFloat, args[0].with_scalar(Scalar::Float)) } else { return bad() }
        }
        "packSnorm2x16" | "packUnorm2x16" | "packHalf2x16" if v3 => {
            let b = match name {
                "packSnorm2x16" => PackSnorm2x16,
                "packUnorm2x16" => PackUnorm2x16,
                _ => PackHalf2x16,
            };
            if n == 1 && args[0] == Type::vector(Scalar::Float, 2) { (b, Type::uint()) } else { return bad() }
        }
        "unpackSnorm2x16" | "unpackUnorm2x16" | "unpackHalf2x16" if v3 => {
            let b = match name {
                "unpackSnorm2x16" => UnpackSnorm2x16,
                "unpackUnorm2x16" => UnpackUnorm2x16,
                _ => UnpackHalf2x16,
            };
            if n == 1 && args[0] == Type::uint() { (b, Type::vector(Scalar::Float, 2)) } else { return bad() }
        }
        "length" => {
            if n == 1 && genf(&args[0]) { (Length, Type::float()) } else { return bad() }
        }
        "distance" | "dot" => {
            let b = if name == "dot" { Dot } else { Distance };
            if n == 2 && genf(&args[0]) && same(&args[0], &args[1]) { (b, Type::float()) } else { return bad() }
        }
        "cross" => {
            let v = Type::vector(Scalar::Float, 3);
            if n == 2 && args[0] == v && args[1] == v { (Cross, v) } else { return bad() }
        }
        "normalize" => return unary_f(Normalize),
        "faceforward" => {
            if n == 3 && genf(&args[0]) && same(&args[0], &args[1]) && same(&args[0], &args[2]) { (FaceForward, args[0].clone()) } else { return bad() }
        }
        "reflect" => {
            if n == 2 && genf(&args[0]) && same(&args[0], &args[1]) { (Reflect, args[0].clone()) } else { return bad() }
        }
        "refract" => {
            if n == 3 && genf(&args[0]) && same(&args[0], &args[1]) && args[2] == Type::float() { (Refract, args[0].clone()) } else { return bad() }
        }
        "matrixCompMult" => {
            if n == 2 && args[0].is_matrix() && same(&args[0], &args[1]) { (MatrixCompMult, args[0].clone()) } else { return bad() }
        }
        "outerProduct" if v3 => {
            if n == 2 && args[0].is_vector() && args[1].is_vector() && genf(&args[0]) && genf(&args[1]) {
                (OuterProduct, Type::matrix(args[1].rows(), args[0].rows()))
            } else {
                return bad();
            }
        }
        "transpose" if v3 => match (n, a0.map(|t| &t.base)) {
            (1, Some(Base::Matrix(c, r))) if args[0].array.is_none() => (Transpose, Type::matrix(*r, *c)),
            _ => return bad(),
        },
        "determinant" | "inverse" if v3 => match (n, a0.map(|t| &t.base)) {
            (1, Some(Base::Matrix(c, r))) if c == r && args[0].array.is_none() => {
                if name == "inverse" { (Inverse, args[0].clone()) } else { (Determinant, Type::float()) }
            }
            _ => return bad(),
        },
        "lessThan" | "lessThanEqual" | "greaterThan" | "greaterThanEqual" | "equal" | "notEqual" => {
            let b = match name {
                "lessThan" => LessThan,
                "lessThanEqual" => LessThanEqual,
                "greaterThan" => GreaterThan,
                "greaterThanEqual" => GreaterThanEqual,
                "equal" => Equal,
                _ => NotEqual,
            };
            let kind_ok = |t: &Type| {
                t.is_vector()
                    && match t.scalar_kind() {
                        Some(Scalar::Float) | Some(Scalar::Int) => true,
                        Some(Scalar::Uint) => v3,
                        Some(Scalar::Bool) => matches!(b, Equal | NotEqual),
                        None => false,
                    }
            };
            if n == 2 && kind_ok(&args[0]) && same(&args[0], &args[1]) { (b, args[0].with_scalar(Scalar::Bool)) } else { return bad() }
        }
        "any" | "all" => {
            let b = if name == "any" { Any } else { All };
            if n == 1 && args[0].is_vector() && args[0].scalar_kind() == Some(Scalar::Bool) { (b, Type::boolean()) } else { return bad() }
        }
        "not" => {
            if n == 1 && args[0].is_vector() && args[0].scalar_kind() == Some(Scalar::Bool) { (Not, args[0].clone()) } else { return bad() }
        }
        "dFdx" | "dFdy" | "fwidth" if !vertex && (v3 || ext.derivatives) => {
            let b = match name {
                "dFdx" => Dfdx,
                "dFdy" => Dfdy,
                _ => Fwidth,
            };
            return unary_f(b);
        }
        _ => return texture(name, args, version, vertex, ext),
    }))
}

trait ScalarOne {
    fn with_scalar_one(&self) -> Type;
}
impl ScalarOne for Type {
    /// The scalar type of a genType (float for vec3, int for ivec2, …).
    fn with_scalar_one(&self) -> Type {
        match self.scalar_kind() {
            Some(s) => Type::scalar(s),
            None => Type::VOID,
        }
    }
}

fn sampler_info(t: &Type) -> Option<(SamplerDim, bool, Scalar)> {
    match t.base {
        Base::Sampler { dim, shadow, result } if t.array.is_none() => Some((dim, shadow, result)),
        _ => None,
    }
}

fn texture(name: &str, args: &[Type], version: u32, vertex: bool, ext: super::Ext) -> Option<Result<(Builtin, Type), String>> {
    use Builtin::*;
    let bad = || Some(Err(format!("no matching overload for built-in {name}")));
    let fv = |n: u8| Type::vector(Scalar::Float, n);
    let iv = |n: u8| if n == 1 { Type::int() } else { Type::vector(Scalar::Int, n) };
    let t = |proj, lod, bias, grad, offset| Builtin::Texture(Tex { proj, lod, bias, grad, offset });
    if version < 300 {
        // ESSL 1.00 §8.7: texture2D*, textureCube*; *Lod only in vertex shaders
        // (EXT_shader_texture_lod adds *LodEXT and *GradEXT to fragment ones).
        let grad = !vertex && ext.texture_lod && name.ends_with("GradEXT");
        let (dim, proj, lod) = match name {
            "texture2D" => (SamplerDim::D2, false, false),
            "texture2DProj" => (SamplerDim::D2, true, false),
            "texture2DLod" if vertex => (SamplerDim::D2, false, true),
            "texture2DProjLod" if vertex => (SamplerDim::D2, true, true),
            "textureCube" => (SamplerDim::Cube, false, false),
            "textureCubeLod" if vertex => (SamplerDim::Cube, false, true),
            "texture2DLodEXT" if !vertex && ext.texture_lod => (SamplerDim::D2, false, true),
            "texture2DProjLodEXT" if !vertex && ext.texture_lod => (SamplerDim::D2, true, true),
            "textureCubeLodEXT" if !vertex && ext.texture_lod => (SamplerDim::Cube, false, true),
            "texture2DGradEXT" if grad => (SamplerDim::D2, false, false),
            "texture2DProjGradEXT" if grad => (SamplerDim::D2, true, false),
            "textureCubeGradEXT" if grad => (SamplerDim::Cube, false, false),
            _ => return None,
        };
        let Some((sdim, false, Scalar::Float)) = args.first().and_then(sampler_info) else { return bad() };
        if sdim != dim {
            return bad();
        }
        let coord_ok = match (dim, proj) {
            (SamplerDim::Cube, _) => args.get(1) == Some(&fv(3)),
            (_, false) => args.get(1) == Some(&fv(2)),
            (_, true) => args.get(1) == Some(&fv(3)) || args.get(1) == Some(&fv(4)),
        };
        let extra = args.len().saturating_sub(2);
        let slope = fv(if dim == SamplerDim::Cube { 3 } else { 2 });
        let extra_ok = if grad { extra == 2 && args[2] == slope && args[3] == slope } else if lod { extra == 1 && args[2] == Type::float() } else { extra == 0 || (extra == 1 && !vertex && args[2] == Type::float()) };
        if args.len() < 2 || !coord_ok || !extra_ok {
            return bad();
        }
        let bias = !lod && extra == 1;
        return Some(Ok((t(proj, lod, bias, grad, false), fv(4))));
    }
    let (proj, lod, grad, offset, fetch, size) = match name {
        "texture" => (false, false, false, false, false, false),
        "textureProj" => (true, false, false, false, false, false),
        "textureLod" => (false, true, false, false, false, false),
        "textureOffset" => (false, false, false, true, false, false),
        "textureProjOffset" => (true, false, false, true, false, false),
        "textureLodOffset" => (false, true, false, true, false, false),
        "textureProjLod" => (true, true, false, false, false, false),
        "textureProjLodOffset" => (true, true, false, true, false, false),
        "textureGrad" => (false, false, true, false, false, false),
        "textureGradOffset" => (false, false, true, true, false, false),
        "textureProjGrad" => (true, false, true, false, false, false),
        "textureProjGradOffset" => (true, false, true, true, false, false),
        "texelFetch" => (false, false, false, false, true, false),
        "texelFetchOffset" => (false, false, false, true, true, false),
        "textureSize" => (false, false, false, false, false, true),
        _ => return None,
    };
    let Some((dim, shadow, result)) = args.first().and_then(sampler_info) else { return bad() };
    let result_ty = if shadow { Type::float() } else { Type::vector(result, 4) };
    // Coordinate width: base dims + array layer + shadow reference, + 1 for projection.
    let dims: u8 = match dim {
        SamplerDim::D2 => 2,
        SamplerDim::D3 | SamplerDim::Cube => 3,
        SamplerDim::D2Array => 3,
    };
    let offset_dims: u8 = if dim == SamplerDim::D3 { 3 } else { 2 };
    if size {
        if shadow && dim == SamplerDim::Cube || true {
            let out = match dim {
                SamplerDim::D2 | SamplerDim::Cube => iv(2),
                SamplerDim::D3 | SamplerDim::D2Array => iv(3),
            };
            return if args.len() == 2 && args[1] == Type::int() { Some(Ok((TextureSize, out))) } else { bad() };
        }
    }
    if fetch {
        if shadow || dim == SamplerDim::Cube {
            return bad();
        }
        let want = 2 + offset as usize + 1;
        let ok = args.len() == want && args[1] == iv(dims) && args[2] == Type::int() && (!offset || args[3] == iv(offset_dims));
        return if ok { Some(Ok((if offset { TexelFetchOffset } else { TexelFetch }, result_ty))) } else { bad() };
    }
    let coord = if proj {
        match (dim, shadow) {
            (SamplerDim::D2, false) => vec![fv(3), fv(4)],
            (SamplerDim::D2, true) | (SamplerDim::D3, false) => vec![fv(4)],
            _ => return bad(),
        }
    } else {
        vec![fv(dims + shadow as u8)]
    };
    // samplerCubeShadow takes vec4; sampler2DArrayShadow takes vec4.
    if args.len() < 2 || !coord.contains(&args[1]) {
        return bad();
    }
    if lod && (dim == SamplerDim::Cube && shadow || dim == SamplerDim::D2Array && shadow) {
        return bad();
    }
    let mut i = 2;
    let grad_ty = if dim == SamplerDim::D3 || dim == SamplerDim::Cube { fv(3) } else { fv(2) };
    if lod {
        if args.get(i) != Some(&Type::float()) {
            return bad();
        }
        i += 1;
    }
    if grad {
        if args.get(i) != Some(&grad_ty) || args.get(i + 1) != Some(&grad_ty) {
            return bad();
        }
        i += 2;
    }
    if offset {
        if dim == SamplerDim::Cube || args.get(i) != Some(&iv(offset_dims)) {
            return bad();
        }
        i += 1;
    }
    let mut bias = false;
    if !lod && !grad && args.len() == i + 1 && args[i] == Type::float() && !vertex {
        bias = true;
        i += 1;
    }
    if args.len() != i {
        return bad();
    }
    Some(Ok((t(proj, lod, bias, grad, offset), result_ty)))
}

fn f(c: u32) -> f32 {
    f32::from_bits(c)
}
fn fb(v: f32) -> u32 {
    v.to_bits()
}

/// Evaluates a non-texture built-in. `args` are the argument cells with their
/// types; `out` receives `ret.cells()` cells.
pub(crate) fn eval(b: Builtin, args: &[(&[u32], &Type)], ret: &Type, out: &mut [u32]) {
    use Builtin::*;
    let n = ret.components().max(1);
    let a = |i: usize, c: usize| -> u32 {
        let (cells, _) = args[i];
        if cells.len() == 1 { cells[0] } else { cells[c] }
    };
    let af = |i: usize, c: usize| f(a(i, c));
    let kind = args.first().and_then(|(_, t)| t.scalar_kind()).unwrap_or(Scalar::Float);
    let map1 = |out: &mut [u32], g: &dyn Fn(f32) -> f32| {
        for c in 0..n {
            out[c] = fb(g(af(0, c)));
        }
    };
    match b {
        Radians => map1(out, &|x| x * (std::f32::consts::PI / 180.0)),
        Degrees => map1(out, &|x| x * (180.0 / std::f32::consts::PI)),
        Sin => map1(out, &f32::sin),
        Cos => map1(out, &f32::cos),
        Tan => map1(out, &f32::tan),
        Asin => map1(out, &f32::asin),
        Acos => map1(out, &f32::acos),
        Atan => map1(out, &f32::atan),
        Atan2 => {
            for c in 0..n {
                out[c] = fb(af(0, c).atan2(af(1, c)));
            }
        }
        Sinh => map1(out, &f32::sinh),
        Cosh => map1(out, &f32::cosh),
        Tanh => map1(out, &f32::tanh),
        Asinh => map1(out, &f32::asinh),
        Acosh => map1(out, &f32::acosh),
        Atanh => map1(out, &f32::atanh),
        Pow => {
            for c in 0..n {
                out[c] = fb(af(0, c).powf(af(1, c)));
            }
        }
        Exp => map1(out, &f32::exp),
        Log => map1(out, &f32::ln),
        Exp2 => map1(out, &f32::exp2),
        Log2 => map1(out, &f32::log2),
        Sqrt => map1(out, &f32::sqrt),
        InverseSqrt => map1(out, &|x| 1.0 / x.sqrt()),
        Abs => match kind {
            Scalar::Int => (0..n).for_each(|c| out[c] = (a(0, c) as i32).wrapping_abs() as u32),
            _ => map1(out, &f32::abs),
        },
        Sign => match kind {
            Scalar::Int => (0..n).for_each(|c| out[c] = (a(0, c) as i32).signum() as u32),
            _ => map1(out, &|x| if x > 0.0 { 1.0 } else if x < 0.0 { -1.0 } else { 0.0 }),
        },
        Floor => map1(out, &f32::floor),
        Trunc => map1(out, &f32::trunc),
        Round => map1(out, &f32::round),
        RoundEven => map1(out, &|x| {
            let r = x.round();
            if (x - x.trunc()).abs() == 0.5 { 2.0 * (x / 2.0).round() } else { r }
        }),
        Ceil => map1(out, &f32::ceil),
        Fract => map1(out, &|x| x - x.floor()),
        Mod => {
            for c in 0..n {
                let (x, y) = (af(0, c), af(1, c));
                out[c] = fb(x - y * (x / y).floor());
            }
        }
        Modf => {
            // The whole part goes to the out parameter, which the caller writes back.
            for c in 0..n {
                let x = af(0, c);
                out[c] = fb(x.fract());
            }
        }
        Min | Max | Clamp => {
            for c in 0..n {
                out[c] = match kind {
                    Scalar::Float => {
                        let x = af(0, c);
                        fb(match b {
                            Min => x.min(af(1, c)),
                            Max => x.max(af(1, c)),
                            _ => x.max(af(1, c)).min(af(2, c)),
                        })
                    }
                    Scalar::Int => {
                        let x = a(0, c) as i32;
                        (match b {
                            Min => x.min(a(1, c) as i32),
                            Max => x.max(a(1, c) as i32),
                            _ => x.max(a(1, c) as i32).min(a(2, c) as i32),
                        }) as u32
                    }
                    _ => {
                        let x = a(0, c);
                        match b {
                            Min => x.min(a(1, c)),
                            Max => x.max(a(1, c)),
                            _ => x.max(a(1, c)).min(a(2, c)),
                        }
                    }
                }
            }
        }
        Mix => {
            for c in 0..n {
                let (x, y, t) = (af(0, c), af(1, c), af(2, c));
                out[c] = fb(x * (1.0 - t) + y * t);
            }
        }
        MixBool => {
            for c in 0..n {
                out[c] = if a(2, c) != 0 { a(1, c) } else { a(0, c) };
            }
        }
        Step => {
            for c in 0..n {
                out[c] = fb(if af(1, c) < af(0, c) { 0.0 } else { 1.0 });
            }
        }
        Smoothstep => {
            for c in 0..n {
                let (e0, e1, x) = (af(0, c), af(1, c), af(2, c));
                let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
                out[c] = fb(t * t * (3.0 - 2.0 * t));
            }
        }
        IsNan => (0..n).for_each(|c| out[c] = af(0, c).is_nan() as u32),
        IsInf => (0..n).for_each(|c| out[c] = af(0, c).is_infinite() as u32),
        FloatBitsToInt | FloatBitsToUint | IntBitsToFloat | UintBitsToFloat => (0..n).for_each(|c| out[c] = a(0, c)),
        PackSnorm2x16 => {
            let p = |x: f32| ((x.clamp(-1.0, 1.0) * 32767.0).round() as i16) as u16 as u32;
            out[0] = p(af(0, 0)) | (p(af(0, 1)) << 16);
        }
        UnpackSnorm2x16 => {
            let u = |v: u32| fb(((v as u16 as i16) as f32 / 32767.0).clamp(-1.0, 1.0));
            out[0] = u(a(0, 0) & 0xffff);
            out[1] = u(a(0, 0) >> 16);
        }
        PackUnorm2x16 => {
            let p = |x: f32| (x.clamp(0.0, 1.0) * 65535.0).round() as u32;
            out[0] = p(af(0, 0)) | (p(af(0, 1)) << 16);
        }
        UnpackUnorm2x16 => {
            out[0] = fb((a(0, 0) & 0xffff) as f32 / 65535.0);
            out[1] = fb((a(0, 0) >> 16) as f32 / 65535.0);
        }
        PackHalf2x16 => out[0] = f32_to_half(af(0, 0)) as u32 | ((f32_to_half(af(0, 1)) as u32) << 16),
        UnpackHalf2x16 => {
            out[0] = fb(half_to_f32((a(0, 0) & 0xffff) as u16));
            out[1] = fb(half_to_f32((a(0, 0) >> 16) as u16));
        }
        Length => out[0] = fb(norm(args[0].0)),
        Distance => {
            let m = args[0].1.components();
            let s: f32 = (0..m).map(|c| (af(0, c) - af(1, c)).powi(2)).sum();
            out[0] = fb(s.sqrt());
        }
        Dot => {
            let m = args[0].1.components();
            out[0] = fb((0..m).map(|c| af(0, c) * af(1, c)).sum());
        }
        Cross => {
            let (x, y) = ([af(0, 0), af(0, 1), af(0, 2)], [af(1, 0), af(1, 1), af(1, 2)]);
            out[0] = fb(x[1] * y[2] - y[1] * x[2]);
            out[1] = fb(x[2] * y[0] - y[2] * x[0]);
            out[2] = fb(x[0] * y[1] - y[0] * x[1]);
        }
        Normalize => {
            let l = norm(args[0].0);
            map1(out, &|x| x / l);
        }
        FaceForward => {
            let d: f32 = (0..n).map(|c| af(2, c) * af(1, c)).sum();
            map1(out, &|x| if d < 0.0 { x } else { -x });
        }
        Reflect => {
            let d: f32 = (0..n).map(|c| af(1, c) * af(0, c)).sum();
            for c in 0..n {
                out[c] = fb(af(0, c) - 2.0 * d * af(1, c));
            }
        }
        Refract => {
            let eta = af(2, 0);
            let d: f32 = (0..n).map(|c| af(1, c) * af(0, c)).sum();
            let k = 1.0 - eta * eta * (1.0 - d * d);
            for c in 0..n {
                out[c] = fb(if k < 0.0 { 0.0 } else { eta * af(0, c) - (eta * d + k.sqrt()) * af(1, c) });
            }
        }
        MatrixCompMult => (0..n).for_each(|c| out[c] = fb(af(0, c) * af(1, c))),
        OuterProduct => {
            let (rows, cols) = (args[0].1.components(), args[1].1.components());
            for col in 0..cols {
                for row in 0..rows {
                    out[col * rows + row] = fb(af(0, row) * af(1, col));
                }
            }
        }
        Transpose => {
            let Base::Matrix(cols, rows) = args[0].1.base else { return };
            let (cols, rows) = (cols as usize, rows as usize);
            for c in 0..cols {
                for r in 0..rows {
                    out[r * cols + c] = a(0, c * rows + r);
                }
            }
        }
        Determinant => {
            let m: Vec<f32> = args[0].0.iter().map(|c| f(*c)).collect();
            out[0] = fb(determinant(&m));
        }
        Inverse => {
            let m: Vec<f32> = args[0].0.iter().map(|c| f(*c)).collect();
            for (o, v) in out.iter_mut().zip(inverse(&m)) {
                *o = fb(v);
            }
        }
        LessThan | LessThanEqual | GreaterThan | GreaterThanEqual | Equal | NotEqual => {
            for c in 0..n {
                let (x, y) = (a(0, c), a(1, c));
                let ord = match kind {
                    Scalar::Float => f(x).partial_cmp(&f(y)),
                    Scalar::Int => Some((x as i32).cmp(&(y as i32))),
                    _ => Some(x.cmp(&y)),
                };
                use std::cmp::Ordering as O;
                out[c] = match b {
                    LessThan => ord == Some(O::Less),
                    LessThanEqual => matches!(ord, Some(O::Less | O::Equal)),
                    GreaterThan => ord == Some(O::Greater),
                    GreaterThanEqual => matches!(ord, Some(O::Greater | O::Equal)),
                    Equal => ord == Some(O::Equal),
                    _ => ord != Some(O::Equal),
                } as u32;
            }
        }
        Any => out[0] = args[0].0.iter().any(|c| *c != 0) as u32,
        All => out[0] = args[0].0.iter().all(|c| *c != 0) as u32,
        Not => (0..n).for_each(|c| out[c] = (a(0, c) == 0) as u32),
        // Derivatives of a single invocation are zero; quads are not modelled.
        Dfdx | Dfdy | Fwidth => (0..n).for_each(|c| out[c] = fb(0.0)),
        Texture(_) | TextureSize | TexelFetch | TexelFetchOffset => unreachable!("texture built-ins are evaluated by the executor"),
    }
}

fn norm(cells: &[u32]) -> f32 {
    cells.iter().map(|c| f(*c) * f(*c)).sum::<f32>().sqrt()
}

pub(crate) fn determinant(m: &[f32]) -> f32 {
    match m.len() {
        4 => m[0] * m[3] - m[2] * m[1],
        9 => {
            m[0] * (m[4] * m[8] - m[7] * m[5]) - m[3] * (m[1] * m[8] - m[7] * m[2]) + m[6] * (m[1] * m[5] - m[4] * m[2])
        }
        16 => {
            let mut d = 0.0;
            for c in 0..4 {
                let minor: Vec<f32> = (0..4)
                    .filter(|&k| k != c)
                    .flat_map(|k| (1..4).map(move |r| (k, r)))
                    .map(|(k, r)| m[k * 4 + r])
                    .collect();
                let s = if c % 2 == 0 { 1.0 } else { -1.0 };
                d += s * m[c * 4] * determinant(&minor);
            }
            d
        }
        _ => 0.0,
    }
}

fn inverse(m: &[f32]) -> Vec<f32> {
    let n = (m.len() as f32).sqrt() as usize;
    let det = determinant(m);
    let mut out = vec![0.0; m.len()];
    for c in 0..n {
        for r in 0..n {
            // Cofactor of element (column c, row r), transposed into (column r, row c).
            let minor: Vec<f32> = (0..n)
                .filter(|&k| k != c)
                .flat_map(|k| (0..n).filter(move |&j| j != r).map(move |j| (k, j)))
                .map(|(k, j)| m[k * n + j])
                .collect();
            let s = if (c + r) % 2 == 0 { 1.0 } else { -1.0 };
            let cof = if n == 1 { 1.0 } else { s * determinant(&minor) };
            out[r * n + c] = cof / det;
        }
    }
    out
}

pub(crate) fn f32_to_half(x: f32) -> u16 {
    let b = x.to_bits();
    let sign = ((b >> 16) & 0x8000) as u16;
    let exp = ((b >> 23) & 0xff) as i32;
    let mant = b & 0x7f_ffff;
    if exp == 0xff {
        return sign | 0x7c00 | if mant != 0 { 0x200 } else { 0 };
    }
    let e = exp - 127 + 15;
    if e >= 0x1f {
        return sign | 0x7c00;
    }
    if e <= 0 {
        if e < -10 {
            return sign;
        }
        let m = (mant | 0x80_0000) >> (1 - e);
        let round = (m >> 12) & 1;
        return sign | ((m >> 13) + round) as u16;
    }
    let half = sign as u32 | ((e as u32) << 10) | (mant >> 13);
    let round = (mant >> 12) & 1;
    (half + round) as u16
}

pub(crate) fn half_to_f32(h: u16) -> f32 {
    let sign = ((h as u32) & 0x8000) << 16;
    let exp = ((h >> 10) & 0x1f) as u32;
    let mant = (h & 0x3ff) as u32;
    let bits = match exp {
        0 if mant == 0 => sign,
        0 => {
            let mut e = 127 - 15 + 1;
            let mut m = mant;
            while m & 0x400 == 0 {
                m <<= 1;
                e -= 1;
            }
            sign | (e << 23) | ((m & 0x3ff) << 13)
        }
        0x1f => sign | 0x7f80_0000 | (mant << 13),
        _ => sign | ((exp + 127 - 15) << 23) | (mant << 13),
    };
    f32::from_bits(bits)
}
