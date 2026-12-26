//! Writes a linked program as GLSL ES 3.00 for a driver.
//!
//! The text is built from the typed tree alone. Nothing the page wrote reaches
//! it: names are fresh, and comments, macros, pragmas and extensions are gone.
//!
//! What the text promises, as our interpreter does: indices that are not
//! literals are clamped, variables and outputs start at zero, loops that are not
//! plainly short share one counter and leave at its limit, texelFetch out of
//! range reads zero.
//!
//! Left as the language leaves them (an undefined value, never an unsafe access):
//! integer division and remainder by zero, the remainder of negative operands,
//! shifts by negative amounts or by 32 and more, and float operations outside
//! their domain (pow, log, sqrt, asin, normalize of zero, ...).
//!
//! GLSL ES 3.00 cannot ask how many levels a texture holds. Pass the
//! accessible range with each sampler and check it before even textureSize.
use std::collections::{BTreeMap, HashMap, HashSet};

use super::ast::*;
use super::builtins::{Builtin, Tex};
use super::front::Module;
use super::types::{Base, SamplerDim, Scalar, StructDef, Type};
use super::Compiled;
use crate::program::Executable;

/// Iterations one stage invocation may spend in loops that are not plainly short.
pub(crate) const LOOP_LIMIT: u32 = 1_000_000;
/// Longest text of the two stages together.
const MAX_TEXT: usize = 1 << 20;
/// Deepest nesting of expressions, and of statements.
const MAX_DEPTH: u32 = 200;
/// Largest nest of loops, by total iterations, that needs no counter.
const PLAIN_TRIPS: u64 = 4096;
/// Estimated scalar work after inlining and unrolling plain loops.
const MAX_EXPANDED: u64 = 300_000;
/// Most function calls among them. A phone driver's memory grows with their
/// square: 95 MB for 4,095, 1.2 GB for 16,383, and four times as many took all
/// of the phone's memory and restarted it. The largest real shader seen makes
/// 864.
const MAX_CALLS: u64 = 4096;
/// Arrays longer than this are zeroed by a loop, not a constructor.
const LOOP_ZERO: u32 = 16;

/// A program's two stages and how to find its inputs.
#[derive(Clone, Debug, Default)]
#[allow(dead_code)]
pub(crate) struct Emitted {
    pub vertex: String,
    pub fragment: String,
    /// Name in the text (arrays without `[0]`) and index into `Executable::uniforms`.
    pub uniforms: Vec<(String, usize)>,
    /// Block name in the text and index into `Executable::blocks`.
    /// For an array of blocks, instance `i` is `name[i]`.
    pub blocks: Vec<(String, usize)>,
    /// Transform feedback varyings by name in the text, in `Executable::feedback` order.
    pub feedback: Vec<String>,
}

/// Fails for a program whose trees were not kept or that cannot be expressed
/// within the output limits.
pub(crate) fn program(e: &Executable) -> Result<Emitted, String> {
    with_loop_limit(e, LOOP_LIMIT)
}

type R<T = ()> = Result<T, String>;

/// [`program`] with another loop limit (tests).
pub(crate) fn with_loop_limit(e: &Executable, limit: u32) -> R<Emitted> {
    let (Some(vm), Some(fm)) = (&e.vertex.tree, &e.fragment.tree) else {
        return Err("the shader trees were not kept".into());
    };
    let mut names = Names::default();
    // The fragment stage first: it decides which vertex outputs are varyings.
    let (fragment, _) = Stage::new(e, &e.fragment, fm, &mut names, limit)?.write()?;
    let (vertex, _) = Stage::new(e, &e.vertex, vm, &mut names, limit)?.write()?;
    if vertex.len() + fragment.len() > MAX_TEXT {
        return Err(too_long());
    }
    let mut out = Emitted { vertex, fragment, ..Emitted::default() };
    for (i, s) in e.uniforms.iter().enumerate() {
        let name = names.leaves.get(&s.base_name).ok_or("a uniform is missing from the text")?;
        out.uniforms.push((name.clone(), i));
    }
    for (i, b) in e.blocks.iter().enumerate() {
        let n = names.blocks.get(&b.name).ok_or("a uniform block is missing from the text")?;
        out.blocks.push((format!("b{n}"), i));
    }
    for v in &e.feedback {
        out.feedback.push(names.feedback.get(&v.name).ok_or("a captured output is missing from the text")?.clone());
    }
    Ok(out)
}

fn too_long() -> String {
    "the translated shader is too long".into()
}

/// Samplers are simple fresh names, optionally with a constant array
/// subscript. Their private state follows the same path, including when
/// passed to a function. It never appears in WebGL reflection.
pub(crate) fn sampler_state(name: &str) -> String {
    format!("m{name}")
}

fn state_declaration(t: &Type, name: &str) -> String {
    let size = t.array.map_or(String::new(), |n| format!("[{n}]"));
    format!("highp vec4 {}{size}", sampler_state(name))
}

/// Cost of the emitted code at one site, including nested calls. Count a
/// helper on every use, even when its definition is shared. An intrinsic is
/// scalar work, only calls with a body in the output count as inlining sites.
#[derive(Clone, Copy, Debug, Default)]
struct Expansion {
    calls: u64,
    work: u64,
}

impl Expansion {
    fn call(work: u64) -> Self {
        Self { calls: 1, work }
    }

    fn repeated(self, times: u64) -> Self {
        Self { calls: self.calls.saturating_mul(times), work: self.work.saturating_mul(times) }
    }

    fn add(&mut self, other: Self) -> R {
        self.calls = self.calls.saturating_add(other.calls);
        self.work = self.work.saturating_add(other.work);
        if self.work > MAX_EXPANDED || self.calls > MAX_CALLS {
            return Err("the shader's function calls expand to too much code".into());
        }
        Ok(())
    }

    fn cells(&mut self, ty: &Type) -> R {
        self.add(Self { calls: 0, work: ty.cells().max(1) as u64 })
    }
}

#[derive(Clone)]
struct Helper {
    name: String,
    cost: Expansion,
}

/// Names shared by the two stages.
#[derive(Default)]
struct Names {
    next: u32,
    /// Default-block uniforms by page name.
    uniforms: HashMap<String, String>,
    /// Uniform leaves by page path, as `Executable::uniforms` lists them.
    leaves: HashMap<String, String>,
    /// Uniform blocks by page name.
    blocks: HashMap<String, u32>,
    /// Structures by page shape.
    structs: HashMap<String, String>,
    /// Indices into `Executable::varyings` the fragment stage reads.
    read_varyings: HashSet<usize>,
    /// Captured vertex outputs by page name.
    feedback: HashMap<String, String>,
}

impl Names {
    fn fresh(&mut self, prefix: &str) -> String {
        self.next += 1;
        format!("{prefix}{}", self.next)
    }
}

struct Stage<'a, 'n> {
    e: &'a Executable,
    c: &'a Compiled,
    m: &'a Module,
    names: &'n mut Names,
    limit: u32,
    used: Vec<bool>,
    vars: Vec<Option<String>>,
    funcs: Vec<String>,
    /// Iterations of the loops around each call of a function, at most.
    around: Vec<u64>,
    /// Iterations of the loops around the statement being written.
    trips: u64,
    /// Uniform structures holding samplers, written leaf by leaf.
    flattened: HashSet<VarId>,
    declared: HashSet<String>,
    /// Structures already written, by the front end's id, so that each is
    /// visited once however often it is a member of another.
    struct_ids: HashMap<u32, String>,
    structs: String,
    constants: String,
    constant_names: HashMap<(String, Vec<u32>), String>,
    helpers: String,
    helper_names: HashMap<String, Helper>,
    /// Functions are written callees first. Each cost includes the call.
    costs: Vec<Expansion>,
    cost: Expansion,
    counted: bool,
}

fn prefix(p: Option<Precision>) -> &'static str {
    match p {
        Some(Precision::Low) => "lowp ",
        Some(Precision::Medium) => "mediump ",
        _ => "highp ",
    }
}

/// The precision qualifier a declaration of `t` takes, if any.
fn qualifier(t: &Type, p: Option<Precision>) -> &'static str {
    match t.base {
        Base::Vector(Scalar::Bool, _) | Base::Struct(_) | Base::Void => "",
        _ => prefix(p),
    }
}

fn index_length(t: &Type) -> u32 {
    match (t.array, &t.base) {
        (Some(n), _) => n,
        (None, Base::Vector(_, n)) => *n as u32,
        (None, Base::Matrix(c, _)) => *c as u32,
        _ => 1,
    }
}

fn float(bits: u32) -> String {
    let v = f32::from_bits(bits);
    let plain = bits == 0 || (v.is_normal() && (1e-30..1e30).contains(&v.abs()));
    if !plain {
        return format!("uintBitsToFloat({bits}u)");
    }
    let mut s = format!("{v:?}");
    if !s.contains(['.', 'e']) {
        s.push_str(".0");
    }
    if v < 0.0 { format!("({s})") } else { s }
}

fn scalar(s: Scalar, c: u32) -> String {
    match s {
        Scalar::Float => float(c),
        Scalar::Int if c as i32 == i32::MIN => "(-2147483647 - 1)".into(),
        Scalar::Int if (c as i32) < 0 => format!("({})", c as i32),
        Scalar::Int => format!("{}", c as i32),
        Scalar::Uint => format!("{c}u"),
        Scalar::Bool => if c != 0 { "true" } else { "false" }.into(),
    }
}

/// The variable an l-value (or an access chain) starts at.
fn root(e: &Expr) -> Option<VarId> {
    match &e.kind {
        ExprKind::Var(v) => Some(*v),
        ExprKind::Index(a, _) | ExprKind::Field(a, _) | ExprKind::Swizzle(a, _) => root(a),
        _ => None,
    }
}

pub(super) enum Node<'a> {
    S(&'a Stmt),
    E(&'a Expr),
}

/// Operators of one kind are of one precedence and associate to the left, so a
/// chain of them is written, and counted, as one level however long.
fn chain_kind(e: &Expr) -> Option<u8> {
    use BinOp::*;
    match &e.kind {
        ExprKind::Binary(op, ..) => match op {
            Add | Sub => Some(0),
            Mul | Div => Some(1),
            And => Some(2),
            Or => Some(3),
            Xor => Some(4),
            _ => None,
        },
        ExprKind::Logical(and, ..) => Some(5 + *and as u8),
        ExprKind::Comma(..) => Some(7),
        _ => None,
    }
}

fn infix(op: BinOp) -> &'static str {
    use BinOp::*;
    match op {
        Add => "+",
        Sub => "-",
        Mul => "*",
        Div => "/",
        Mod => "%",
        Shl => "<<",
        Shr => ">>",
        And => "&",
        Or => "|",
        Xor => "^",
        Lt => "<",
        Le => "<=",
        Gt => ">",
        Ge => ">=",
        Eq => "==",
        Ne => "!=",
        LogicalXor => "^^",
    }
}

/// The parts of a node, with whether each nests deeper.
fn children<'a>(n: &Node<'a>, out: &mut Vec<(Node<'a>, bool)>) {
    use Node::{E, S};
    match n {
        S(s) => match s {
            Stmt::Expr(e) | Stmt::CondDecl(_, e) | Stmt::Return(Some(e)) | Stmt::Decl(_, Some(e)) => out.push((E(e), false)),
            Stmt::Decl(_, None) | Stmt::Break | Stmt::Continue | Stmt::Discard | Stmt::Return(None) => {}
            Stmt::Block(b) => out.extend(b.iter().map(|s| (S(s), true))),
            Stmt::If(c, a, b) => {
                out.push((E(c), false));
                out.push((S(a), true));
                if let Some(b) = b {
                    // An `else if` chain is written flat.
                    out.push((S(b), !matches!(**b, Stmt::If(..))));
                }
            }
            Stmt::For(i, c, st, b) => {
                out.extend(i.iter().chain(c.iter()).map(|s| (S(s), false)));
                out.extend(st.iter().map(|e| (E(e), false)));
                out.push((S(b), true));
            }
            Stmt::While(c, b) => {
                out.push((S(c), false));
                out.push((S(b), true));
            }
            Stmt::DoWhile(b, c) => {
                out.push((S(b), true));
                out.push((E(c), false));
            }
            Stmt::Switch(sel, cases) => {
                out.push((E(sel), false));
                out.extend(cases.iter().flat_map(|(_, b)| b.iter()).map(|s| (S(s), true)));
            }
        },
        E(e) => match &e.kind {
            ExprKind::Var(_) | ExprKind::Lit(_) => {}
            ExprKind::Index(a, b) | ExprKind::Assign(_, a, b) => {
                out.push((E(a), true));
                out.push((E(b), true));
            }
            ExprKind::Binary(_, a, b) | ExprKind::Logical(_, a, b) | ExprKind::Comma(a, b) => {
                out.push((E(a), chain_kind(e).is_none() || chain_kind(a) != chain_kind(e)));
                out.push((E(b), true));
            }
            ExprKind::Field(a, _) | ExprKind::Swizzle(a, _) | ExprKind::Unary(_, a) | ExprKind::IncDec(_, _, a) => out.push((E(a), true)),
            ExprKind::Ternary(a, b, c) => out.extend([a, b, c].into_iter().map(|e| (E(e), true))),
            ExprKind::Construct(args) | ExprKind::Builtin(_, args) | ExprKind::Call(_, args) => out.extend(args.iter().map(|e| (E(e), true))),
        },
    }
}

/// Visits a tree without recursion.
pub(super) fn walk<'a>(start: Node<'a>, mut visit: impl FnMut(&Node<'a>, u32)) {
    let mut stack = vec![(start, 0u32, 0u32)];
    let mut parts = Vec::new();
    while let Some((node, statements, expressions)) = stack.pop() {
        visit(&node, statements.max(expressions));
        children(&node, &mut parts);
        for (child, deeper) in parts.drain(..) {
            let step = deeper as u32;
            match child {
                Node::S(_) => stack.push((child, statements + step, 0)),
                Node::E(_) => stack.push((child, statements, expressions + step)),
            }
        }
    }
}

/// Whether anything under `body` may write variable `v`.
fn writes(m: &Module, body: &Stmt, v: VarId) -> bool {
    let mut found = false;
    walk(Node::S(body), |n, _| {
        let Node::E(e) = n else { return };
        match &e.kind {
            ExprKind::Assign(_, t, _) | ExprKind::IncDec(_, _, t) => found |= root(t) == Some(v),
            ExprKind::Call(f, args) => {
                for (a, (_, dir)) in args.iter().zip(&m.funcs[*f].params) {
                    found |= *dir != ParamDir::In && root(a) == Some(v);
                }
            }
            ExprKind::Builtin(Builtin::Modf, args) => found |= args.get(1).and_then(root) == Some(v),
            _ => {}
        }
    });
    found
}

impl<'a, 'n> Stage<'a, 'n> {
    fn new(e: &'a Executable, c: &'a Compiled, m: &'a Module, names: &'n mut Names, limit: u32) -> R<Self> {
        // Each active sampler element needs a hardware sampler and one
        // private vector. The device probe reserves this space per stage.
        let samplers = e.uniforms.iter()
            .filter(|s| s.ty.is_sampler() && if c.vertex { s.vs.is_some() } else { s.fs.is_some() })
            .map(|s| u64::from(s.size))
            .sum::<u64>();
        if samplers > u64::from(crate::MAX_TEXTURE_UNITS) {
            return Err("too many texture samplers in a shader stage".into());
        }
        let mut st = Stage {
            e,
            c,
            m,
            names,
            limit,
            used: Vec::new(),
            vars: vec![None; m.vars.len()],
            funcs: vec![String::new(); m.funcs.len()],
            around: vec![0; m.funcs.len()],
            trips: 1,
            flattened: HashSet::new(),
            declared: HashSet::new(),
            struct_ids: HashMap::new(),
            structs: String::new(),
            constants: String::new(),
            constant_names: HashMap::new(),
            helpers: String::new(),
            helper_names: HashMap::new(),
            costs: vec![Expansion::default(); m.funcs.len()],
            cost: Expansion::default(),
            counted: false,
        };
        // Depth is checked before anything recurses over the trees.
        let mut deep = false;
        let bodies = m.funcs.iter().filter_map(|f| f.body.as_ref()).flatten();
        for s in m.globals.iter().chain(bodies) {
            walk(Node::S(s), |_, d| deep |= d > MAX_DEPTH);
        }
        if deep {
            return Err("the shader nests too deeply".into());
        }
        st.used = super::used_vars(m);
        Ok(st)
    }

    // ------------------------------------------------------------- functions
    /// Functions reachable from main or global initializers, callers first.
    fn reachable(&self) -> Vec<FnId> {
        let calls = |body: &[Stmt]| {
            let mut out = Vec::new();
            for s in body {
                walk(Node::S(s), |n, _| {
                    if let Node::E(Expr { kind: ExprKind::Call(g, _), .. }) = n {
                        out.push(*g);
                    }
                });
            }
            out
        };
        let mut seen = vec![false; self.m.funcs.len()];
        let mut post = Vec::new();
        let mut stack = vec![(self.m.main, false)];
        stack.extend(calls(&self.m.globals).into_iter().map(|g| (g, false)));
        while let Some((f, done)) = stack.pop() {
            if done {
                post.push(f);
            } else if !std::mem::replace(&mut seen[f], true) {
                stack.push((f, true));
                if let Some(body) = &self.m.funcs[f].body {
                    stack.extend(calls(body).into_iter().filter(|g| !seen[*g]).map(|g| (g, false)));
                }
            }
        }
        post.reverse();
        post
    }

    /// Omit the counter only if the induction variable and every update are
    /// exact in the highp arithmetic we emit. A mediump value can stop moving
    /// even with a nonzero step, or wrap before it reaches the bound.
    fn trip_count(&self, init: &Option<Box<Stmt>>, cond: &Option<Box<Stmt>>, step: &Option<Expr>, body: &Stmt) -> Option<u64> {
        let Some(Stmt::Decl(i, Some(start))) = init.as_deref() else { return None };
        let i = *i;
        let kind = self.m.vars[i].ty.scalar_kind()?;
        if !self.m.vars[i].ty.is_scalar() || kind == Scalar::Bool {
            return None;
        }
        // Only literals are guaranteed to be the values the driver sees.
        // Constant variables have already been replaced with their values.
        let value = |e: &Expr| match &e.kind {
            ExprKind::Lit(bits) => bits.first().copied(),
            _ => None,
        };
        let number = |c: u32| match kind {
            Scalar::Float => f32::from_bits(c) as f64,
            Scalar::Int => c as i32 as f64,
            _ => c as f64,
        };
        let Some(Stmt::Expr(Expr { kind: ExprKind::Binary(op, a, bound), .. })) = cond.as_deref() else { return None };
        if !matches!(a.kind, ExprKind::Var(v) if v == i) {
            return None;
        }
        let bound = number(value(bound)?);
        let is_i = |t: &Expr| matches!(t.kind, ExprKind::Var(v) if v == i);
        let delta = match &step.as_ref()?.kind {
            ExprKind::IncDec(_, up, t) if is_i(t) => {
                if *up { 1.0 } else { -1.0 }
            }
            ExprKind::Assign(Some(BinOp::Add), t, v) if is_i(t) => number(value(v)?),
            ExprKind::Assign(Some(BinOp::Sub), t, v) if is_i(t) => -number(value(v)?),
            _ => return None,
        };
        if writes(self.m, body, i) {
            return None;
        }
        let mut x = number(value(start)?);
        let exact = |v: f64| match kind {
            Scalar::Float => {
                // In addition to whole numbers, admit small binary fractions
                // for highp loops, checking the result of each addition below.
                let allowed = v.fract() == 0.0
                    || (self.m.vars[i].precision == Some(Precision::High) && (256.0 * v).fract() == 0.0);
                allowed && v.abs() <= 16_777_216.0 && (v as f32) as f64 == v
            }
            Scalar::Int => (i32::MIN as f64..=i32::MAX as f64).contains(&v),
            Scalar::Uint => (0.0..=u32::MAX as f64).contains(&v),
            Scalar::Bool => false,
        };
        if !exact(x) || !exact(bound) || !exact(delta.abs()) || delta == 0.0 {
            return None;
        }
        for n in 0..=PLAIN_TRIPS {
            let go = match op {
                BinOp::Lt => x < bound,
                BinOp::Le => x <= bound,
                BinOp::Gt => x > bound,
                BinOp::Ge => x >= bound,
                BinOp::Ne => x != bound,
                BinOp::Eq => x == bound,
                _ => return None,
            };
            if !go {
                return Some(n);
            }
            x += delta;
            if !exact(x) {
                return None;
            }
        }
        None
    }

    /// The most iterations of all loops around anything in a loop's body, or
    /// `None` when the loop needs the counter.
    fn nest(&self, outer: u64, count: Option<u64>) -> Option<u64> {
        count.map(|n| outer.saturating_mul(n)).filter(|total| *total <= PLAIN_TRIPS)
    }

    /// Records how many iterations surround the calls made under `s`.
    fn measure(&mut self, s: &Stmt, outer: u64) {
        let calls = |node: Node, times: u64, around: &mut Vec<u64>| {
            walk(node, |n, _| {
                if let Node::E(Expr { kind: ExprKind::Call(g, _), .. }) = n {
                    around[*g] = around[*g].max(times);
                }
            })
        };
        match s {
            Stmt::For(i, c, st, b) => {
                let inner = self.nest(outer, self.trip_count(i, c, st, b)).unwrap_or(u64::MAX);
                if let Some(i) = i {
                    calls(Node::S(i), outer, &mut self.around);
                }
                if let Some(c) = c {
                    calls(Node::S(c), inner, &mut self.around);
                }
                if let Some(st) = st {
                    calls(Node::E(st), inner, &mut self.around);
                }
                self.measure(b, inner);
            }
            Stmt::While(c, b) => {
                calls(Node::S(c), u64::MAX, &mut self.around);
                self.measure(b, u64::MAX);
            }
            Stmt::DoWhile(b, c) => {
                calls(Node::E(c), u64::MAX, &mut self.around);
                self.measure(b, u64::MAX);
            }
            Stmt::Block(b) => b.iter().for_each(|s| self.measure(s, outer)),
            Stmt::If(c, a, b) => {
                calls(Node::E(c), outer, &mut self.around);
                self.measure(a, outer);
                if let Some(b) = b {
                    self.measure(b, outer);
                }
            }
            Stmt::Switch(sel, cases) => {
                calls(Node::E(sel), outer, &mut self.around);
                cases.iter().flat_map(|(_, b)| b).for_each(|s| self.measure(s, outer));
            }
            s => calls(Node::S(s), outer, &mut self.around),
        }
    }

    // ----------------------------------------------------------------- types
    /// The name of a type without its array size.
    fn base_name(&mut self, t: &Type) -> R<String> {
        match &t.base {
            Base::Struct(s) => self.struct_name(s),
            _ => Ok(t.element().name()),
        }
    }

    /// The type as written in constructors and return types: `float[3]`.
    fn type_name(&mut self, t: &Type) -> R<String> {
        let mut s = self.base_name(t)?;
        if let Some(n) = t.array {
            s.push_str(&format!("[{n}]"));
        }
        Ok(s)
    }

    /// `mediump float name[3]`.
    fn declaration(&mut self, t: &Type, p: Option<Precision>, name: &str) -> R<String> {
        let mut s = format!("{}{} {name}", qualifier(t, p), self.base_name(t)?);
        if let Some(n) = t.array {
            s.push_str(&format!("[{n}]"));
        }
        Ok(s)
    }

    fn struct_name(&mut self, s: &StructDef) -> R<String> {
        if let Some(name) = self.struct_ids.get(&s.id) {
            return Ok(name.clone());
        }
        if s.fields.iter().any(|(_, t)| t.contains_sampler()) {
            return Err("a structure holding samplers is used as a value".into());
        }
        let mut shape = s.name.clone();
        let mut body = String::new();
        for (i, (field, t)) in s.fields.iter().enumerate() {
            let inner = self.base_name(t)?;
            shape.push_str(&format!(";{field}:{inner}:{:?}", t.array));
            let length = t.array.map_or(String::new(), |n| format!("[{n}]"));
            body.push_str(&format!("{}{inner} m{i}{length}; ", qualifier(t, None)));
        }
        let name = match self.names.structs.get(&shape) {
            Some(n) => n.clone(),
            None => {
                let n = self.names.fresh("s");
                self.names.structs.insert(shape, n.clone());
                n
            }
        };
        if self.declared.insert(name.clone()) {
            self.structs.push_str(&format!("struct {name} {{ {body}}};\n"));
            if self.structs.len() > MAX_TEXT {
                return Err(too_long());
            }
        }
        self.struct_ids.insert(s.id, name.clone());
        Ok(name)
    }

    // ---------------------------------------------------------------- values
    fn value(&mut self, t: &Type, cells: &[u32], out: &mut String) -> R {
        if out.len() > MAX_TEXT {
            return Err(too_long());
        }
        if let Some(n) = t.array {
            let element = t.element();
            let each = element.cells();
            out.push_str(&format!("{}(", self.type_name(t)?));
            for i in 0..n as usize {
                if i > 0 {
                    out.push_str(", ");
                }
                self.value(&element, &cells[i * each..(i + 1) * each], out)?;
            }
        } else {
            match &t.base {
                Base::Vector(s, 1) => {
                    out.push_str(&scalar(*s, cells[0]));
                    return Ok(());
                }
                Base::Vector(s, _) => {
                    out.push_str(&format!("{}(", t.name()));
                    let same = cells.iter().all(|c| *c == cells[0]);
                    let shown = if same { &cells[..1] } else { cells };
                    out.push_str(&shown.iter().map(|c| scalar(*s, *c)).collect::<Vec<_>>().join(", "));
                }
                Base::Matrix(..) => {
                    out.push_str(&format!("{}(", t.name()));
                    out.push_str(&cells.iter().map(|c| float(*c)).collect::<Vec<_>>().join(", "));
                }
                Base::Struct(s) => {
                    out.push_str(&format!("{}(", self.struct_name(s)?));
                    let mut at = 0;
                    for (i, (_, f)) in s.fields.iter().enumerate() {
                        if i > 0 {
                            out.push_str(", ");
                        }
                        self.value(f, &cells[at..at + f.cells()], out)?;
                        at += f.cells();
                    }
                }
                _ => return Err("a value of this type cannot be written".into()),
            }
        }
        out.push(')');
        Ok(())
    }

    /// A literal; arrays and structures become named constants.
    fn literal(&mut self, t: &Type, cells: &[u32], out: &mut String) -> R {
        if !t.is_array() && !t.is_struct() {
            return self.value(t, cells, out);
        }
        let key = (self.type_name(t)?, cells.to_vec());
        if let Some(n) = self.constant_names.get(&key) {
            out.push_str(n);
            return Ok(());
        }
        let name = self.names.fresh("k");
        let declaration = self.declaration(t, Some(Precision::High), &name)?;
        let mut text = String::new();
        self.value(t, cells, &mut text)?;
        self.constants.push_str(&format!("const {declaration} = {text};\n"));
        if self.constants.len() > MAX_TEXT {
            return Err(too_long());
        }
        self.constant_names.insert(key, name.clone());
        out.push_str(&name);
        Ok(())
    }

    fn zero(&mut self, t: &Type) -> R<String> {
        if t.contains_sampler() || t.cells() > 1 << 16 {
            return Err("a variable is too large to clear".into());
        }
        let mut out = String::new();
        self.value(t, &vec![0; t.cells()], &mut out)?;
        Ok(out)
    }

    fn long_array(t: &Type) -> bool {
        t.array.is_some_and(|n| n > LOOP_ZERO)
    }

    /// Statements that set `name` to zero.
    fn clear(&mut self, t: &Type, name: &str, out: &mut String) -> R {
        // A looped clear writes the whole array just like a constructor.
        self.cost.cells(t)?;
        match t.array {
            Some(n) if Self::long_array(t) => {
                let i = self.names.fresh("i");
                let zero = self.zero(&t.element())?;
                out.push_str(&format!("for (highp int {i} = 0; {i} < {n}; {i}++) {{ {name}[{i}] = {zero}; }}\n"));
            }
            _ => {
                let zero = self.zero(t)?;
                out.push_str(&format!("{name} = {zero};\n"));
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------- variables
    fn var_name(&mut self, v: VarId) -> R<String> {
        let var = &self.m.vars[v];
        if var.storage == Storage::Builtin || (var.storage == Storage::Uniform && var.name == "gl_DepthRange") {
            match var.name.as_str() {
                "gl_Position" | "gl_PointSize" | "gl_VertexID" | "gl_InstanceID" | "gl_FragCoord" | "gl_FrontFacing" | "gl_PointCoord" | "gl_FragDepth" => return Ok(var.name.clone()),
                "gl_FragDepthEXT" => return Ok("gl_FragDepth".into()),
                "gl_FragColor" | "gl_FragData" => {}
                _ => return Err("gl_DepthRange is used as a value".into()),
            }
        }
        if let Some(n) = &self.vars[v] {
            return Ok(n.clone());
        }
        if var.storage == Storage::Uniform {
            return Err("a uniform was not declared".into());
        }
        let n = self.names.fresh("v");
        self.vars[v] = Some(n.clone());
        Ok(n)
    }

    /// The page path of an access into a uniform that is written leaf by leaf.
    fn leaf_path(&self, e: &Expr) -> R<String> {
        Ok(match &e.kind {
            ExprKind::Var(v) => self.m.vars[*v].name.clone(),
            ExprKind::Field(b, f) => {
                let Base::Struct(s) = &b.ty.base else { return Err("a field of no structure".into()) };
                format!("{}.{}", self.leaf_path(b)?, s.fields[*f].0)
            }
            ExprKind::Index(b, i) if i.constant => {
                let at = super::fold(&self.m.vars, i).ok_or("an index could not be evaluated")?[0];
                format!("{}[{at}]", self.leaf_path(b)?)
            }
            _ => return Err("an array of structures holding samplers is indexed with a variable".into()),
        })
    }

    /// The name of a block member, if `base.field` is one.
    fn block_member(&self, base: &Expr, field: usize) -> Option<(String, bool)> {
        let var = match &base.kind {
            ExprKind::Var(v) => *v,
            ExprKind::Index(a, _) => match a.kind {
                ExprKind::Var(v) => v,
                _ => return None,
            },
            _ => return None,
        };
        let block = &self.m.blocks[self.m.vars[var].block?];
        let n = self.names.blocks.get(&block.name)?;
        Some((format!("b{n}m{field}"), block.instance.is_none()))
    }

    // ----------------------------------------------------------- expressions
    fn list(&mut self, args: &[Expr], out: &mut String) -> R {
        for (i, a) in args.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            self.expr(a, out)?;
        }
        Ok(())
    }

    /// A binary operation and those of its kind down its left side, without
    /// recursion over them.
    fn binary(&mut self, e: &Expr, out: &mut String) -> R {
        let kind = chain_kind(e);
        let mut rights = Vec::new();
        let mut first = e;
        loop {
            let (op, a, b) = match &first.kind {
                ExprKind::Binary(op, a, b) => (infix(*op), a, b),
                ExprKind::Logical(and, a, b) => (if *and { "&&" } else { "||" }, a, b),
                ExprKind::Comma(a, b) => {
                    if a.ty.contains_array() || b.ty.contains_array() {
                        return Err("the comma operator is applied to arrays".into());
                    }
                    (",", a, b)
                }
                _ => break,
            };
            rights.push((op, b));
            first = a;
            if kind.is_none() || chain_kind(first) != kind {
                break;
            }
            // This left operand is flattened without a recursive expr call.
            self.charge_expr(first)?;
        }
        out.push('(');
        self.expr(first, out)?;
        for (op, b) in rights.into_iter().rev() {
            out.push_str(if op == "," { "" } else { " " });
            out.push_str(op);
            out.push(' ');
            self.expr(b, out)?;
        }
        out.push(')');
        Ok(())
    }

    /// One sampler argument followed by its state. Build the access only
    /// once. Variable indices are handled by the lookup selector instead.
    fn sampler_argument(&mut self, e: &Expr, out: &mut String) -> R {
        if !matches!(e.kind, ExprKind::Var(_) | ExprKind::Field(..) | ExprKind::Index(..)) {
            return Err("unsupported sampler expression".into());
        }
        let mut name = String::new();
        self.expr(e, &mut name)?;
        out.push_str(&name);
        out.push_str(", ");
        out.push_str(&sampler_state(&name));
        Ok(())
    }

    /// An index into something `length` long.
    fn index(&mut self, i: &Expr, length: u32, out: &mut String) -> R {
        let last = length.saturating_sub(1);
        let unsigned = i.ty == Type::uint();
        let fixed = match &i.kind {
            ExprKind::Lit(c) => Some(c[0]),
            _ if i.constant => super::fold(&self.m.vars, i).map(|c| c[0]),
            _ => None,
        };
        if let Some(c) = fixed {
            let v = if unsigned { c as i64 } else { c as i32 as i64 };
            out.push_str(&v.clamp(0, last as i64).to_string());
            if unsigned {
                out.push('u');
            }
            return Ok(());
        }
        out.push_str(if unsigned { "min(" } else { "clamp(" });
        self.expr(i, out)?;
        out.push_str(&if unsigned { format!(", {last}u)") } else { format!(", 0, {last})") });
        Ok(())
    }

    fn charge_expr(&mut self, e: &Expr) -> R {
        use Builtin::*;
        let cells = e.ty.cells().max(1) as u64;
        let work = match &e.kind {
            ExprKind::Builtin(MatrixCompMult | OuterProduct | Transpose | Determinant | Inverse, args) => {
                // In particular, determinant returns a scalar for a whole matrix.
                let width = args.iter().map(|a| a.ty.cells() as u64).max().unwrap_or(1);
                cells.max(width).saturating_mul(50)
            }
            ExprKind::Binary(BinOp::Mul, a, b) | ExprKind::Assign(Some(BinOp::Mul), a, b)
                if a.ty.is_matrix() || b.ty.is_matrix() => cells.saturating_mul(8),
            _ => cells,
        };
        self.cost.add(Expansion { calls: 0, work })
    }

    fn expr(&mut self, e: &Expr, out: &mut String) -> R {
        self.charge_expr(e)?;
        if out.len() > MAX_TEXT {
            return Err(too_long());
        }
        if matches!(e.kind, ExprKind::Var(_) | ExprKind::Field(..)) && root(e).is_some_and(|v| self.flattened.contains(&v)) {
            if e.ty.is_struct() {
                return Err("a structure holding samplers is used as a value".into());
            }
            let path = self.leaf_path(e)?;
            out.push_str(self.names.leaves.get(&path).ok_or("a uniform leaf is missing")?);
            return Ok(());
        }
        match &e.kind {
            ExprKind::Lit(c) => return self.literal(&e.ty, c, out),
            ExprKind::Var(v) => {
                let n = self.var_name(*v)?;
                out.push_str(&n);
            }
            ExprKind::Index(b, i) => {
                let literal = i.constant;
                if !literal && b.ty.contains_sampler() {
                    return Err("a sampler array indexed by a loop variable is used outside a texture lookup".into());
                }
                if !literal && matches!(b.kind, ExprKind::Var(v) if self.m.vars[v].block.is_some() && b.ty.is_array()) {
                    return Err("an array of uniform blocks is indexed with a variable".into());
                }
                match &b.kind {
                    // Indexing a swizzle selects one of its components.
                    ExprKind::Swizzle(inner, comps) if !literal && !inner.ty.is_scalar() => {
                        self.expr(inner, out)?;
                        let n = comps.len();
                        let picked = comps.iter().map(|c| c.to_string()).collect::<Vec<_>>().join(", ");
                        out.push_str(&format!("[ivec{n}({picked})["));
                        self.index(i, n as u32, out)?;
                        out.push_str("]]");
                    }
                    _ => {
                        self.expr(b, out)?;
                        out.push('[');
                        self.index(i, index_length(&b.ty), out)?;
                        out.push(']');
                    }
                }
            }
            ExprKind::Field(b, f) => {
                if matches!(b.kind, ExprKind::Var(v) if self.m.vars[v].name == "gl_DepthRange" && self.m.vars[v].storage == Storage::Uniform) {
                    out.push_str(["gl_DepthRange.near", "gl_DepthRange.far", "gl_DepthRange.diff"][*f]);
                } else if let Some((member, anonymous)) = self.block_member(b, *f) {
                    if !anonymous {
                        self.expr(b, out)?;
                        out.push('.');
                    }
                    out.push_str(&member);
                } else {
                    self.expr(b, out)?;
                    out.push_str(&format!(".m{f}"));
                }
            }
            ExprKind::Swizzle(b, comps) => {
                if b.ty.is_scalar() {
                    // Our front end lets a scalar be swizzled; the language does not.
                    if comps.len() == 1 {
                        return self.expr(b, out);
                    }
                    out.push_str(&format!("{}(", e.ty.name()));
                    self.expr(b, out)?;
                    out.push(')');
                } else {
                    self.expr(b, out)?;
                    out.push('.');
                    out.extend(comps.iter().map(|c| ['x', 'y', 'z', 'w'][*c as usize]));
                }
            }
            ExprKind::Unary(op, a) => {
                out.push_str(match op {
                    UnOp::Neg => "(-",
                    UnOp::Not => "(!",
                    UnOp::BitNot => "(~",
                });
                self.expr(a, out)?;
                out.push(')');
            }
            ExprKind::Binary(..) | ExprKind::Logical(..) | ExprKind::Comma(..) => return self.binary(e, out),
            ExprKind::Ternary(c, a, b) => {
                if e.ty.contains_array() {
                    return Err("the ternary operator is applied to arrays".into());
                }
                out.push('(');
                self.expr(c, out)?;
                out.push_str(" ? ");
                self.expr(a, out)?;
                out.push_str(" : ");
                self.expr(b, out)?;
                out.push(')');
            }
            ExprKind::Assign(op, a, b) => {
                let op = match op {
                    None => "=",
                    Some(BinOp::Add) => "+=",
                    Some(BinOp::Sub) => "-=",
                    Some(BinOp::Mul) => "*=",
                    Some(BinOp::Div) => "/=",
                    Some(BinOp::Mod) => "%=",
                    Some(BinOp::Shl) => "<<=",
                    Some(BinOp::Shr) => ">>=",
                    Some(BinOp::And) => "&=",
                    Some(BinOp::Or) => "|=",
                    Some(BinOp::Xor) => "^=",
                    _ => return Err("no such assignment".into()),
                };
                out.push('(');
                self.expr(a, out)?;
                out.push_str(&format!(" {op} "));
                self.expr(b, out)?;
                out.push(')');
            }
            ExprKind::IncDec(before, up, t) => {
                let op = if *up { "++" } else { "--" };
                out.push('(');
                if *before {
                    out.push_str(op);
                }
                self.expr(t, out)?;
                if !*before {
                    out.push_str(op);
                }
                out.push(')');
            }
            ExprKind::Construct(args) => {
                let name = self.type_name(&e.ty)?;
                out.push_str(&name);
                out.push('(');
                self.list(args, out)?;
                out.push(')');
            }
            ExprKind::Call(f, args) => {
                self.cost.add(self.costs[*f])?;
                out.push_str(&self.funcs[*f]);
                out.push('(');
                for (i, a) in args.iter().enumerate() {
                    if i != 0 {
                        out.push_str(", ");
                    }
                    if a.ty.is_sampler() {
                        self.sampler_argument(a, out)?;
                    } else {
                        self.expr(a, out)?;
                    }
                }
                out.push(')');
            }
            ExprKind::Builtin(b, args) => return self.builtin(*b, args, out),
        }
        Ok(())
    }

    /// The precision a sampler expression was declared with.
    fn sampler_precision(&self, e: &Expr) -> Option<Precision> {
        root(e).and_then(|v| self.m.vars[v].precision)
    }

    /// Keep a clock-sized argument out of the driver's trigonometric
    /// range reduction. Passing it by value also evaluates it exactly once.
    fn angle_helper(&mut self, width: u8) -> R<Helper> {
        let key = format!("angle {width}");
        if let Some(h) = self.helper_names.get(&key) {
            return Ok(h.clone());
        }
        let name = self.names.fresh("h");
        // Allow for the scalar arithmetic below and one call per lane in
        // a vector wrapper. These are counts per use of the helper.
        let mut cost = Expansion::call(if width == 1 { 32 } else { 3 * u64::from(width) });
        if width == 1 {
            // 2 pi in three parts. The first two (201/32 and 127/65536) times
            // the turn count are exact in float up to 2^19 radians, where the
            // argument itself moves in steps of 1/32. Past that the result
            // loses precision with the argument: a full reduction there made one
            // phone driver take half as long again to compile.
            self.helpers.push_str(&format!(r#"highp float {name}(highp float x) {{
    if (abs(x) < 1024.0) {{ return x; }}
    highp float k = floor(x * 0.15915494309189535 + 0.5);
    return ((x - k * 6.28125) - k * 0.0019378662109375) + k * 0.00000255903135127;
}}
"#));
        } else {
            let one = self.angle_helper(1)?;
            cost.add(one.cost.repeated(u64::from(width)))?;
            let one = one.name;
            let lanes = "xyzw".chars().take(width as usize).map(|c| format!("{one}(x.{c})")).collect::<Vec<_>>();
            self.helpers.push_str(&format!("highp vec{width} {name}(highp vec{width} x) {{ return vec{width}({}); }}\n", lanes.join(", ")));
        }
        let helper = Helper { name, cost };
        self.helper_names.insert(key, helper.clone());
        Ok(helper)
    }

    fn builtin(&mut self, b: Builtin, args: &[Expr], out: &mut String) -> R {
        use Builtin as B;
        let name = match b {
            B::Texture(t) => return self.texture(t, args, out),
            B::TextureSize | B::TexelFetch | B::TexelFetchOffset => return self.fetch(b, args, out),
            B::Radians => "radians",
            B::Degrees => "degrees",
            B::Sin => "sin",
            B::Cos => "cos",
            B::Tan => "tan",
            B::Asin => "asin",
            B::Acos => "acos",
            B::Atan | B::Atan2 => "atan",
            B::Sinh => "sinh",
            B::Cosh => "cosh",
            B::Tanh => "tanh",
            B::Asinh => "asinh",
            B::Acosh => "acosh",
            B::Atanh => "atanh",
            B::Pow => "pow",
            B::Exp => "exp",
            B::Log => "log",
            B::Exp2 => "exp2",
            B::Log2 => "log2",
            B::Sqrt => "sqrt",
            B::InverseSqrt => "inversesqrt",
            B::Abs => "abs",
            B::Sign => "sign",
            B::Floor => "floor",
            B::Trunc => "trunc",
            B::Round => "round",
            B::RoundEven => "roundEven",
            B::Ceil => "ceil",
            B::Fract => "fract",
            B::Mod => "mod",
            B::Modf => "modf",
            B::Min => "min",
            B::Max => "max",
            B::Clamp => "clamp",
            B::Mix | B::MixBool => "mix",
            B::Step => "step",
            B::Smoothstep => "smoothstep",
            B::IsNan => "isnan",
            B::IsInf => "isinf",
            B::FloatBitsToInt => "floatBitsToInt",
            B::FloatBitsToUint => "floatBitsToUint",
            B::IntBitsToFloat => "intBitsToFloat",
            B::UintBitsToFloat => "uintBitsToFloat",
            B::PackSnorm2x16 => "packSnorm2x16",
            B::UnpackSnorm2x16 => "unpackSnorm2x16",
            B::PackUnorm2x16 => "packUnorm2x16",
            B::UnpackUnorm2x16 => "unpackUnorm2x16",
            B::PackHalf2x16 => "packHalf2x16",
            B::UnpackHalf2x16 => "unpackHalf2x16",
            B::Length => "length",
            B::Distance => "distance",
            B::Dot => "dot",
            B::Cross => "cross",
            B::Normalize => "normalize",
            B::FaceForward => "faceforward",
            B::Reflect => "reflect",
            B::Refract => "refract",
            B::MatrixCompMult => "matrixCompMult",
            B::OuterProduct => "outerProduct",
            B::Transpose => "transpose",
            B::Determinant => "determinant",
            B::Inverse => "inverse",
            B::LessThan => "lessThan",
            B::LessThanEqual => "lessThanEqual",
            B::GreaterThan => "greaterThan",
            B::GreaterThanEqual => "greaterThanEqual",
            B::Equal => "equal",
            B::NotEqual => "notEqual",
            B::Any => "any",
            B::All => "all",
            B::Not => "not",
            B::Dfdx => "dFdx",
            B::Dfdy => "dFdy",
            B::Fwidth => "fwidth",
        };
        out.push_str(name);
        out.push('(');
        if matches!(b, B::Sin | B::Cos | B::Tan) {
            let arg = args.first().ok_or("missing angle")?;
            let helper = self.angle_helper(arg.ty.rows())?;
            self.cost.add(helper.cost)?;
            out.push_str(&helper.name);
            out.push('(');
            self.expr(arg, out)?;
            out.push(')');
        } else {
            self.list(args, out)?;
        }
        out.push(')');
        Ok(())
    }

    /// Relative level, as in Context::sample. The driver receives a level
    /// after bias, clamps and rounding. Positive values that select level
    /// zero must still use the minification filter, hence 0.25 for a nearest
    /// level and 1.0 when the base is the only level that can be used.
    fn lod_helper(&mut self) -> Helper {
        if let Some(h) = self.helper_names.get("mipmap level") {
            return h.clone();
        }
        let name = self.names.fresh("h");
        self.helpers.push_str(&format!(r#"highp float {name}(highp float lod, highp vec4 state) {{
    highp float l = min(max(lod, state.y), state.z);
    if (l <= 0.0) {{ return 0.0; }}
    if (state.w == 0.0 || state.x == 0.0) {{ return 1.0; }}
    if (state.w == 1.0) {{ l = max(0.25, ceil(l + 0.5) - 1.0); }}
    return min(l, state.x);
}}
"#));
        let helper = Helper { name, cost: Expansion::call(40) };
        self.helper_names.insert("mipmap level".into(), helper.clone());
        helper
    }

    /// The sampler is opaque but its other arguments are values and evaluated
    /// once. A lookup with an implicit level gets a function of its own: our
    /// interpreter takes derivatives by the place of the lookup in the text.
    fn texture(&mut self, t: Tex, args: &[Expr], out: &mut String) -> R {
        let [sampler, coord, ..] = args else { return Err("missing texture arguments".into()) };
        let offset = t.offset_argument();
        let mut literal = String::new();
        if let Some(index) = offset {
            let a = args.get(index).ok_or("missing texture offset")?;
            let v = super::fold(&self.m.vars, a).ok_or("a texture offset is not constant")?;
            self.value(&a.ty, &v, &mut literal)?;
        }
        let implicit = !self.c.vertex && !t.lod && !t.grad;
        let key = format!("sample {t:?} {:?} {} {} {literal}", self.sampler_precision(sampler), sampler.ty, coord.ty);
        let helper = match self.helper_names.get(&key) {
            Some(h) if !implicit => h.clone(),
            _ => {
                let name = self.lookup_helper(t, sampler, coord, &literal)?;
                if !implicit {
                    self.helper_names.insert(key, name.clone());
                }
                name
            }
        };
        // A sampler array indexed by a loop variable (ESSL 1.00 only).
        if let ExprKind::Index(array, i) = &sampler.kind {
            if !i.constant {
                return self.picked(&helper, array, i, &args[1..], out);
            }
        }
        self.cost.add(helper.cost)?;
        out.push_str(&helper.name);
        out.push('(');
        self.sampler_argument(sampler, out)?;
        for (k, a) in args.iter().enumerate().skip(1) {
            if Some(k) != offset {
                out.push_str(", ");
                self.expr(a, out)?;
            }
        }
        out.push(')');
        Ok(())
    }

    fn lookup_helper(&mut self, t: Tex, sampler: &Expr, coord: &Expr, offset: &str) -> R<Helper> {
        let Base::Sampler { dim, result, shadow } = sampler.ty.base else { return Err("not a sampler".into()) };
        let precision = prefix(self.sampler_precision(sampler));
        let ty = sampler.ty.name();
        let ret = if shadow { Type::float() } else { Type::vector(result, 4) }.name();
        let name = self.names.fresh("h");
        let mut params = format!("{precision}{ty} s, highp vec4 state, highp {} p", coord.ty);
        if t.lod {
            params.push_str(", highp float requested");
        }
        if t.grad {
            let n = if matches!(dim, SamplerDim::Cube | SamplerDim::D3) { 3 } else { 2 };
            params.push_str(&format!(", highp vec{n} dx, highp vec{n} dy"));
        }
        if t.bias {
            params.push_str(", highp float bias");
        }

        // The driver chooses the level where the page leaves it to GL, and
        // filters with anisotropy where asked: the sampler object holds the
        // clamps, and a missing texture is a black one with a single level.
        if !self.c.vertex && !t.lod && !t.grad {
            let proj = if t.proj { "Proj" } else { "" };
            let (suffix, offset) = if t.offset { ("Offset", format!(", {offset}")) } else { ("", String::new()) };
            let bias = if t.bias { ", bias" } else { "" };
            self.helpers.push_str(&format!("{precision}{ret} {name}({params}) {{\nreturn texture{proj}{suffix}(s, p{offset}{bias});\n}}\n"));
            if self.helpers.len() > MAX_TEXT {
                return Err(too_long());
            }
            return Ok(Helper { name, cost: Expansion::call(16) });
        }

        let select = self.lod_helper();
        let mut cost = Expansion::call(32);
        cost.add(select.cost)?;
        let select = select.name;
        let black = if shadow { "0.0".to_string() } else { format!("{ret}(0, 0, 0, 1)") };
        let mut body = format!("if (state.x < 0.0) {{ return {black}; }}\n");
        let coord = if t.proj {
            let (n, components) = if shadow || dim == SamplerDim::D3 { (3, "xyz") } else { (2, "xy") };
            let divisor = if coord.ty.rows() == 3 { "z" } else { "w" };
            body.push_str(&format!("highp vec{n} q = p.{components} / p.{divisor};\n"));
            "q"
        } else {
            "p"
        };

        // Array layers, shadow references and the third direction component
        // of a cube do not enter the software rasteriser's footprint.
        let level = if t.lod {
            "requested"
        } else if !t.grad {
            "0.0"
        } else {
            cost.add(Expansion { calls: 0, work: 48 })?;
            let (n, fields) = if dim == SamplerDim::D3 { (3, "xyz") } else { (2, "xy") };
            body.push_str(&format!("highp vec{n} extent = vec{n}(textureSize(s, 0).{fields});\n"));
            body.push_str(&format!("highp float rho = max(length(dx.{fields} * extent), length(dy.{fields} * extent));\n"));
            body.push_str("highp float level = rho > 0.0 && !isinf(rho) ? log2(rho) : 0.0;\n");
            "level"
        };
        body.push_str(&format!("highp float l = {select}({level}, state);\n"));
        let suffix = if t.offset { "Offset" } else { "" };
        let offset = if t.offset { format!(", {offset}") } else { String::new() };
        if shadow && matches!(dim, SamplerDim::Cube | SamplerDim::D2Array) {
            cost.add(Expansion { calls: 0, work: 64 })?;
            // ES 3.00 has no textureLod for these two shadow types. Give
            // textureGrad a footprint of exactly 2^l texels. For the cube,
            // normalise the major axis to 1/2 and differentiate a minor axis
            // to cancel the face projection's 1/(2 * major) scale.
            body.push_str("highp float stepSize = exp2(l) / float(textureSize(s, 0).x);\n");
            if dim == SamplerDim::Cube {
                body.push_str("highp vec3 a = abs(p.xyz);\nhighp float major = max(max(a.x, a.y), a.z);\n");
                body.push_str("highp vec4 v = vec4(major > 0.0 ? (p.xyz / major) * 0.5 : p.xyz, p.w);\n");
                body.push_str("highp vec3 g = a.x == major ? vec3(0.0, stepSize, 0.0) : vec3(stepSize, 0.0, 0.0);\n");
                body.push_str("return textureGrad(s, v, g, vec3(0.0));\n");
            } else {
                body.push_str(&format!("return textureGrad{suffix}(s, p, vec2(stepSize, 0.0), vec2(0.0){offset});\n"));
            }
        } else {
            body.push_str(&format!("return textureLod{suffix}(s, {coord}, l{offset});\n"));
        }
        self.helpers.push_str(&format!("{precision}{ret} {name}({params}) {{\n{body}}}\n"));
        if self.helpers.len() > MAX_TEXT {
            return Err(too_long());
        }
        Ok(Helper { name, cost })
    }

    fn picked(&mut self, lookup: &Helper, array: &Expr, i: &Expr, rest: &[Expr], out: &mut String) -> R {
        if !matches!(root(array), Some(v) if self.m.vars[v].storage == Storage::Uniform) {
            return Err("a sampler array parameter is indexed by a loop variable".into());
        }
        let mut text = String::new();
        self.expr(array, &mut text)?;
        let length = array.ty.array.unwrap_or(1);
        let name = &lookup.name;
        let types: Vec<String> = rest.iter().map(|a| a.ty.name()).collect();
        let key = format!("{name} {text} {}", types.join(" "));
        let helper = match self.helper_names.get(&key) {
            Some(h) => h.clone(),
            None => {
                // All branches may be inlined even though only one runs.
                let mut cost = Expansion::call(8 * u64::from(length));
                cost.add(lookup.cost.repeated(u64::from(length)))?;
                let helper = self.names.fresh("h");
                let params: String = types.iter().enumerate().map(|(k, t)| format!(", highp {t} q{k}")).collect();
                let passed: String = (0..rest.len()).map(|k| format!(", q{k}")).collect();
                let state = sampler_state(&text);
                let mut body = String::new();
                for k in 1..length {
                    body.push_str(&format!("if (q == {k}) {{ return {name}({text}[{k}], {state}[{k}]{passed}); }}\n"));
                }
                body.push_str(&format!("return {name}({text}[0], {state}[0]{passed});\n"));
                let p = prefix(self.sampler_precision(array));
                self.helpers.push_str(&format!("{p}vec4 {helper}(highp int q{params}) {{\n{body}}}\n"));
                if self.helpers.len() > MAX_TEXT {
                    return Err(too_long());
                }
                let helper = Helper { name: helper, cost };
                self.helper_names.insert(key, helper.clone());
                helper
            }
        };
        self.cost.add(helper.cost)?;
        out.push_str(&helper.name);
        out.push('(');
        self.index(i, length, out)?;
        for a in rest {
            out.push_str(", ");
            self.expr(a, out)?;
        }
        out.push(')');
        Ok(())
    }

    /// texelFetch and textureSize, which read zero out of range.
    fn fetch(&mut self, b: Builtin, args: &[Expr], out: &mut String) -> R {
        let sampler = &args[0];
        let Base::Sampler { dim, result, .. } = sampler.ty.base else { return Err("not a sampler".into()) };
        let size = b == Builtin::TextureSize;
        let precision = prefix(self.sampler_precision(sampler));
        let kind = sampler.ty.name();
        let key = format!("{size} {precision}{kind}");
        let helper = match self.helper_names.get(&key) {
            Some(h) => h.clone(),
            None => {
                let helper = self.names.fresh("h");
                let flat = matches!(dim, SamplerDim::D2 | SamplerDim::Cube);
                let n = if flat { 2 } else { 3 };
                let ret = if size { Type::vector(Scalar::Int, n) } else { Type::vector(result, 4) };
                let zero = self.zero(&ret)?;
                let ret = if size { format!("highp {}", ret.name()) } else { format!("{precision}{}", ret.name()) };
                let params = if size { String::new() } else { format!("highp ivec{n} p, ") };
                let mut body = format!("if (l < 0 || l > int(state.x)) {{ return {zero}; }}\n");
                if size {
                    body.push_str("return textureSize(s, l);\n");
                } else {
                    let c = if n == 2 { "xy" } else { "xyz" };
                    body.push_str(&format!("highp ivec{n} z = textureSize(s, l);\n"));
                    let below: Vec<String> = c.chars().map(|c| format!("p.{c} < 0 || p.{c} >= z.{c}")).collect();
                    body.push_str(&format!("if ({}) {{ return {zero}; }}\nreturn texelFetch(s, p, l);\n", below.join(" || ")));
                }
                self.helpers.push_str(&format!("{ret} {helper}({precision}{kind} s, highp vec4 state, {params}highp int l) {{\n{body}}}\n"));
                let helper = Helper { name: helper, cost: Expansion::call(if size { 16 } else { 48 }) };
                self.helper_names.insert(key, helper.clone());
                helper
            }
        };
        self.cost.add(helper.cost)?;
        out.push_str(&helper.name);
        out.push('(');
        self.sampler_argument(sampler, out)?;
        out.push_str(", ");
        match b {
            Builtin::TextureSize => self.expr(&args[1], out)?,
            _ => {
                self.expr(&args[1], out)?;
                if b == Builtin::TexelFetchOffset {
                    let v = super::fold(&self.m.vars, &args[3]).ok_or("a texture offset is not constant")?;
                    let mut offset = String::new();
                    self.value(&args[3].ty, &v, &mut offset)?;
                    // A 2D array's offset has no layer.
                    if args[3].ty.cells() < args[1].ty.cells() {
                        offset = format!("ivec3({offset}, 0)");
                    }
                    out.push_str(&format!(" + {offset}"));
                }
                out.push_str(", ");
                self.expr(&args[2], out)?;
            }
        }
        out.push(')');
        Ok(())
    }

    // ------------------------------------------------------------ statements
    fn folded_away(&self, v: VarId) -> bool {
        let var = &self.m.vars[v];
        var.storage == Storage::Const && var.constant.is_some()
    }

    /// `T name = value` for a local declaration, without the semicolon.
    fn local(&mut self, v: VarId, init: &Option<Expr>, high: bool, out: &mut String) -> R {
        let var = &self.m.vars[v];
        self.cost.cells(&var.ty)?;
        let name = self.var_name(v)?;
        let precision = if high { Some(Precision::High) } else { var.precision };
        out.push_str(&self.declaration(&var.ty, precision, &name)?);
        out.push_str(" = ");
        match init {
            Some(e) => self.expr(e, out)?,
            None => out.push_str(&self.zero(&var.ty)?),
        }
        Ok(())
    }

    fn braced(&mut self, s: &Stmt, counter: bool, out: &mut String) -> R {
        out.push_str("{\n");
        if counter {
            self.counted = true;
            out.push_str(&format!("if (lc >= {}) {{ break; }}\nlc += 1;\n", self.limit));
        }
        match s {
            Stmt::Block(b) => self.statements(b, out)?,
            s => self.stmt(s, out)?,
        }
        out.push_str("}\n");
        Ok(())
    }

    fn statements(&mut self, b: &[Stmt], out: &mut String) -> R {
        b.iter().try_for_each(|s| self.stmt(s, out))
    }

    /// Writes a loop condition; a declared one is assigned where it is tested,
    /// its variable having been declared before the loop.
    fn condition(&mut self, c: &Stmt, out: &mut String) -> R {
        match c {
            Stmt::Expr(e) => self.expr(e, out),
            Stmt::CondDecl(v, e) => {
                let name = self.var_name(*v)?;
                out.push_str(&format!("({name} = "));
                self.expr(e, out)?;
                out.push(')');
                Ok(())
            }
            _ => Err("no such loop condition".into()),
        }
    }

    fn condition_declaration(&mut self, c: &Stmt, out: &mut String) -> R<bool> {
        let Stmt::CondDecl(v, _) = c else { return Ok(false) };
        let name = self.var_name(*v)?;
        out.push_str(&format!("{{\nbool {name} = false;\n"));
        Ok(true)
    }

    fn stmt(&mut self, s: &Stmt, out: &mut String) -> R {
        self.cost.add(Expansion { calls: 0, work: 1 })?;
        if out.len() > MAX_TEXT {
            return Err(too_long());
        }
        match s {
            Stmt::Expr(e) => {
                self.expr(e, out)?;
                out.push_str(";\n");
            }
            Stmt::Decl(v, _) if self.folded_away(*v) => {}
            Stmt::Decl(v, None) if Self::long_array(&self.m.vars[*v].ty) => {
                let var = &self.m.vars[*v];
                let name = self.var_name(*v)?;
                out.push_str(&self.declaration(&var.ty, var.precision, &name)?);
                out.push_str(";\n");
                self.clear(&var.ty, &name, out)?;
            }
            Stmt::Decl(v, init) => {
                self.local(*v, init, false, out)?;
                out.push_str(";\n");
            }
            // Several declarators of one declaration are a block that opens no
            // scope; names are unique, so braces are never needed for them.
            Stmt::Block(b) if b.iter().all(|s| matches!(s, Stmt::Decl(..))) => self.statements(b, out)?,
            Stmt::Block(b) => {
                out.push_str("{\n");
                self.statements(b, out)?;
                out.push_str("}\n");
            }
            Stmt::If(..) => {
                let mut at = s;
                loop {
                    let Stmt::If(c, yes, no) = at else { break };
                    out.push_str("if (");
                    self.expr(c, out)?;
                    out.push_str(") ");
                    self.braced(yes, false, out)?;
                    match no.as_deref() {
                        Some(next @ Stmt::If(..)) => {
                            out.push_str("else ");
                            at = next;
                        }
                        Some(other) => {
                            out.push_str("else ");
                            self.braced(other, false, out)?;
                            break;
                        }
                        None => break,
                    }
                }
            }
            Stmt::For(init, cond, step, body) => {
                let outer = self.trips;
                let count = self.trip_count(init, cond, step, body);
                let inner = self.nest(outer, count);
                // A declaration of several variables cannot stay in the header.
                let mut open = 0;
                if let Some(Stmt::Block(b)) = init.as_deref() {
                    out.push_str("{\n");
                    open += 1;
                    self.statements(b, out)?;
                }
                if let Some(c) = cond {
                    open += self.condition_declaration(c, out)? as u32;
                }
                out.push_str("for (");
                match init.as_deref() {
                    Some(Stmt::Decl(v, i)) if !self.folded_away(*v) => self.local(*v, i, inner.is_some(), out)?,
                    Some(Stmt::Expr(e)) => self.expr(e, out)?,
                    _ => {}
                }
                out.push_str("; ");
                self.trips = inner.unwrap_or(u64::MAX);
                // Plain loops can be unrolled. The initializer runs once and
                // the test runs once more than the step and body. A guarded
                // loop still contributes one copy of all its code.
                let times = if inner.is_some() { count.unwrap_or(1).max(1) } else { 1 };
                let mut outside = std::mem::take(&mut self.cost);
                if let Some(c) = cond {
                    self.condition(c, out)?;
                }
                let tests = times + u64::from(inner.is_some());
                outside.add(std::mem::take(&mut self.cost).repeated(tests))?;
                out.push_str("; ");
                if let Some(e) = step {
                    self.expr(e, out)?;
                }
                out.push_str(") ");
                self.braced(body, inner.is_none(), out)?;
                outside.add(self.cost.repeated(times))?;
                self.cost = outside;
                self.trips = outer;
                (0..open).for_each(|_| out.push_str("}\n"));
            }
            Stmt::While(cond, body) => {
                let outer = std::mem::replace(&mut self.trips, u64::MAX);
                let open = self.condition_declaration(cond, out)?;
                out.push_str("while (");
                self.condition(cond, out)?;
                out.push_str(") ");
                self.braced(body, true, out)?;
                if open {
                    out.push_str("}\n");
                }
                self.trips = outer;
            }
            Stmt::DoWhile(body, cond) => {
                let outer = std::mem::replace(&mut self.trips, u64::MAX);
                out.push_str("do ");
                self.braced(body, true, out)?;
                out.push_str("while (");
                self.expr(cond, out)?;
                out.push_str(");\n");
                self.trips = outer;
            }
            Stmt::Switch(sel, cases) => self.switch(sel, cases, out)?,
            Stmt::Break => out.push_str("break;\n"),
            Stmt::Continue => out.push_str("continue;\n"),
            Stmt::Discard => out.push_str("discard;\n"),
            Stmt::Return(None) => out.push_str("return;\n"),
            Stmt::Return(Some(e)) => {
                out.push_str("return ");
                self.expr(e, out)?;
                out.push_str(";\n");
            }
            Stmt::CondDecl(..) => return Err("a declared condition outside a loop".into()),
        }
        Ok(())
    }

    fn switch(&mut self, sel: &Expr, cases: &[(Option<i64>, Vec<Stmt>)], out: &mut String) -> R {
        // A case may jump past a declaration, so declarations made directly in
        // the cases move before the switch and start at zero there.
        let mut direct = Vec::new();
        let mut stack: Vec<&Stmt> = cases.iter().flat_map(|(_, b)| b).collect();
        stack.reverse();
        while let Some(s) = stack.pop() {
            match s {
                Stmt::Decl(v, _) if !self.folded_away(*v) => direct.push(*v),
                Stmt::Block(b) if b.iter().all(|s| matches!(s, Stmt::Decl(..))) => stack.extend(b.iter().rev()),
                _ => {}
            }
        }
        out.push_str("{\n");
        for v in &direct {
            let var = &self.m.vars[*v];
            let name = self.var_name(*v)?;
            out.push_str(&self.declaration(&var.ty, var.precision, &name)?);
            out.push_str(";\n");
            self.clear(&var.ty, &name, out)?;
        }
        out.push_str("switch (");
        self.expr(sel, out)?;
        out.push_str(") {\n");
        for (label, body) in cases {
            match label {
                Some(v) if sel.ty == Type::uint() => out.push_str(&format!("case {}u:\n", *v as u32)),
                Some(v) => out.push_str(&format!("case {}:\n", scalar(Scalar::Int, *v as u32))),
                None => out.push_str("default:\n"),
            }
            for s in body {
                self.in_case(s, out)?;
            }
        }
        // A label needs a statement, and moving declarations may leave none.
        out.push_str("break;\n}\n}\n");
        Ok(())
    }

    /// A statement directly in a case: declarations are assignments there.
    fn in_case(&mut self, s: &Stmt, out: &mut String) -> R {
        match s {
            Stmt::Decl(v, Some(e)) if !self.folded_away(*v) => {
                let name = self.var_name(*v)?;
                out.push_str(&format!("{name} = "));
                self.expr(e, out)?;
                out.push_str(";\n");
                Ok(())
            }
            Stmt::Decl(..) => Ok(()),
            Stmt::Block(b) if b.iter().all(|s| matches!(s, Stmt::Decl(..))) => b.iter().try_for_each(|s| self.in_case(s, out)),
            s => self.stmt(s, out),
        }
    }

    // ----------------------------------------------------------------- stage
    /// The fresh leaf names of a uniform, in the order `program::link` lists them.
    fn uniform_leaves(&mut self, page: &str, text: &str, t: &Type) -> R {
        let mut stack = vec![(page.to_string(), text.to_string(), t.clone())];
        while let Some((page, text, t)) = stack.pop() {
            if stack.len() + self.names.leaves.len() > 1 << 14 {
                return Err("too many uniforms".into());
            }
            match (&t.base, t.array) {
                (Base::Struct(_), Some(n)) => {
                    stack.extend((0..n).map(|i| (format!("{page}[{i}]"), format!("{text}[{i}]"), t.element())));
                }
                (Base::Struct(s), None) => {
                    stack.extend(s.fields.iter().enumerate().map(|(i, (f, ft))| (format!("{page}.{f}"), format!("{text}.m{i}"), ft.clone())));
                }
                _ => {
                    self.names.leaves.insert(page, text);
                }
            }
        }
        Ok(())
    }

    /// Declares every leaf of a uniform structure holding samplers by itself.
    fn flat_uniform(&mut self, page: &str, t: &Type, precision: Option<Precision>, out: &mut String) -> R {
        if t.cells() > 1 << 12 {
            return Err("a uniform structure holding samplers is too large".into());
        }
        match (&t.base, t.array) {
            (Base::Struct(_), Some(n)) => {
                for i in 0..n {
                    self.flat_uniform(&format!("{page}[{i}]"), &t.element(), precision, out)?;
                }
            }
            (Base::Struct(s), None) => {
                for (f, ft) in &s.fields {
                    self.flat_uniform(&format!("{page}.{f}"), ft, precision, out)?;
                }
            }
            _ => {
                let name = match self.names.leaves.get(page) {
                    Some(n) => n.clone(),
                    None => {
                        let n = self.names.fresh("u");
                        self.names.leaves.insert(page.to_string(), n.clone());
                        n
                    }
                };
                out.push_str(&format!("uniform {};\n", self.declaration(t, None, &name)?));
                if t.is_sampler() {
                    out.push_str(&format!("uniform {};\n", state_declaration(t, &name)));
                }
            }
        }
        if out.len() > MAX_TEXT {
            return Err(too_long());
        }
        Ok(())
    }

    fn uniforms(&mut self, out: &mut String) -> R {
        let m = self.m;
        for &id in &m.interface {
            let var = &m.vars[id];
            if var.storage != Storage::Uniform || !self.used[id] {
                continue;
            }
            if let Some(b) = var.block {
                self.block(b, out)?;
            } else if var.ty.contains_sampler() && var.ty.is_struct() {
                self.flattened.insert(id);
                self.flat_uniform(&var.name, &var.ty, var.precision, out)?;
            } else {
                let name = match self.names.uniforms.get(&var.name) {
                    Some(n) => n.clone(),
                    None => {
                        let n = self.names.fresh("u");
                        self.names.uniforms.insert(var.name.clone(), n.clone());
                        n
                    }
                };
                out.push_str(&format!("uniform {};\n", self.declaration(&var.ty, var.precision, &name)?));
                if var.ty.is_sampler() {
                    out.push_str(&format!("uniform {};\n", state_declaration(&var.ty, &name)));
                }
                self.uniform_leaves(&var.name, &name, &var.ty)?;
                self.vars[id] = Some(name);
            }
        }
        Ok(())
    }

    fn block(&mut self, index: usize, out: &mut String) -> R {
        let m = self.m;
        let block = &m.blocks[index];
        let ty = &m.vars[block.var].ty;
        let next = self.names.blocks.len() as u32;
        let n = *self.names.blocks.entry(block.name.clone()).or_insert(next);
        let Base::Struct(s) = &ty.base else { return Err("a uniform block without members".into()) };
        let mut members = String::new();
        for (k, (_, t)) in s.fields.iter().enumerate() {
            if block.row_major.get(k).copied().unwrap_or(false) {
                members.push_str("layout(row_major) ");
            }
            members.push_str(&format!("{};\n", self.declaration(t, None, &format!("b{n}m{k}"))?));
        }
        out.push_str(&format!("layout(std140) uniform b{n} {{\n{members}}}"));
        if block.instance.is_some() {
            let name = self.names.fresh("n");
            out.push_str(&format!(" {name}"));
            if let Some(len) = ty.array {
                out.push_str(&format!("[{len}]"));
            }
            self.vars[block.var] = Some(name);
        }
        out.push_str(";\n");
        Ok(())
    }

    fn write(mut self) -> R<(String, Expansion)> {
        let (e, m, c) = (self.e, self.m, self.c);
        let vertex = c.vertex;
        let mut decls = String::new();
        // Statements of the new main before and after the page's.
        let (mut before, mut after) = (String::new(), String::new());

        self.uniforms(&mut decls)?;

        // Interface variables. `m.interface` and `c.interface` run in step.
        for (k, &id) in m.interface.iter().enumerate() {
            let var = &m.vars[id];
            let info = &c.interface[k];
            match var.storage {
                Storage::VertexIn if self.used[id] => {
                    let a = e.attributes.iter().find(|a| a.name == var.name).ok_or("an attribute has no location")?;
                    let name = format!("a{}", a.location);
                    decls.push_str(&format!("layout(location = {}) in {};\n", a.location, self.declaration(&var.ty, var.precision, &name)?));
                    self.vars[id] = Some(name);
                }
                Storage::Varying if !vertex && self.used[id] => {
                    let i = e.varyings.iter().position(|v| v.fs == info.addr).ok_or("a fragment input has no source")?;
                    self.names.read_varyings.insert(i);
                    let name = format!("x{i}");
                    let flat = if var.flat { "flat " } else { "" };
                    let centroid = if var.centroid { "centroid " } else { "" };
                    decls.push_str(&format!("{flat}{centroid}in {};\n", self.declaration(&var.ty, var.precision, &name)?));
                    self.vars[id] = Some(name);
                }
                Storage::Varying if vertex => {
                    let read = e.varyings.iter().position(|v| v.vs == info.addr).filter(|i| self.names.read_varyings.contains(i));
                    let captured = e.feedback.iter().position(|v| v.name == var.name);
                    let name = match (read, captured) {
                        (Some(i), _) => format!("x{i}"),
                        (None, Some(k)) => format!("y{k}"),
                        // Read by nobody: an ordinary global, declared below.
                        (None, None) => continue,
                    };
                    if captured.is_some() {
                        self.names.feedback.insert(var.name.clone(), name.clone());
                    }
                    let invariant = if var.invariant { "invariant " } else { "" };
                    let flat = if var.flat { "flat " } else { "" };
                    let centroid = if var.centroid { "centroid " } else { "" };
                    decls.push_str(&format!("{invariant}{flat}{centroid}out {};\n", self.declaration(&var.ty, var.precision, &name)?));
                    self.clear(&var.ty, &name, &mut before)?;
                    self.vars[id] = Some(name);
                }
                _ => {}
            }
        }

        // Globals: the page's variables, the fragment outputs and the vertex
        // outputs nobody reads. Initializers run at the start of main.
        let initialized: HashSet<VarId> = m.globals.iter().filter_map(|s| match s {
            Stmt::Decl(v, Some(_)) => Some(*v),
            _ => None,
        }).collect();
        let mut globals = String::new();
        for (id, var) in m.vars.iter().enumerate() {
            let plain = var.global && var.storage == Storage::Plain && (self.used[id] || initialized.contains(&id));
            let output = var.storage == Storage::FragOut;
            let unread = vertex && var.storage == Storage::Varying && self.vars[id].is_none() && self.used[id];
            let color = var.storage == Storage::Builtin && matches!(var.name.as_str(), "gl_FragColor" | "gl_FragData") && self.used[id];
            if !(plain || output || unread || color) {
                continue;
            }
            let name = self.var_name(id)?;
            globals.push_str(&self.declaration(&var.ty, var.precision, &name)?);
            if Self::long_array(&var.ty) {
                globals.push_str(";\n");
                self.clear(&var.ty, &name, &mut before)?;
            } else {
                self.cost.cells(&var.ty)?;
                globals.push_str(&format!(" = {};\n", self.zero(&var.ty)?));
            }
            if globals.len() > MAX_TEXT {
                return Err(too_long());
            }
        }

        if vertex {
            before.push_str("gl_Position = vec4(0.0);\n");
            if let Some(p) = m.vars.iter().find(|v| v.name == "gl_Position" && v.invariant) {
                decls.push_str(&format!("invariant {};\n", p.name));
            }
            if m.vars.iter().any(|v| v.name == "gl_PointSize" && v.invariant) {
                decls.push_str("invariant gl_PointSize;\n");
            }
            for (k, v) in e.feedback.iter().enumerate() {
                if v.name == "gl_Position" {
                    self.names.feedback.insert(v.name.clone(), v.name.clone());
                } else if v.name == "gl_PointSize" {
                    // Captured as written, before the clamp below.
                    let name = format!("y{k}");
                    decls.push_str(&format!("out highp float {name};\n"));
                    after.push_str(&format!("{name} = {};\n", if e.point_size.is_some() { "gl_PointSize" } else { "0.0" }));
                    self.names.feedback.insert(v.name.clone(), name);
                }
            }
            if e.point_size.is_some() {
                before.push_str("gl_PointSize = 0.0;\n");
                after.push_str("gl_PointSize = clamp(gl_PointSize, 1.0, 64.0);\n");
            } else {
                before.push_str("gl_PointSize = 1.0;\n");
            }
        } else {
            if e.frag_depth.is_some() {
                before.push_str("gl_FragDepth = gl_FragCoord.z;\n");
            }
            self.outputs(&mut decls, &mut after)?;
        }

        // Functions.
        let order = self.reachable();
        for &f in &order {
            self.funcs[f] = self.names.fresh("f");
        }
        self.around[m.main] = 1;
        for s in &m.globals {
            self.measure(s, 1);
        }
        for &f in &order {
            let outer = self.around[f];
            for s in m.funcs[f].body.iter().flatten() {
                self.measure(s, outer);
            }
        }
        let prologue = std::mem::take(&mut self.cost);
        let (mut prototypes, mut bodies) = (String::new(), String::new());
        for &f in order.iter().rev() {
            let func = &m.funcs[f];
            self.cost = Expansion::call(func.ret.cells().max(1) as u64);
            let mut params = Vec::new();
            let mut start = String::new();
            for (v, dir) in &func.params {
                let var = &m.vars[*v];
                self.cost.cells(&var.ty)?;
                let name = self.var_name(*v)?;
                let how = match (var.storage, dir) {
                    (Storage::Const, _) => "const in",
                    (_, ParamDir::In) => "in",
                    (_, ParamDir::Out) => "out",
                    (_, ParamDir::InOut) => "inout",
                };
                params.push(format!("{how} {}", self.declaration(&var.ty, var.precision, &name)?));
                if var.ty.is_sampler() {
                    params.push(format!("in {}", state_declaration(&var.ty, &name)));
                }
                if *dir == ParamDir::Out {
                    self.clear(&var.ty, &name, &mut start)?;
                }
            }
            let ret = if func.ret.is_void() { "void".to_string() } else { format!("{}{}", qualifier(&func.ret, func.precision), self.type_name(&func.ret)?) };
            let head = format!("{ret} {}({})", self.funcs[f], params.join(", "));
            prototypes.push_str(&format!("{head};\n"));
            bodies.push_str(&format!("{head} {{\n{start}"));
            let body = func.body.as_deref().ok_or("a function has no body")?;
            self.trips = self.around[f];
            self.statements(body, &mut bodies)?;
            if !func.ret.is_void() && !matches!(body.last(), Some(Stmt::Return(_))) {
                let zero = self.zero(&func.ret)?;
                bodies.push_str(&format!("return {zero};\n"));
            }
            bodies.push_str("}\n");
            self.costs[f] = self.cost;
            if prototypes.len() + bodies.len() > MAX_TEXT {
                return Err(too_long());
            }
        }

        // The wrapper calls the page main once, after global initialization.
        self.cost = prologue;
        self.cost.add(self.costs[m.main])?;
        for s in &m.globals {
            if let Stmt::Decl(v, Some(init)) = s {
                if m.vars[*v].storage == Storage::Plain && m.vars[*v].global {
                    let name = self.var_name(*v)?;
                    before.push_str(&format!("{name} = "));
                    self.expr(init, &mut before)?;
                    before.push_str(";\n");
                }
            }
        }
        let counter = if self.counted { "highp int lc = 0;\n" } else { "" };
        let text = format!(
            "#version 300 es\nprecision highp float;\nprecision highp int;\n{}{decls}{}{globals}{counter}{prototypes}{}{bodies}void main() {{\n{before}{}();\n{after}}}\n",
            self.structs, self.constants, self.helpers, self.funcs[m.main]
        );
        if text.len() > MAX_TEXT {
            return Err(too_long());
        }
        Ok((text, self.cost))
    }

    /// Fragment outputs: the page writes globals, main copies them out, to the
    /// draw buffers linking chose.
    fn outputs(&mut self, decls: &mut String, after: &mut String) -> R {
        let (e, m, c) = (self.e, self.m, self.c);
        // (address, type of one output, text of the value)
        let mut sources: Vec<(u32, Type, String)> = Vec::new();
        for (k, &id) in m.interface.iter().enumerate() {
            let var = &m.vars[id];
            if var.storage != Storage::FragOut {
                continue;
            }
            let name = self.var_name(id)?;
            let element = var.ty.element();
            let addr = c.interface[k].addr;
            match var.ty.array {
                Some(n) => sources.extend((0..n.min(8)).map(|i| (addr + i * element.cells() as u32, element.clone(), format!("{name}[{i}]")))),
                None => sources.push((addr, element, name)),
            }
        }
        for (builtin, addr, ty, used) in &c.builtins {
            if !used || !matches!(builtin.as_str(), "gl_FragColor" | "gl_FragData") {
                continue;
            }
            let id = m.vars.iter().position(|v| v.name == *builtin).ok_or("a fragment output is missing")?;
            let name = self.var_name(id)?;
            match ty.array {
                Some(n) => sources.extend((0..n.min(8)).map(|i| (addr + i * 4, ty.element(), format!("{name}[{i}]")))),
                None => sources.push((*addr, ty.clone(), name)),
            }
        }
        let mut targets: BTreeMap<usize, u32> = e.extra_outputs.iter().copied().collect();
        if let Some((addr, _)) = e.color {
            targets.insert(0, addr);
        }
        for (location, addr) in targets {
            let (_, ty, value) = sources.iter().find(|s| s.0 == addr).ok_or("a fragment output has no source")?;
            decls.push_str(&format!("layout(location = {location}) out highp {} o{location};\n", ty.name()));
            after.push_str(&format!("o{location} = {value};\n"));
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "emit_tests.rs"]
mod tests;
