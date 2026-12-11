//! Executable form of a shader: instructions over a flat array of 32-bit cells.
//! GLSL forbids recursion, so every variable and temporary has a static address.
use super::builtins::{Builtin, Tex};
use super::types::{Scalar, Type};

pub(crate) type Addr = u32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Shl,
    Shr,
    And,
    Or,
    Xor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum COp {
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Clone, Debug)]
pub(crate) enum Op {
    Copy { dst: Addr, src: Addr, n: u32 },
    /// Converts `n` cells from one scalar kind to another; a scalar source is broadcast when `splat`.
    Conv { dst: Addr, src: Addr, n: u32, from: Scalar, to: Scalar, splat: bool },
    Swz { dst: Addr, src: Addr, comps: [u8; 4], n: u8 },
    /// Component-wise arithmetic; `sa`/`sb` broadcast a scalar operand.
    Arith { op: AOp, k: Scalar, dst: Addr, a: Addr, b: Addr, n: u32, sa: bool, sb: bool },
    Neg { k: Scalar, dst: Addr, a: Addr, n: u32 },
    Not { dst: Addr, a: Addr },
    BitNot { dst: Addr, a: Addr, n: u32 },
    Cmp { op: COp, k: Scalar, dst: Addr, a: Addr, b: Addr },
    /// Whole-value equality; `kinds` gives the scalar kind of every cell.
    Eq { dst: Addr, a: Addr, b: Addr, kinds: Box<[Scalar]>, ne: bool },
    LogicalXor { dst: Addr, a: Addr, b: Addr },
    /// Column-major product of an (r × k) and a (k × c) matrix; vectors are 1-wide matrices.
    MatMul { dst: Addr, a: Addr, b: Addr, r: u8, k: u8, c: u8 },
    /// Matrix construction from another matrix (copy overlap, identity elsewhere).
    MatResize { dst: Addr, src: Addr, sc: u8, sr: u8, dc: u8, dr: u8 },
    /// Diagonal matrix from a scalar (already converted to float).
    MatDiag { dst: Addr, src: Addr, c: u8, r: u8 },
    Call1 { b: Builtin, dst: Addr, args: Box<[(Addr, Type)]>, ret: Type },
    Tex { t: Tex, b: Builtin, dst: Addr, args: Box<[(Addr, Type)]>, result: Scalar, shadow: bool },
    /// `acc (=|+=) clamp(idx, 0, len-1) * stride`; an index cell holds an int or uint.
    Index { acc: Addr, idx: Addr, stride: u32, len: u32, unsigned: bool, first: bool },
    /// Load `n` cells (or `comps`) from `base + off`.
    Load { dst: Addr, base: Addr, off: Option<Addr>, n: u32, comps: Option<([u8; 4], u8)> },
    Store { base: Addr, off: Option<Addr>, src: Addr, n: u32, comps: Option<([u8; 4], u8)> },
    Jmp(u32),
    /// Jump when the boolean cell is zero.
    Jz(Addr, u32),
    Jnz(Addr, u32),
    Call(u32),
    Ret,
    Discard,
    Halt,
    /// Integer switch dispatch: jump to the matching case or `default`.
    Switch { sel: Addr, unsigned: bool, cases: Box<[(i64, u32)]>, default: u32 },
}

/// A compiled shader stage.
#[derive(Clone, Debug)]
pub(crate) struct Program {
    pub code: Vec<Op>,
    /// Initial memory: constants are preloaded, everything else is zero.
    pub init: Vec<u32>,
    /// Entry point of the global-initializer prelude, which falls into main.
    pub entry: u32,
    pub var_addr: Vec<Addr>,
    /// First cell of expression temporaries and constants; variables and
    /// function results lie below it.
    pub temps: Addr,
}
