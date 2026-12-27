//! GLSL ES 1.00 / 3.00 compiler: preprocessing, parsing and type checking,
//! lowering to a register-free instruction list, and an interpreter.
//!
//! Every variable and temporary has a static cell address (GLSL has no
//! recursion), so an invocation is a straight run over one memory image.
pub(crate) mod ast;
pub(crate) mod builtins;
pub(crate) mod carried;
pub(crate) mod codegen;
pub(crate) mod emit;
pub(crate) mod exec;
pub(crate) mod front;
pub(crate) mod ir;
pub(crate) mod lex;
pub(crate) mod opt;
mod storage;
pub(crate) mod types;

use ast::{Storage, Var};
pub(crate) use exec::{Outcome, Textures};
use types::Type;

/// Implementation limits visible to shaders as gl_Max* constants.
#[derive(Clone, Debug)]
pub(crate) struct Limits {
    pub vertex_attribs: u32,
    pub vertex_uniform_vectors: u32,
    pub fragment_uniform_vectors: u32,
    pub varying_vectors: u32,
    pub vertex_texture_units: u32,
    pub texture_units: u32,
    pub combined_texture_units: u32,
    pub draw_buffers: u32,
    /// Longest identifier: 256 for WebGL 1 contexts, 1024 for WebGL 2.
    pub max_identifier: u32,
    /// Shader extensions the context has enabled with getExtension.
    pub extensions: Vec<String>,
    /// Apply the driver's input checks and keep the typed tree for emission.
    /// Both ends of a service connection set this, even for software replay.
    pub for_translation: bool,
}

/// Language extensions enabled by #extension directives.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Ext {
    pub derivatives: bool,
    pub texture_lod: bool,
    pub frag_depth: bool,
    pub draw_buffers: bool,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            vertex_attribs: 16,
            vertex_uniform_vectors: 256,
            fragment_uniform_vectors: 224,
            varying_vectors: 15,
            vertex_texture_units: crate::texture::MAX_TEXTURE_UNITS,
            texture_units: crate::texture::MAX_TEXTURE_UNITS,
            combined_texture_units: crate::texture::MAX_TEXTURE_UNITS,
            draw_buffers: 1,
            max_identifier: 1024,
            extensions: Vec::new(),
            for_translation: false,
        }
    }
}

/// A shader interface variable, as linking and reflection see it.
#[derive(Clone, Debug)]
pub(crate) struct Interface {
    pub name: String,
    pub ty: Type,
    pub storage: Storage,
    pub addr: u32,
    pub location: Option<u32>,
    pub precision: Option<ast::Precision>,
    pub flat: bool,
    pub invariant: bool,
    /// Whether the shader's code can reach a use of this variable.
    pub used: bool,
    /// Uniform block index, for block variables.
    pub block: Option<usize>,
}

/// A uniform block as linking sees it.
#[derive(Clone, Debug)]
pub(crate) struct BlockInfo {
    pub name: String,
    pub instance: Option<String>,
    pub ty: Type,
    pub addr: u32,
    pub row_major: Vec<bool>,
    pub used: bool,
}

/// A compiled shader stage.
#[derive(Clone, Debug)]
pub(crate) struct Compiled {
    pub version: u32,
    pub vertex: bool,
    pub program: ir::Program,
    pub interface: Vec<Interface>,
    /// Built-in variables by name (gl_Position, gl_FragCoord, …).
    pub blocks: Vec<BlockInfo>,
    /// Built-in variables: name, address, type and whether the code uses them.
    pub builtins: Vec<(String, u32, Type, bool)>,
    /// The typed tree the code was generated from, when asked for.
    pub tree: Option<std::sync::Arc<front::Module>>,
}

impl Compiled {
    pub fn find(&self, name: &str) -> Option<&Interface> {
        self.interface.iter().find(|i| i.name == name)
    }
    pub fn builtin(&self, name: &str) -> Option<u32> {
        self.builtins.iter().find(|(n, ..)| n == name).map(|(_, a, ..)| *a)
    }
    /// Fresh invocation memory.
    pub fn memory(&self) -> Vec<u32> {
        self.program.init.clone()
    }
    pub fn run(&self, mem: &mut [u32], tex: &dyn Textures) -> Outcome {
        exec::run(&self.program, mem, tex, 5_000_000)
    }
}

/// What the constant expressions of one shader may cost together, in cells of
/// memory and instructions. Counted, not timed: both ends of a connection
/// have to refuse the same shader.
const FOLD_WORK: usize = 20_000_000;

/// Whether `e` names a variable. A constant that has a value is not named: its
/// value stands in its place.
fn names_variable(e: &ast::Expr) -> bool {
    use ast::ExprKind::*;
    match &e.kind {
        Var(_) => true,
        Lit(_) => false,
        Index(a, b) | Binary(_, a, b) | Logical(_, a, b) | Assign(_, a, b) | Comma(a, b) => names_variable(a) || names_variable(b),
        Field(a, _) | Swizzle(a, _) | Unary(_, a) | IncDec(_, _, a) => names_variable(a),
        Ternary(a, b, c) => names_variable(a) || names_variable(b) || names_variable(c),
        Construct(args) | Builtin(_, args) | Call(_, args) => args.iter().any(names_variable),
    }
}

/// Folds a constant expression by compiling and running it.
fn fold(vars: &[Var], e: &ast::Expr) -> Option<Vec<u32>> {
    fold_within(vars, e, &std::cell::Cell::new(FOLD_WORK))
}

/// [`fold`], taking its cost from `work`; None when that is used up.
fn fold_within(vars: &[Var], e: &ast::Expr, work: &std::cell::Cell<usize>) -> Option<Vec<u32>> {
    // Memory for every variable so far, for each expression, would be work
    // that grows with the square of the shader.
    let vars = if names_variable(e) { vars } else { &[] };
    let before = vars.iter().fold(0usize, |sum, v| sum.saturating_add(v.ty.cells()));
    work.set(work.get().checked_sub(before)?);
    let (prog, at) = codegen::generate_expr(vars, e).ok()?;
    work.set(work.get().checked_sub(prog.init.len() + prog.code.len())?);
    let mut mem = prog.init.clone();
    match exec::run(&prog, &mut mem, &exec::NoTextures, 1_000_000) {
        Outcome::Done => Some(mem[at as usize..at as usize + e.ty.cells()].to_vec()),
        _ => None,
    }
}

/// Compiles one shader stage. `max_version` is 100 for WebGL 1 and 300 for WebGL 2.
pub(crate) fn compile(source: &str, vertex: bool, max_version: u32, limits: &Limits) -> Result<Compiled, String> {
    let token_limit = if max_version >= 300 { 1024 } else { 256 };
    let text = crate::preprocessor::preprocess_with(source, token_limit, &limits.extensions)?;
    let version = if text.trim_start().starts_with("#version 300") { 300 } else { 100 };
    if version > max_version {
        return Err(format!("ERROR: 0:1: this context permits GLSL ES {max_version}, not {version}"));
    }
    let mut ext = Ext::default();
    for line in text.lines() {
        let Some(rest) = line.trim().strip_prefix("#extension ") else { continue };
        let mut w = rest.split_whitespace();
        let (name, behavior) = (w.next().unwrap_or(""), w.next().unwrap_or(""));
        let on = behavior != "disable";
        let supported = limits.extensions.iter().any(|e| e == name) && version < 300;
        if behavior == "require" && !supported {
            return Err(format!("ERROR: 0:1: extension '{name}' is not supported"));
        }
        if !supported {
            continue;
        }
        match name {
            "GL_OES_standard_derivatives" => ext.derivatives = on,
            "GL_EXT_shader_texture_lod" => ext.texture_lod = on,
            "GL_EXT_frag_depth" => ext.frag_depth = on,
            "GL_EXT_draw_buffers" => ext.draw_buffers = on,
            _ => {}
        }
    }
    // gl_MaxDrawBuffers and gl_FragData only grow past 1 once the shader enables GL_EXT_draw_buffers.
    let mut gated = limits.clone();
    if version < 300 && !ext.draw_buffers && limits.extensions.iter().any(|e| e == "GL_EXT_draw_buffers") {
        gated.draw_buffers = 1;
    }
    let limits = &gated;
    let toks = lex::lex(&text, version)?;
    let work = std::cell::Cell::new(FOLD_WORK);
    let module = front::parse(&toks, version, vertex, limits, ext, &|vars: &[Var], e: &ast::Expr| fold_within(vars, e, &work))?;
    if version >= 300 && !vertex {
        let outs: Vec<_> = module.interface.iter().filter(|v| module.vars[**v].storage == Storage::FragOut).collect();
        for v in &outs {
            let var = &module.vars[**v];
            let end = var.location.unwrap_or(0).checked_add(var.ty.array.unwrap_or(1));
            if end.is_none_or(|end| end > limits.draw_buffers) {
                return Err(format!("ERROR: 0:1: fragment output '{}' location exceeds MAX_DRAW_BUFFERS", var.name));
            }
        }
        let mut used_locations = Vec::new();
        for v in &outs {
            let var = &module.vars[**v];
            for l in var.location.unwrap_or(0)..var.location.unwrap_or(0) + var.ty.array.unwrap_or(1) {
                if used_locations.contains(&l) {
                    return Err(format!("ERROR: 0:1: fragment output location {l} is used twice"));
                }
                used_locations.push(l);
            }
        }
        if outs.len() > 1 && outs.iter().any(|v| module.vars[**v].location.is_none()) {
            return Err("ERROR: 0:1: multiple fragment outputs require explicit locations".into());
        }
    }
    let program = codegen::generate(&module, front::stage_cells(limits))?;
    let used = used_vars(&module);
    let interface = module
        .interface
        .iter()
        .map(|id| {
            let v = &module.vars[*id];
            Interface {
                name: v.name.clone(),
                ty: v.ty.clone(),
                storage: v.storage,
                addr: program.var_addr[*id],
                location: v.location,
                precision: v.precision,
                flat: v.flat,
                invariant: v.invariant,
                used: used[*id],
                block: v.block,
            }
        })
        .collect();
    let builtins = module
        .vars
        .iter()
        .enumerate()
        .filter(|(_, v)| v.name.starts_with("gl_") && v.storage != Storage::Const)
        .map(|(i, v)| (v.name.clone(), program.var_addr[i], v.ty.clone(), used[i]))
        .collect::<Vec<_>>();
    let written = |n: &str| builtins.iter().any(|b| b.0 == n && b.3);
    if written("gl_FragColor") && written("gl_FragData") {
        return Err("ERROR: 0:1: a shader cannot write both gl_FragColor and gl_FragData".into());
    }
    let blocks = module
        .blocks
        .iter()
        .map(|b| BlockInfo { name: b.name.clone(), instance: b.instance.clone(), ty: module.vars[b.var].ty.clone(), addr: program.var_addr[b.var], row_major: b.row_major.clone(), used: used[b.var] })
        .collect();
    let tree = limits.for_translation.then(|| std::sync::Arc::new(module));
    Ok(Compiled { version, vertex, program, interface, blocks, builtins, tree })
}

/// Variables referenced from code reachable from main (static use, ESSL §7).
fn used_vars(m: &front::Module) -> Vec<bool> {
    use ast::{ExprKind, Stmt};
    let mut used = vec![false; m.vars.len()];
    let mut seen_fn = vec![false; m.funcs.len()];
    let mut stack = vec![m.main];
    fn expr(e: &ast::Expr, used: &mut [bool], fns: &mut Vec<usize>) {
        match &e.kind {
            ExprKind::Var(v) => used[*v] = true,
            ExprKind::Lit(_) => {}
            ExprKind::Index(a, b) | ExprKind::Binary(_, a, b) | ExprKind::Logical(_, a, b) | ExprKind::Assign(_, a, b) | ExprKind::Comma(a, b) => {
                expr(a, used, fns);
                expr(b, used, fns);
            }
            ExprKind::Field(a, _) | ExprKind::Swizzle(a, _) | ExprKind::Unary(_, a) | ExprKind::IncDec(_, _, a) => expr(a, used, fns),
            ExprKind::Ternary(a, b, c) => {
                expr(a, used, fns);
                expr(b, used, fns);
                expr(c, used, fns);
            }
            ExprKind::Construct(args) | ExprKind::Builtin(_, args) => args.iter().for_each(|a| expr(a, used, fns)),
            ExprKind::Call(f, args) => {
                fns.push(*f);
                args.iter().for_each(|a| expr(a, used, fns));
            }
        }
    }
    fn stmt(s: &Stmt, used: &mut [bool], fns: &mut Vec<usize>) {
        match s {
            Stmt::Expr(e) | Stmt::CondDecl(_, e) => expr(e, used, fns),
            Stmt::Decl(_, Some(e)) => expr(e, used, fns),
            Stmt::Decl(_, None) | Stmt::Break | Stmt::Continue | Stmt::Discard | Stmt::Return(None) => {}
            Stmt::Return(Some(e)) => expr(e, used, fns),
            Stmt::Block(b) => b.iter().for_each(|s| stmt(s, used, fns)),
            Stmt::If(c, a, b) => {
                expr(c, used, fns);
                stmt(a, used, fns);
                if let Some(b) = b {
                    stmt(b, used, fns);
                }
            }
            Stmt::For(i, c, st, b) => {
                if let Some(i) = i {
                    stmt(i, used, fns);
                }
                if let Some(c) = c {
                    stmt(c, used, fns);
                }
                if let Some(st) = st {
                    expr(st, used, fns);
                }
                stmt(b, used, fns);
            }
            Stmt::While(c, b) => {
                stmt(c, used, fns);
                stmt(b, used, fns);
            }
            Stmt::DoWhile(b, c) => {
                stmt(b, used, fns);
                expr(c, used, fns);
            }
            Stmt::Switch(sel, cases) => {
                expr(sel, used, fns);
                cases.iter().for_each(|(_, b)| b.iter().for_each(|s| stmt(s, used, fns)));
            }
        }
    }
    for g in &m.globals {
        stmt(g, &mut used, &mut stack);
    }
    while let Some(f) = stack.pop() {
        if seen_fn[f] {
            continue;
        }
        seen_fn[f] = true;
        if let Some(body) = &m.funcs[f].body {
            let mut more = Vec::new();
            body.iter().for_each(|s| stmt(s, &mut used, &mut more));
            stack.extend(more);
        }
    }
    used
}

/// The test harness itself may have a much smaller stack than a connection.
#[cfg(test)]
pub(crate) fn on_service_stack(test: fn()) {
    std::thread::Builder::new()
        .stack_size(crate::service::STACK_BYTES)
        .spawn(test)
        .unwrap()
        .join()
        .unwrap();
}

#[cfg(test)]
mod tests;
