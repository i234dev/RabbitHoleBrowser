//! GLSL ES types (ESSL 1.00 §4.1, ESSL 3.00 §4.1).
//! Every value occupies `cells()` 32-bit cells; floats are stored as their
//! bit patterns, booleans as 0/1.
use std::fmt;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Scalar {
    Float,
    Int,
    Uint,
    Bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SamplerDim {
    D2,
    D3,
    Cube,
    D2Array,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct StructDef {
    pub name: String,
    pub fields: Vec<(String, Type)>,
    /// Distinguishes structures with the same name declared in different scopes.
    pub id: u32,
    /// Structures inside one another, this one included.
    pub nesting: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Base {
    Void,
    /// `rows` is 1 for scalars and 2..=4 for vectors.
    Vector(Scalar, u8),
    /// Column count, row count.
    Matrix(u8, u8),
    Sampler { dim: SamplerDim, shadow: bool, result: Scalar },
    Struct(Arc<StructDef>),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Type {
    pub base: Base,
    /// `Some(n)` for arrays of `n` elements (ESSL only has one-dimensional arrays).
    pub array: Option<u32>,
}

impl Type {
    pub const VOID: Type = Type { base: Base::Void, array: None };
    pub fn scalar(s: Scalar) -> Self {
        Self::vector(s, 1)
    }
    pub fn vector(s: Scalar, n: u8) -> Self {
        Type { base: Base::Vector(s, n), array: None }
    }
    pub fn matrix(c: u8, r: u8) -> Self {
        Type { base: Base::Matrix(c, r), array: None }
    }
    pub fn float() -> Self {
        Self::scalar(Scalar::Float)
    }
    pub fn int() -> Self {
        Self::scalar(Scalar::Int)
    }
    pub fn uint() -> Self {
        Self::scalar(Scalar::Uint)
    }
    pub fn boolean() -> Self {
        Self::scalar(Scalar::Bool)
    }
    pub fn element(&self) -> Type {
        Type { base: self.base.clone(), array: None }
    }
    pub fn with_array(&self, n: u32) -> Type {
        Type { base: self.base.clone(), array: Some(n) }
    }
    pub fn is_array(&self) -> bool {
        self.array.is_some()
    }
    pub fn is_void(&self) -> bool {
        matches!(self.base, Base::Void) && self.array.is_none()
    }
    /// Scalar kind of a scalar, vector or matrix (matrices are float).
    pub fn scalar_kind(&self) -> Option<Scalar> {
        if self.array.is_some() {
            return None;
        }
        match self.base {
            Base::Vector(s, _) => Some(s),
            Base::Matrix(..) => Some(Scalar::Float),
            _ => None,
        }
    }
    pub fn is_scalar(&self) -> bool {
        self.array.is_none() && matches!(self.base, Base::Vector(_, 1))
    }
    pub fn is_vector(&self) -> bool {
        self.array.is_none() && matches!(self.base, Base::Vector(_, n) if n > 1)
    }
    pub fn is_matrix(&self) -> bool {
        self.array.is_none() && matches!(self.base, Base::Matrix(..))
    }
    pub fn is_sampler(&self) -> bool {
        matches!(self.base, Base::Sampler { .. })
    }
    pub fn is_struct(&self) -> bool {
        matches!(self.base, Base::Struct(_))
    }
    pub fn rows(&self) -> u8 {
        match self.base {
            Base::Vector(_, n) => n,
            Base::Matrix(_, r) => r,
            _ => 0,
        }
    }
    /// Number of scalar components of a scalar, vector or matrix.
    pub fn components(&self) -> usize {
        match self.base {
            Base::Vector(_, n) => n as usize,
            Base::Matrix(c, r) => c as usize * r as usize,
            _ => 0,
        }
    }
    /// Check the full layout before the front end admits a type.
    pub fn checked_cells(&self) -> Option<usize> {
        let one = match &self.base {
            Base::Void => 0,
            Base::Vector(_, n) => *n as usize,
            Base::Matrix(c, r) => *c as usize * *r as usize,
            Base::Sampler { .. } => 1,
            Base::Struct(s) => s.fields.iter().try_fold(0usize, |n, (_, t)| n.checked_add(t.checked_cells()?))?,
        };
        one.checked_mul(self.array.unwrap_or(1) as usize)
    }
    /// Size of a validated type. Overflow can never make a type look small.
    /// Built-in functions ask this for every argument while a shader runs, and
    /// those are plain vectors and matrices.
    #[inline]
    pub fn cells(&self) -> usize {
        match (&self.array, &self.base) {
            (None, Base::Vector(_, n)) => *n as usize,
            (None, Base::Matrix(c, r)) => *c as usize * *r as usize,
            _ => self.checked_cells().unwrap_or(usize::MAX),
        }
    }
    /// Whether this type (or any member) is a sampler, which restricts its use.
    pub fn contains_sampler(&self) -> bool {
        match &self.base {
            Base::Sampler { .. } => true,
            Base::Struct(s) => s.fields.iter().any(|(_, t)| t.contains_sampler()),
            _ => false,
        }
    }
    pub fn contains_array(&self) -> bool {
        self.array.is_some()
            || match &self.base {
                Base::Struct(s) => s.fields.iter().any(|(_, t)| t.contains_array()),
                _ => false,
            }
    }
    pub fn contains_struct(&self) -> bool {
        match &self.base {
            Base::Struct(_) => true,
            _ => false,
        }
    }
    /// Type with the same shape but another scalar kind (for constructors and relational builtins).
    pub fn with_scalar(&self, s: Scalar) -> Type {
        match self.base {
            Base::Vector(_, n) => Type::vector(s, n),
            _ => self.clone(),
        }
    }
    /// GLSL spelling, for messages and `getActiveUniform` reflection.
    pub fn name(&self) -> String {
        let base = match &self.base {
            Base::Void => "void".to_string(),
            Base::Vector(s, 1) => match s {
                Scalar::Float => "float",
                Scalar::Int => "int",
                Scalar::Uint => "uint",
                Scalar::Bool => "bool",
            }
            .to_string(),
            Base::Vector(s, n) => format!(
                "{}vec{n}",
                match s {
                    Scalar::Float => "",
                    Scalar::Int => "i",
                    Scalar::Uint => "u",
                    Scalar::Bool => "b",
                }
            ),
            Base::Matrix(c, r) if c == r => format!("mat{c}"),
            Base::Matrix(c, r) => format!("mat{c}x{r}"),
            Base::Sampler { dim, shadow, result } => {
                let p = match result {
                    Scalar::Int => "i",
                    Scalar::Uint => "u",
                    _ => "",
                };
                let d = match dim {
                    SamplerDim::D2 => "2D",
                    SamplerDim::D3 => "3D",
                    SamplerDim::Cube => "Cube",
                    SamplerDim::D2Array => "2DArray",
                };
                format!("{p}sampler{d}{}", if *shadow { "Shadow" } else { "" })
            }
            Base::Struct(s) => s.name.clone(),
        };
        match self.array {
            Some(n) => format!("{base}[{n}]"),
            None => base,
        }
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name())
    }
}

/// Parses a built-in type keyword. `version` hides ESSL 3.00-only types from 1.00 shaders.
pub(crate) fn builtin_type(name: &str, version: u32) -> Option<Type> {
    use Scalar::*;
    let t = match name {
        "void" => Type::VOID,
        "float" => Type::float(),
        "int" => Type::int(),
        "bool" => Type::boolean(),
        "vec2" | "vec3" | "vec4" => Type::vector(Float, name.as_bytes()[3] - b'0'),
        "ivec2" | "ivec3" | "ivec4" => Type::vector(Int, name.as_bytes()[4] - b'0'),
        "bvec2" | "bvec3" | "bvec4" => Type::vector(Bool, name.as_bytes()[4] - b'0'),
        "mat2" | "mat3" | "mat4" => {
            let n = name.as_bytes()[3] - b'0';
            Type::matrix(n, n)
        }
        "sampler2D" => sampler(SamplerDim::D2, false, Float),
        "samplerCube" => sampler(SamplerDim::Cube, false, Float),
        _ if version < 300 => return None,
        "uint" => Type::uint(),
        "uvec2" | "uvec3" | "uvec4" => Type::vector(Uint, name.as_bytes()[4] - b'0'),
        "mat2x2" | "mat2x3" | "mat2x4" | "mat3x2" | "mat3x3" | "mat3x4" | "mat4x2" | "mat4x3" | "mat4x4" => {
            let b = name.as_bytes();
            Type::matrix(b[3] - b'0', b[5] - b'0')
        }
        "sampler3D" => sampler(SamplerDim::D3, false, Float),
        "sampler2DArray" => sampler(SamplerDim::D2Array, false, Float),
        "sampler2DShadow" => sampler(SamplerDim::D2, true, Float),
        "samplerCubeShadow" => sampler(SamplerDim::Cube, true, Float),
        "sampler2DArrayShadow" => sampler(SamplerDim::D2Array, true, Float),
        "isampler2D" => sampler(SamplerDim::D2, false, Int),
        "isampler3D" => sampler(SamplerDim::D3, false, Int),
        "isamplerCube" => sampler(SamplerDim::Cube, false, Int),
        "isampler2DArray" => sampler(SamplerDim::D2Array, false, Int),
        "usampler2D" => sampler(SamplerDim::D2, false, Uint),
        "usampler3D" => sampler(SamplerDim::D3, false, Uint),
        "usamplerCube" => sampler(SamplerDim::Cube, false, Uint),
        "usampler2DArray" => sampler(SamplerDim::D2Array, false, Uint),
        _ => return None,
    };
    Some(t)
}

fn sampler(dim: SamplerDim, shadow: bool, result: Scalar) -> Type {
    Type { base: Base::Sampler { dim, shadow, result }, array: None }
}

/// Words reserved by ESSL 1.00 §3.7 / 3.00 §3.8 that are not otherwise keywords.
pub(crate) fn reserved(name: &str, version: u32) -> bool {
    const COMMON: &[&str] = &[
        "asm", "class", "union", "enum", "typedef", "template", "this", "goto", "inline", "noinline", "volatile", "public",
        "static", "extern", "external", "interface", "long", "short", "double", "half", "fixed", "unsigned", "superp",
        "input", "output", "hvec2", "hvec3", "hvec4", "dvec2", "dvec3", "dvec4", "fvec2", "fvec3", "fvec4", "sampler3DRect",
        "sizeof", "cast", "namespace", "using", "sampler1D", "sampler1DShadow", "sampler2DRect", "sampler2DRectShadow",
    ];
    const V100: &[&str] = &[
        // ESSL 1.0.17 §3.7 (ESSL 3.00 type names such as mat2x2 and uint are free identifiers here).
        "packed", "switch", "default", "flat", "sampler3D", "sampler2DShadow", "in", "out", "inout", "do",
    ];
    const V300: &[&str] = &[
        "attribute", "varying", "coherent", "restrict", "readonly", "writeonly", "resource", "atomic_uint", "noperspective",
        "patch", "sample", "subroutine", "common", "partition", "active", "filter", "image1D", "image2D", "image3D",
        "imageCube", "iimage1D", "iimage2D", "iimage3D", "iimageCube", "uimage1D", "uimage2D", "uimage3D", "uimageCube",
        "image1DArray", "image2DArray", "iimage1DArray", "iimage2DArray", "uimage1DArray", "uimage2DArray", "imageBuffer",
        "iimageBuffer", "uimageBuffer", "sampler1DArray", "sampler1DArrayShadow", "isampler1D", "isampler1DArray",
        "usampler1D", "usampler1DArray", "isampler2DRect", "usampler2DRect", "samplerBuffer", "isamplerBuffer",
        "usamplerBuffer", "sampler2DMS", "isampler2DMS", "usampler2DMS", "sampler2DMSArray", "isampler2DMSArray",
        "usampler2DMSArray", "trunc", "resource",
    ];
    COMMON.contains(&name)
        || (version < 300 && V100.contains(&name))
        || (version >= 300 && V300.contains(&name) && name != "trunc")
}
