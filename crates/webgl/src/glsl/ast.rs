//! Typed syntax tree produced by the front end and consumed by code generation.
use super::builtins::Builtin;
use super::types::{Scalar, Type};

pub(crate) type VarId = usize;
pub(crate) type FnId = usize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Storage {
    /// Ordinary global or local variable.
    Plain,
    Const,
    Uniform,
    /// Vertex shader input (`attribute` / `in`).
    VertexIn,
    /// Vertex output or fragment input (`varying` / `out` / `in`).
    Varying,
    /// ESSL 3.00 fragment output.
    FragOut,
    /// Function parameter.
    Param(ParamDir),
    /// gl_Position, gl_FragColor, gl_FragCoord, …
    Builtin,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ParamDir {
    In,
    Out,
    InOut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Precision {
    Low,
    Medium,
    High,
}

#[derive(Clone, Debug)]
pub(crate) struct Var {
    pub name: String,
    pub ty: Type,
    pub storage: Storage,
    pub precision: Option<Precision>,
    /// Value of `const` variables, folded at compile time.
    pub constant: Option<std::sync::Arc<Vec<u32>>>,
    pub location: Option<u32>,
    pub flat: bool,
    pub invariant: bool,
    /// Declared `centroid`; only [`super::emit`] reads it.
    pub centroid: bool,
    /// Read-only built-ins (gl_FragCoord, gl_VertexID, …).
    pub read_only: bool,
    pub global: bool,
    /// Uniform block this variable stands for (index into the module's blocks).
    pub block: Option<usize>,
}

/// A uniform block (ESSL 3.00 §4.3.7).
#[derive(Clone, Debug)]
pub(crate) struct Block {
    pub name: String,
    /// Instance name, if the block was declared with one.
    pub instance: Option<String>,
    /// Variable holding the members as a structure (or an array of them).
    pub var: VarId,
    /// Whether each member is laid out row-major.
    pub row_major: Vec<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UnOp {
    Neg,
    Not,
    BitNot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BinOp {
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
    Lt,
    Le,
    Gt,
    Ge,
    /// Whole-value equality of any non-sampler type.
    Eq,
    Ne,
    LogicalXor,
}

#[derive(Clone, Debug)]
pub(crate) struct Expr {
    pub ty: Type,
    pub kind: ExprKind,
    /// Constant expression per ESSL §5.10 / §4.3.3.
    pub constant: bool,
}

#[derive(Clone, Debug)]
pub(crate) enum ExprKind {
    /// Literal cells of `ty`. Shared: a constant array is named often and
    /// kept once.
    Lit(std::sync::Arc<Vec<u32>>),
    Var(VarId),
    Index(Box<Expr>, Box<Expr>),
    Field(Box<Expr>, usize),
    Swizzle(Box<Expr>, Vec<u8>),
    Unary(UnOp, Box<Expr>),
    /// Component-wise or algebraic binary operation; operands keep their own types.
    Binary(BinOp, Box<Expr>, Box<Expr>),
    /// Short-circuit `&&` (true) / `||` (false).
    Logical(bool, Box<Expr>, Box<Expr>),
    Ternary(Box<Expr>, Box<Expr>, Box<Expr>),
    /// Assignment; `op` is the compound operator.
    Assign(Option<BinOp>, Box<Expr>, Box<Expr>),
    /// Pre/post increment/decrement: (prefix, increment).
    IncDec(bool, bool, Box<Expr>),
    Construct(Vec<Expr>),
    Call(FnId, Vec<Expr>),
    Builtin(Builtin, Vec<Expr>),
    Comma(Box<Expr>, Box<Expr>),
}

impl Expr {
    pub fn lit(ty: Type, cells: Vec<u32>) -> Self {
        Expr { ty, kind: ExprKind::Lit(cells.into()), constant: true }
    }
    pub fn float(v: f32) -> Self {
        Self::lit(Type::float(), vec![v.to_bits()])
    }
    pub fn int(v: i32) -> Self {
        Self::lit(Type::int(), vec![v as u32])
    }
    pub fn scalar_kind(&self) -> Option<Scalar> {
        self.ty.scalar_kind()
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Stmt {
    Expr(Expr),
    Decl(VarId, Option<Expr>),
    Block(Vec<Stmt>),
    If(Expr, Box<Stmt>, Option<Box<Stmt>>),
    /// init; condition; step; body
    For(Option<Box<Stmt>>, Option<Box<Stmt>>, Option<Expr>, Box<Stmt>),
    While(Box<Stmt>, Box<Stmt>),
    DoWhile(Box<Stmt>, Expr),
    /// Selector and cases: `None` labels the default case.
    Switch(Expr, Vec<(Option<i64>, Vec<Stmt>)>),
    Break,
    Continue,
    Return(Option<Expr>),
    Discard,
    /// A condition declaration `while (bool b = e)` evaluates to the variable.
    CondDecl(VarId, Expr),
}

#[derive(Clone, Debug)]
pub(crate) struct Function {
    pub name: String,
    pub ret: Type,
    /// Precision of the returned value; only [`super::emit`] reads it.
    pub precision: Option<Precision>,
    pub params: Vec<(VarId, ParamDir)>,
    pub body: Option<Vec<Stmt>>,
    pub line: u32,
}
