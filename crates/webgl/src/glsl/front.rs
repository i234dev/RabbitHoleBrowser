//! Parser and type checker for GLSL ES 1.00 and 3.00.
//! Produces a typed tree ([`super::ast`]); every semantic error is a compile error
//! with a line number, as WebGL requires a conforming shader validator.
use std::collections::HashMap;
use std::sync::Arc;

use super::ast::*;
use super::builtins::{self, Builtin};
use super::lex::{Tok, Token};
use super::types::{builtin_type, reserved, Base, Scalar, StructDef, Type};
use super::{Ext, Limits};

#[derive(Clone)]
enum Sym {
    Var(VarId),
    /// A member of a uniform block declared without an instance name.
    Member(VarId, usize),
    Funcs(Vec<FnId>),
    Struct(Arc<StructDef>),
}

/// Result of parsing a shader.
#[derive(Clone, Debug)]
pub(crate) struct Module {
    pub version: u32,
    pub vertex: bool,
    pub vars: Vec<Var>,
    pub funcs: Vec<Function>,
    /// Global declarations with initializers, in source order.
    pub globals: Vec<Stmt>,
    pub main: FnId,
    /// Interface variables in declaration order.
    pub interface: Vec<VarId>,
    pub blocks: Vec<Block>,
}

struct Front<'a> {
    toks: &'a [Token],
    pos: usize,
    version: u32,
    vertex: bool,
    limits: &'a Limits,
    ext: Ext,
    vars: Vec<Var>,
    funcs: Vec<Function>,
    scopes: Vec<HashMap<String, Sym>>,
    precisions: Vec<HashMap<String, Precision>>,
    globals: Vec<Stmt>,
    interface: Vec<VarId>,
    blocks: Vec<Block>,
    structs: u32,
    declared_cells: usize,
    ret: Option<Type>,
    loops: u32,
    switches: u32,
    /// ESSL 1.00 Appendix A: loop indices that may not be modified.
    loop_indices: Vec<VarId>,
    /// Functions called from each function, for recursion detection.
    calls: Vec<Vec<FnId>>,
    current_fn: Option<FnId>,
    fold: &'a dyn Fn(&[Var], &Expr) -> Option<Vec<u32>>,
    /// How deep the parser is in statements, expressions and structures.
    nest: u32,
    /// The statements among them.
    statements: u32,
    /// Height of the tree of the expression parsed last.
    tall: u32,
}

type R<T> = Result<T, String>;

/// Statements and expressions inside one another: how deep the parser recurses,
/// and how tall a tree it hands to everything that recurses over it (constant
/// folding, code generation, the translator, `Drop`). A chain such as
/// `a + b + c` is as tall as it is long.
const MAX_NESTING: u32 = 512;

/// Structures inside one another (WebGL 1.0 §6.28; ANGLE applies it to both versions).
const MAX_STRUCT_NESTING: u32 = 4;

/// These limits apply before folding or lowering, on both execution paths.
const MAX_VALUE_CELLS: usize = 16_384;
/// The whole stage: variables, built-ins, parameters, return slots, literals and
/// temporaries. A driver may put them on the stack of every thread of the GPU.
const MAX_DRIVER_CELLS: usize = 65_536;
/// Drawn in software there is one image (2 MB) for each of our threads. Long
/// plain shaders need it: every expression has its place.
pub(super) const MAX_SOFTWARE_CELLS: usize = 524_288;

/// Cells a stage may have on the path `limits` is for.
pub(super) fn stage_cells(limits: &Limits) -> usize {
    if limits.for_translation {
        MAX_DRIVER_CELLS
    } else {
        MAX_SOFTWARE_CELLS
    }
}

fn value_cells(ty: &Type, line: u32) -> R<usize> {
    if ty.array == Some(0) || (ty.is_array() && matches!(ty.base, Base::Void)) {
        return err(line, "expected a sized array of a non-void type");
    }
    match ty.checked_cells() {
        Some(n) if n <= MAX_VALUE_CELLS => Ok(n),
        _ => err(line, "shader value exceeds the cell limit"),
    }
}

/// The nesting of a structure with these members.
fn nesting(fields: &[(String, Type)]) -> u32 {
    let inner = fields.iter().map(|(_, t)| match &t.base {
        Base::Struct(s) => s.nesting,
        _ => 0,
    });
    1 + inner.max().unwrap_or(0)
}

pub(crate) fn parse(
    toks: &[Token],
    version: u32,
    vertex: bool,
    limits: &Limits,
    ext: Ext,
    fold: &dyn Fn(&[Var], &Expr) -> Option<Vec<u32>>,
) -> R<Module> {
    let mut f = Front {
        toks,
        pos: 0,
        version,
        vertex,
        limits,
        ext,
        vars: Vec::new(),
        funcs: Vec::new(),
        scopes: vec![HashMap::new(), HashMap::new()],
        precisions: vec![HashMap::new()],
        globals: Vec::new(),
        interface: Vec::new(),
        blocks: Vec::new(),
        structs: 0,
        declared_cells: 0,
        ret: None,
        loops: 0,
        switches: 0,
        loop_indices: Vec::new(),
        calls: Vec::new(),
        current_fn: None,
        fold,
        nest: 0,
        statements: 0,
        tall: 0,
    };
    f.builtins()?;
    f.default_precisions();
    while !f.at_end() {
        f.external()?;
    }
    let main = match f.scopes[1].get("main") {
        Some(Sym::Funcs(ids)) => *ids.iter().find(|id| f.funcs[**id].params.is_empty()).ok_or("main must take no parameters")?,
        _ => return Err("missing main function".into()),
    };
    if !f.funcs[main].ret.is_void() {
        return Err("main must return void".into());
    }
    if f.funcs[main].body.is_none() {
        return Err("main is declared but not defined".into());
    }
    f.check_calls()?;
    Ok(Module { version, vertex, vars: f.vars, funcs: f.funcs, globals: f.globals, main, interface: f.interface, blocks: f.blocks })
}

fn err<T>(line: u32, msg: impl std::fmt::Display) -> R<T> {
    Err(format!("ERROR: 0:{line}: {msg}"))
}

impl<'a> Front<'a> {
    // ---------------------------------------------------------------- tokens
    fn peek(&self) -> &Tok {
        &self.toks[self.pos].tok
    }
    fn peek_at(&self, k: usize) -> &Tok {
        &self.toks[(self.pos + k).min(self.toks.len() - 1)].tok
    }
    fn line(&self) -> u32 {
        self.toks[self.pos].line
    }
    fn at_end(&self) -> bool {
        matches!(self.peek(), Tok::End)
    }
    fn next(&mut self) -> Tok {
        let t = self.toks[self.pos].tok.clone();
        if self.pos + 1 < self.toks.len() {
            self.pos += 1;
        }
        t
    }
    fn is(&self, p: &str) -> bool {
        matches!(self.peek(), Tok::Punct(q) if *q == p)
    }
    fn is_word(&self, w: &str) -> bool {
        matches!(self.peek(), Tok::Ident(s) if s == w)
    }
    fn eat(&mut self, p: &str) -> bool {
        if self.is(p) {
            self.next();
            true
        } else {
            false
        }
    }
    fn eat_word(&mut self, w: &str) -> bool {
        if self.is_word(w) {
            self.next();
            true
        } else {
            false
        }
    }
    fn expect(&mut self, p: &str) -> R<()> {
        if self.eat(p) {
            Ok(())
        } else {
            err(self.line(), format!("expected '{p}'"))
        }
    }
    fn ident(&mut self) -> R<String> {
        let line = self.line();
        match self.next() {
            Tok::Ident(s) => {
                self.check_name(&s, line)?;
                Ok(s)
            }
            _ => err(line, "expected an identifier"),
        }
    }
    fn check_name(&self, s: &str, line: u32) -> R<()> {
        if is_keyword(s, self.version) || reserved(s, self.version) || builtin_type(s, 300).is_some() && builtin_type(s, self.version).is_some() {
            return err(line, format!("'{s}' is a reserved word"));
        }
        if s.starts_with("gl_") {
            return err(line, format!("'{s}': identifiers starting with gl_ are reserved"));
        }
        if s.starts_with("webgl_") || s.starts_with("_webgl_") {
            return err(line, format!("'{s}': identifiers starting with webgl_ are reserved"));
        }
        if s.contains("__") {
            // ESSL 1.00 and 3.00 §3.8 reserve names containing two consecutive underscores.
            return err(line, format!("'{s}': identifiers containing __ are reserved"));
        }
        if s.len() > self.limits.max_identifier as usize {
            return err(line, "identifier too long");
        }
        Ok(())
    }

    /// Whether a non-constant ESSL 1.00 global initializer is acceptable to WebGL.
    fn webgl_global_init(&self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Lit(_) => true,
            ExprKind::Var(id) => {
                let v = &self.vars[*id];
                match v.storage {
                    Storage::VertexIn | Storage::Varying | Storage::FragOut => false,
                    Storage::Builtin => v.constant.is_some(),
                    _ => true,
                }
            }
            ExprKind::Assign(..) | ExprKind::IncDec(..) | ExprKind::Call(..) => false,
            ExprKind::Builtin(b, args) => {
                !matches!(b, Builtin::Texture(_) | Builtin::TextureSize | Builtin::TexelFetch | Builtin::TexelFetchOffset | Builtin::Dfdx | Builtin::Dfdy | Builtin::Fwidth)
                    && args.iter().all(|a| self.webgl_global_init(a))
            }
            ExprKind::Index(a, b) | ExprKind::Binary(_, a, b) | ExprKind::Logical(_, a, b) | ExprKind::Comma(a, b) => self.webgl_global_init(a) && self.webgl_global_init(b),
            ExprKind::Field(a, _) | ExprKind::Swizzle(a, _) | ExprKind::Unary(_, a) => self.webgl_global_init(a),
            ExprKind::Ternary(a, b, c) => self.webgl_global_init(a) && self.webgl_global_init(b) && self.webgl_global_init(c),
            ExprKind::Construct(args) => args.iter().all(|a| self.webgl_global_init(a)),
        }
    }

    // ---------------------------------------------------------------- scopes
    fn lookup(&self, name: &str) -> Option<&Sym> {
        self.scopes.iter().rev().find_map(|s| s.get(name))
    }
    fn declare(&mut self, name: &str, sym: Sym, line: u32) -> R<()> {
        let shadows_builtin = (self.scopes.len() == 2 && self.scopes[0].contains_key(name))
            || (self.version >= 300 && self.scopes.len() == 2 && is_builtin_name(name, self.version) && !matches!(sym, Sym::Funcs(_)));
        let scope = self.scopes.last_mut().unwrap();
        if let Some(prev) = scope.get_mut(name) {
            return match (prev, sym) {
                (Sym::Funcs(ids), Sym::Funcs(new)) => {
                    ids.extend(new);
                    Ok(())
                }
                _ => err(line, format!("'{name}' redefinition")),
            };
        }
        // ESSL 1.00 §4.2.6 / 3.00 §4.2.2: a function name cannot be a variable or
        // structure in the global scope, and builtins may not be redeclared.
        if shadows_builtin {
            return err(line, format!("'{name}' redefines a built-in"));
        }
        scope.insert(name.to_string(), sym);
        Ok(())
    }
    fn push_scope(&mut self) {
        self.scopes.push(HashMap::new());
        self.precisions.push(HashMap::new());
    }
    fn pop_scope(&mut self) {
        self.scopes.pop();
        self.precisions.pop();
    }
    fn reserve_slot(&mut self, ty: &Type, line: u32) -> R<()> {
        let cells = value_cells(ty, line)?.max(1);
        if cells > stage_cells(self.limits) - self.declared_cells {
            return err(line, "shader stage exceeds the cell limit");
        }
        self.declared_cells += cells;
        Ok(())
    }

    fn add_var(&mut self, v: Var, line: u32) -> R<VarId> {
        self.reserve_slot(&v.ty, line)?;
        self.vars.push(v);
        Ok(self.vars.len() - 1)
    }

    fn builtin_var(&mut self, name: &str, ty: Type, storage: Storage, read_only: bool, constant: Option<Vec<u32>>) -> R<()> {
        let id = self.add_var(Var {
            name: name.into(),
            ty,
            storage,
            precision: Some(Precision::High),
            constant: constant.map(Into::into),
            location: None,
            flat: false,
            invariant: false,
            centroid: false,
            read_only,
            global: true,
            block: None,
        }, 1)?;
        self.scopes[0].insert(name.into(), Sym::Var(id));
        Ok(())
    }

    fn builtins(&mut self) -> R<()> {
        let l = self.limits;
        let c = |v: i32| Some(vec![v as u32]);
        let consts: Vec<(&str, i32)> = {
            let mut v = vec![
                ("gl_MaxVertexAttribs", l.vertex_attribs as i32),
                ("gl_MaxVertexUniformVectors", l.vertex_uniform_vectors as i32),
                ("gl_MaxVertexTextureImageUnits", l.vertex_texture_units as i32),
                ("gl_MaxCombinedTextureImageUnits", l.combined_texture_units as i32),
                ("gl_MaxTextureImageUnits", l.texture_units as i32),
                ("gl_MaxFragmentUniformVectors", l.fragment_uniform_vectors as i32),
                ("gl_MaxDrawBuffers", l.draw_buffers as i32),
            ];
            if self.version >= 300 {
                v.push(("gl_MaxVertexOutputVectors", l.varying_vectors as i32 + 1));
                v.push(("gl_MaxFragmentInputVectors", l.varying_vectors as i32));
                v.push(("gl_MinProgramTexelOffset", -8));
                v.push(("gl_MaxProgramTexelOffset", 7));
            } else {
                v.push(("gl_MaxVaryingVectors", l.varying_vectors as i32));
            }
            v
        };
        for (name, value) in consts {
            self.builtin_var(name, Type::int(), Storage::Const, true, c(value))?;
        }
        let depth = Arc::new(StructDef {
            name: "gl_DepthRangeParameters".into(),
            fields: vec![("near".into(), Type::float()), ("far".into(), Type::float()), ("diff".into(), Type::float())],
            id: u32::MAX,
            nesting: 1,
        });
        self.builtin_var("gl_DepthRange", Type { base: Base::Struct(depth), array: None }, Storage::Uniform, true, None)?;
        let v4 = Type::vector(Scalar::Float, 4);
        if self.vertex {
            self.builtin_var("gl_Position", v4, Storage::Builtin, false, None)?;
            self.builtin_var("gl_PointSize", Type::float(), Storage::Builtin, false, None)?;
            if self.version >= 300 {
                self.builtin_var("gl_VertexID", Type::int(), Storage::Builtin, true, None)?;
                self.builtin_var("gl_InstanceID", Type::int(), Storage::Builtin, true, None)?;
            }
        } else {
            self.builtin_var("gl_FragCoord", v4.clone(), Storage::Builtin, true, None)?;
            self.builtin_var("gl_FrontFacing", Type::boolean(), Storage::Builtin, true, None)?;
            self.builtin_var("gl_PointCoord", Type::vector(Scalar::Float, 2), Storage::Builtin, true, None)?;
            if self.version >= 300 {
                self.builtin_var("gl_FragDepth", Type::float(), Storage::Builtin, false, None)?;
            } else {
                self.builtin_var("gl_FragColor", v4.clone(), Storage::Builtin, false, None)?;
                if self.ext.frag_depth {
                    self.builtin_var("gl_FragDepthEXT", Type::float(), Storage::Builtin, false, None)?;
                }
                self.builtin_var("gl_FragData", v4.with_array(l.draw_buffers), Storage::Builtin, false, None)?;
            }
        }
        Ok(())
    }

    fn default_precisions(&mut self) {
        let p = &mut self.precisions[0];
        p.insert("int".into(), if self.vertex { Precision::High } else { Precision::Medium });
        p.insert("sampler2D".into(), Precision::Low);
        p.insert("samplerCube".into(), Precision::Low);
        if self.vertex {
            p.insert("float".into(), Precision::High);
        }
        if self.version >= 300 {
            for s in ["sampler3D", "sampler2DArray", "isampler2D", "isampler3D", "isamplerCube", "isampler2DArray", "usampler2D", "usampler3D", "usamplerCube", "usampler2DArray", "sampler2DShadow", "samplerCubeShadow", "sampler2DArrayShadow"] {
                // ESSL 3.00 §4.5.4 gives only sampler2D/samplerCube defaults; the
                // others must be declared, which is checked at use.
                let _ = s;
            }
        }
    }

    fn precision_of(&self, ty: &Type) -> Option<Precision> {
        let key = match &ty.base {
            Base::Vector(Scalar::Float, _) | Base::Matrix(..) => "float".to_string(),
            Base::Vector(Scalar::Int | Scalar::Uint, _) => "int".to_string(),
            Base::Sampler { .. } => ty.element().name(),
            _ => return Some(Precision::High),
        };
        self.precisions.iter().rev().find_map(|p| p.get(&key).copied())
    }

    // ---------------------------------------------------------------- types
    fn try_type(&mut self) -> R<Option<Type>> {
        let line = self.line();
        let Tok::Ident(name) = self.peek().clone() else { return Ok(None) };
        if name == "struct" {
            return self.struct_specifier().map(Some);
        }
        if let Some(t) = builtin_type(&name, self.version) {
            self.next();
            return Ok(Some(t));
        }
        if let Some(Sym::Struct(s)) = self.lookup(&name) {
            let s = s.clone();
            self.next();
            return Ok(Some(Type { base: Base::Struct(s), array: None }));
        }
        let _ = line;
        Ok(None)
    }

    /// One level further into the source; [`Front::leave`] undoes it. An error
    /// ends the compile, so none is undone on the way out of one.
    fn enter(&mut self) -> R<()> {
        self.nest += 1;
        if self.nest > MAX_NESTING {
            return self.too_deep();
        }
        Ok(())
    }
    fn leave(&mut self) {
        self.nest -= 1;
    }
    /// Records the height of a new node over children at most `below` tall.
    fn grow(&mut self, below: u32) -> R<()> {
        self.tall = below + 1;
        if self.statements + self.tall > MAX_NESTING {
            return self.too_deep();
        }
        Ok(())
    }
    fn too_deep<T>(&self) -> R<T> {
        err(self.line(), "the shader nests too deeply")
    }

    fn struct_specifier(&mut self) -> R<Type> {
        self.enter()?;
        let ty = self.struct_body()?;
        self.leave();
        Ok(ty)
    }

    fn struct_body(&mut self) -> R<Type> {
        let line = self.line();
        self.next(); // struct
        let name = if let Tok::Ident(_) = self.peek() { self.ident()? } else { String::new() };
        if name.is_empty() && self.version < 300 {
            // Anonymous structures are allowed in both versions.
        }
        self.expect("{")?;
        let mut fields: Vec<(String, Type)> = Vec::new();
        while !self.eat("}") {
            let fl = self.line();
            self.skip_precision_qualifier();
            let Some(base) = self.try_type()? else { return err(fl, "expected a structure member type") };
            if base.is_void() {
                return err(fl, "structure member cannot be void");
            }
            if self.version >= 300 && base.contains_sampler() {
                return err(fl, "structure members cannot be samplers in ESSL 3.00");
            }
            if let Base::Struct(s) = &base.base {
                if s.name.is_empty() || self.is("{") {
                    return err(fl, "embedded structure definitions are not allowed");
                }
            }
            let base = self.array_suffix(base)?;
            loop {
                let fname = self.ident()?;
                let ty = self.array_suffix(base.clone())?;
                if ty.array == Some(0) {
                    return err(fl, "structure members need an explicit array size");
                }
                if fields.iter().any(|(n, _)| *n == fname) {
                    return err(fl, format!("duplicate field '{fname}'"));
                }
                fields.push((fname, ty));
                if !self.eat(",") {
                    break;
                }
            }
            self.expect(";")?;
        }
        if fields.is_empty() {
            return err(line, "structure has no fields");
        }
        let nesting = nesting(&fields);
        if nesting > MAX_STRUCT_NESTING {
            return err(line, format!("structures are nested more than {MAX_STRUCT_NESTING} deep"));
        }
        self.structs += 1;
        let def = Arc::new(StructDef { name: name.clone(), fields, id: self.structs, nesting });
        let ty = Type { base: Base::Struct(def.clone()), array: None };
        value_cells(&ty, line)?;
        if !name.is_empty() {
            self.declare(&name, Sym::Struct(def), line)?;
        }
        Ok(ty)
    }

    fn skip_precision_qualifier(&mut self) -> Option<Precision> {
        let p = match self.peek() {
            Tok::Ident(s) if s == "lowp" => Precision::Low,
            Tok::Ident(s) if s == "mediump" => Precision::Medium,
            Tok::Ident(s) if s == "highp" => Precision::High,
            _ => return None,
        };
        self.next();
        Some(p)
    }

    /// `[size]` or (ESSL 3.00) `[]` with an initializer providing the size.
    fn array_suffix(&mut self, ty: Type) -> R<Type> {
        if !self.is("[") {
            return Ok(ty);
        }
        let line = self.line();
        self.next();
        if ty.is_array() {
            return err(line, "arrays of arrays are not allowed");
        }
        if self.eat("]") {
            if self.version < 300 {
                return err(line, "array size missing");
            }
            return Ok(ty.with_array(0));
        }
        let e = self.expr(ExprCtx::Plain)?;
        self.expect("]")?;
        let n = self.const_int(&e, line)?;
        if n <= 0 {
            return err(line, "array size must be greater than zero");
        }
        if self.is("[") {
            return err(line, "arrays of arrays are not allowed");
        }
        let ty = ty.with_array(n as u32);
        value_cells(&ty, line)?;
        Ok(ty)
    }

    fn const_int(&mut self, e: &Expr, line: u32) -> R<i64> {
        if !e.constant || !(e.ty == Type::int() || e.ty == Type::uint()) {
            return err(line, "expected a constant integer expression");
        }
        let v = (self.fold)(&self.vars, e).ok_or_else(|| format!("ERROR: 0:{line}: constant expression could not be evaluated"))?;
        Ok(if e.ty == Type::int() { v[0] as i32 as i64 } else { v[0] as i64 })
    }

    // ---------------------------------------------------------------- declarations
    fn external(&mut self) -> R<()> {
        let line = self.line();
        if self.eat(";") {
            if self.version >= 300 {
                return Ok(());
            }
            return err(line, "unexpected ';'");
        }
        if self.is_word("precision") {
            return self.precision_statement();
        }
        if self.is_word("invariant") && matches!(self.peek_at(1), Tok::Ident(s) if !is_qualifier(s) && builtin_type(s, self.version).is_none()) {
            return self.invariant_redeclaration();
        }
        let q = self.qualifiers()?;
        if self.version >= 300 && q.storage == Storage::Uniform {
            if self.eat(";") {
                // Default block layout declaration, e.g. `layout(std140) uniform;`.
                return Ok(());
            }
            if matches!(self.peek(), Tok::Ident(n) if builtin_type(n, self.version).is_none() && !matches!(self.lookup(n), Some(Sym::Struct(_)))) && matches!(self.peek_at(1), Tok::Punct("{")) {
                return self.uniform_block(q, line);
            }
        }
        let precision = self.skip_precision_qualifier();
        let tline = self.line();
        let Some(ty) = self.try_type()? else {
            return err(tline, format!("unexpected token {:?}", self.peek()));
        };
        if self.eat(";") {
            // Empty declaration (`float;`, or a structure declared without declarators).
            if q.storage != Storage::Plain || q.invariant {
                return err(line, "qualifier without a variable");
            }
            return Ok(());
        }
        // `float, a = 0.0;` and `struct S {…}, a;`: an empty declarator before the list.
        self.eat(",");
        let ty = self.array_suffix(ty)?;
        let name_line = self.line();
        let name = self.ident()?;
        if self.is("(") {
            if q.storage != Storage::Plain || q.invariant || q.layout.is_some() {
                return err(line, "functions cannot have storage qualifiers");
            }
            return self.function(name, ty, precision, name_line);
        }
        self.declarators(q, precision, ty, name, name_line, true)?;
        Ok(())
    }

    /// `uniform Name { members } [instance [N]];` (ESSL 3.00 §4.3.7).
    fn uniform_block(&mut self, q: Quals, line: u32) -> R<()> {
        let name = self.ident()?;
        self.expect("{")?;
        let mut fields: Vec<(String, Type)> = Vec::new();
        let mut row_major = Vec::new();
        let block_major = q.row_major.unwrap_or(false);
        while !self.eat("}") {
            let fl = self.line();
            let mq = self.qualifiers()?;
            if mq.storage != Storage::Plain && mq.storage != Storage::Uniform {
                return err(fl, "invalid qualifier on a uniform block member");
            }
            self.skip_precision_qualifier();
            let Some(base) = self.try_type()? else { return err(fl, "expected a block member type") };
            if base.contains_sampler() || base.is_void() {
                return err(fl, "uniform block members cannot be samplers or void");
            }
            let base = self.array_suffix(base)?;
            loop {
                let fname = self.ident()?;
                let ty = self.array_suffix(base.clone())?;
                if ty.array == Some(0) {
                    return err(fl, "uniform block members need an explicit array size");
                }
                if fields.iter().any(|(n, _)| *n == fname) {
                    return err(fl, format!("duplicate block member '{fname}'"));
                }
                fields.push((fname, ty));
                row_major.push(mq.row_major.unwrap_or(block_major));
                if !self.eat(",") {
                    break;
                }
            }
            self.expect(";")?;
        }
        if fields.is_empty() {
            return err(line, "uniform block has no members");
        }
        let instance = if let Tok::Ident(_) = self.peek() { Some(self.ident()?) } else { None };
        self.structs += 1;
        let def = Arc::new(StructDef { name: name.clone(), nesting: nesting(&fields), fields: fields.clone(), id: self.structs });
        let mut ty = Type { base: Base::Struct(def), array: None };
        if instance.is_some() {
            ty = self.array_suffix(ty)?;
        }
        self.expect(";")?;
        let index = self.blocks.len();
        let var = self.add_var(Var {
            name: instance.clone().unwrap_or_else(|| name.clone()),
            ty,
            storage: Storage::Uniform,
            precision: Some(Precision::High),
            constant: None,
            location: None,
            flat: false,
            invariant: false,
            centroid: false,
            read_only: true,
            global: true,
            block: Some(index),
        }, line)?;
        if self.blocks.iter().any(|b| b.name == name) {
            return err(line, format!("uniform block '{name}' redefinition"));
        }
        match &instance {
            Some(i) => self.declare(i, Sym::Var(var), line)?,
            None => {
                for (k, (f, _)) in fields.iter().enumerate() {
                    self.declare(f, Sym::Member(var, k), line)?;
                }
            }
        }
        self.blocks.push(Block { name, instance, var, row_major });
        self.interface.push(var);
        Ok(())
    }

    fn precision_statement(&mut self) -> R<()> {
        let line = self.line();
        self.next();
        let Some(p) = self.skip_precision_qualifier() else { return err(line, "expected a precision qualifier") };
        let Some(t) = self.try_type()? else { return err(line, "expected a type") };
        let key = match &t.base {
            Base::Vector(Scalar::Float, 1) => "float".to_string(),
            Base::Vector(Scalar::Int, 1) => "int".to_string(),
            Base::Sampler { .. } => t.name(),
            _ => return err(line, "precision can only be set for float, int and sampler types"),
        };
        self.expect(";")?;
        self.precisions.last_mut().unwrap().insert(key, p);
        Ok(())
    }

    fn invariant_redeclaration(&mut self) -> R<()> {
        let line = self.line();
        self.next();
        if self.scopes.len() > 2 {
            return err(line, "invariant redeclaration must be global");
        }
        loop {
            let l = self.line();
            let Tok::Ident(name) = self.next() else { return err(l, "expected a varying name") };
            match self.lookup(&name) {
                Some(Sym::Var(id)) => {
                    let id = *id;
                    let v = &mut self.vars[id];
                    let ok = match v.storage {
                        Storage::Varying => self.vertex || self.version < 300,
                        Storage::Builtin => matches!(v.name.as_str(), "gl_Position" | "gl_PointSize" | "gl_FragCoord" | "gl_PointCoord" | "gl_FrontFacing"),
                        _ => false,
                    };
                    if !ok || (self.version >= 300 && !self.vertex) {
                        return err(l, format!("'{name}' cannot be declared invariant"));
                    }
                    v.invariant = true;
                }
                _ => return err(l, format!("'{name}' is not a declared varying")),
            }
            if !self.eat(",") {
                break;
            }
        }
        self.expect(";")
    }

    fn qualifiers(&mut self) -> R<Quals> {
        let mut q = Quals::default();
        let line = self.line();
        loop {
            let Tok::Ident(w) = self.peek().clone() else { break };
            match w.as_str() {
                "invariant" => q.invariant = true,
                "const" => q.set(Storage::Const, line)?,
                "uniform" => q.set(Storage::Uniform, line)?,
                "attribute" if self.version < 300 => {
                    if !self.vertex {
                        return err(line, "attribute is only allowed in vertex shaders");
                    }
                    q.set(Storage::VertexIn, line)?
                }
                "varying" if self.version < 300 => q.set(Storage::Varying, line)?,
                "in" if self.version >= 300 => q.set(if self.vertex { Storage::VertexIn } else { Storage::Varying }, line)?,
                "out" if self.version >= 300 => q.set(if self.vertex { Storage::Varying } else { Storage::FragOut }, line)?,
                "flat" | "smooth" if self.version >= 300 => q.interp = Some(w == "flat"),
                "centroid" if self.version >= 300 => q.centroid = true,
                "layout" if self.version >= 300 => {
                    self.next();
                    self.expect("(")?;
                    loop {
                        let l = self.line();
                        let id = match self.next() {
                            Tok::Ident(s) => s,
                            _ => return err(l, "expected a layout qualifier"),
                        };
                        if self.eat("=") {
                            let line = self.line();
                            let Tok::Int { value, overflow: false, .. } = self.next() else { return err(line, "expected an integer") };
                            match id.as_str() {
                                "location" => q.layout = Some(value),
                                _ => return err(l, format!("unknown layout qualifier '{id}'")),
                            }
                        } else if !matches!(id.as_str(), "std140" | "shared" | "packed" | "row_major" | "column_major") {
                            return err(l, format!("unknown layout qualifier '{id}'"));
                        } else {
                            q.block_layout = true;
                            match id.as_str() {
                                "row_major" => q.row_major = Some(true),
                                "column_major" => q.row_major = Some(false),
                                _ => {}
                            }
                        }
                        if !self.eat(",") {
                            break;
                        }
                    }
                    self.expect(")")?;
                    continue;
                }
                _ => break,
            }
            self.next();
        }
        if q.invariant && !matches!(q.storage, Storage::Varying) && !(self.version >= 300 && self.vertex && q.storage == Storage::Varying) {
            if !(q.storage == Storage::FragOut && self.version >= 300) {
                return err(line, "invariant can only qualify outputs");
            }
            if self.version >= 300 {
                return err(line, "invariant cannot qualify fragment shader outputs");
            }
        }
        if q.interp.is_some() && q.storage != Storage::Varying {
            return err(line, "interpolation qualifiers apply only to shader inputs and outputs");
        }
        if q.interp.is_some() && self.version >= 300 && !self.vertex && q.storage != Storage::Varying {
            return err(line, "interpolation qualifiers apply only to fragment inputs");
        }
        if q.layout.is_some() && !matches!(q.storage, Storage::VertexIn | Storage::FragOut) {
            return err(line, "location can only be set on vertex inputs and fragment outputs");
        }
        Ok(q)
    }

    fn declarators(&mut self, q: Quals, precision: Option<Precision>, base: Type, mut name: String, mut line: u32, global: bool) -> R<Vec<Stmt>> {
        let mut out = Vec::new();
        let base_ty = Type { base: base.base.clone(), array: None };
        loop {
            let ty = if base.is_array() {
                if self.is("[") {
                    return err(self.line(), "arrays of arrays are not allowed");
                }
                base.clone()
            } else {
                self.array_suffix(base_ty.clone())?
            };
            let init = if self.eat("=") {
                let l = self.line();
                let e = self.assignment(ExprCtx::Plain)?;
                Some((e, l))
            } else {
                None
            };
            out.push(self.declare_var(&q, precision, ty, &name, line, init, global)?);
            if !self.eat(",") {
                break;
            }
            line = self.line();
            name = self.ident()?;
        }
        self.expect(";")?;
        if global {
            self.globals.extend(out.iter().cloned());
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    fn declare_var(&mut self, q: &Quals, precision: Option<Precision>, mut ty: Type, name: &str, line: u32, init: Option<(Expr, u32)>, global: bool) -> R<Stmt> {
        if ty.is_void() || matches!(ty.base, Base::Void) {
            return err(line, "variables cannot be void");
        }
        let storage = q.storage;
        if !global && !matches!(storage, Storage::Plain | Storage::Const) {
            return err(line, "storage qualifier not allowed for local variables");
        }
        if let Some((e, l)) = &init {
            if ty.array == Some(0) {
                match e.ty.array {
                    Some(n) if e.ty.element() == ty.element() => ty = ty.with_array(n),
                    _ => return err(*l, "array initializer type mismatch"),
                }
            }
            if e.ty != ty {
                return err(*l, format!("cannot initialize {ty} with {}", e.ty));
            }
            if matches!(storage, Storage::Uniform | Storage::VertexIn | Storage::Varying | Storage::FragOut) {
                return err(*l, "interface variables cannot be initialized");
            }
            if ty.contains_sampler() {
                return err(*l, "samplers cannot be initialized");
            }
            if self.version < 300 && ty.is_array() {
                return err(*l, "arrays cannot be initialized in ESSL 1.00");
            }
            if storage == Storage::Const && !e.constant {
                return err(*l, "const initializer must be a constant expression");
            }
            if global && self.version < 300 && !e.constant && storage == Storage::Plain && !self.webgl_global_init(e) {
                // WebGL 1.0 §6.25 relaxes ESSL 1.00 §4.3: uniforms, other globals and built-in math
                // are allowed; inputs, texture lookups and side effects are not.
                return err(*l, "global initializer must not read inputs, sample textures or have side effects");
            }
        } else if storage == Storage::Const {
            return err(line, "const variables must be initialized");
        }
        if ty.array == Some(0) {
            return err(line, "implicitly sized array needs an initializer");
        }
        if ty.contains_sampler() && !matches!(storage, Storage::Uniform) {
            return err(line, "samplers must be uniform");
        }
        match storage {
            Storage::VertexIn => {
                if q.layout.is_some_and(|l| l >= self.limits.vertex_attribs) {
                    return err(line, "vertex input location out of range");
                }
                let ok = match ty.base {
                    Base::Vector(Scalar::Float, _) | Base::Matrix(..) => true,
                    Base::Vector(Scalar::Int | Scalar::Uint, _) => self.version >= 300,
                    _ => false,
                };
                if !ok || ty.is_array() {
                    let why = if ty.element().scalar_kind() == Some(Scalar::Bool) { " (bool interfaces are not allowed)" } else { "" };
                    return err(line, format!("invalid type {ty} for a vertex input{why}"));
                }
            }
            Storage::Varying | Storage::FragOut => {
                let numeric = match ty.base {
                    Base::Vector(Scalar::Float, _) | Base::Matrix(..) => true,
                    Base::Vector(Scalar::Int | Scalar::Uint, _) => self.version >= 300,
                    _ => false,
                };
                if !numeric {
                    let why = if ty.element().scalar_kind() == Some(Scalar::Bool) { " (bool interfaces are not allowed)" } else { "" };
                    return err(line, format!("invalid type {ty} for a shader input or output{why}"));
                }
                if storage == Storage::FragOut && ty.is_matrix() {
                    return err(line, "fragment outputs cannot be matrices");
                }
                if self.version >= 300 && storage == Storage::Varying && matches!(ty.scalar_kind(), Some(Scalar::Int | Scalar::Uint)) && q.interp != Some(true) {
                    return err(line, "integer shader inputs and outputs must be flat");
                }
            }
            _ => {}
        }
        if precision.is_some() && !matches!(ty.base, Base::Vector(Scalar::Float | Scalar::Int | Scalar::Uint, _) | Base::Matrix(..) | Base::Sampler { .. }) {
            return err(line, format!("precision qualifier not allowed for {ty}"));
        }
        let precision = precision.or_else(|| self.precision_of(&ty));
        let needs_precision = matches!(ty.base, Base::Vector(Scalar::Float, _) | Base::Matrix(..) | Base::Sampler { .. })
            || (matches!(&ty.base, Base::Vector(Scalar::Int | Scalar::Uint, _)));
        if needs_precision && precision.is_none() && !ty.is_struct() {
            return err(line, format!("no precision specified for {ty}"));
        }
        let constant = match (&init, storage) {
            (Some((e, l)), Storage::Const) => Some((self.fold)(&self.vars, e).ok_or_else(|| format!("ERROR: 0:{l}: constant initializer could not be evaluated"))?.into()),
            _ => None,
        };
        let id = self.add_var(Var {
            name: name.into(),
            ty,
            storage,
            precision,
            constant,
            location: q.layout,
            flat: q.interp == Some(true),
            invariant: q.invariant,
            centroid: q.centroid,
            read_only: false,
            global,
            block: None,
        }, line)?;
        self.declare(name, Sym::Var(id), line)?;
        if matches!(storage, Storage::Uniform | Storage::VertexIn | Storage::Varying | Storage::FragOut) {
            self.interface.push(id);
        }
        Ok(Stmt::Decl(id, init.map(|(e, _)| e)))
    }

    // ---------------------------------------------------------------- functions
    fn function(&mut self, name: String, ret: Type, _precision: Option<Precision>, line: u32) -> R<()> {
        if self.scopes.len() > 2 {
            return err(line, "functions must be declared at global scope");
        }
        if ret.contains_sampler() {
            return err(line, "functions cannot return samplers");
        }
        if matches!(ret.base, Base::Vector(Scalar::Float, _) | Base::Matrix(..)) && _precision.is_none() && self.precision_of(&ret).is_none() {
            return err(line, "no precision specified for the return type");
        }
        if ret.is_array() && self.version < 300 {
            return err(line, "functions cannot return arrays in ESSL 1.00");
        }
        if let Base::Struct(s) = &ret.base {
            if self.version < 300 && ret.contains_array() {
                let _ = s;
            }
        }
        self.expect("(")?;
        self.push_scope();
        let mut params: Vec<(VarId, ParamDir)> = Vec::new();
        if self.is_word("void") && matches!(self.peek_at(1), Tok::Punct(")")) {
            self.next();
        }
        while !self.is(")") {
            let pl = self.line();
            let is_const = self.eat_word("const");
            let dir = if self.eat_word("in") {
                ParamDir::In
            } else if self.eat_word("out") {
                ParamDir::Out
            } else if self.eat_word("inout") {
                ParamDir::InOut
            } else {
                ParamDir::In
            };
            if is_const && dir != ParamDir::In {
                return err(pl, "const parameters must be input parameters");
            }
            let precision = self.skip_precision_qualifier();
            let Some(ty) = self.try_type()? else { return err(pl, "expected a parameter type") };
            if ty.is_void() {
                return err(pl, "parameters cannot be void");
            }
            let ty = self.array_suffix(ty)?;
            let pname = if let Tok::Ident(_) = self.peek() { self.ident()? } else { String::new() };
            let ty = self.array_suffix(ty)?;
            if ty.contains_sampler() && dir != ParamDir::In {
                return err(pl, "samplers can only be input parameters");
            }
            let precision = precision.or_else(|| self.precision_of(&ty));
            if precision.is_none() && matches!(ty.base, Base::Vector(Scalar::Float, _) | Base::Matrix(..)) {
                self.pop_scope();
                return err(pl, "no precision specified for a parameter");
            }
            let id = self.add_var(Var {
                name: pname.clone(),
                ty,
                storage: if is_const { Storage::Const } else { Storage::Param(dir) },
                precision,
                constant: None,
                location: None,
                flat: false,
                invariant: false,
                centroid: false,
                read_only: is_const,
                global: false,
                block: None,
            }, pl)?;
            if !pname.is_empty() {
                self.declare(&pname, Sym::Var(id), pl)?;
            }
            params.push((id, dir));
            if !self.eat(",") {
                break;
            }
        }
        self.expect(")")?;
        let types: Vec<Type> = params.iter().map(|(id, _)| self.vars[*id].ty.clone()).collect();
        // ESSL 1.00 keeps built-ins in an outer scope, so a user function hides other
        // overloads of the name; ESSL 3.00 forbids redeclaring built-in function names.
        if matches!(builtins::resolve(&name, &types, self.version, self.vertex, self.ext), Some(Ok(_))) || (self.version >= 300 && is_builtin_name(&name, self.version)) {
            self.pop_scope();
            return err(line, format!("'{name}' redefines a built-in function"));
        }
        // Find an existing declaration with the same parameter types.
        let existing = match self.scopes[1].get(&name) {
            Some(Sym::Funcs(ids)) => ids.iter().copied().find(|id| {
                let f = &self.funcs[*id];
                f.params.len() == types.len() && f.params.iter().zip(&types).all(|((v, _), t)| self.vars[*v].ty == *t)
            }),
            Some(_) => {
                self.pop_scope();
                return err(line, format!("'{name}' redefinition"));
            }
            None => None,
        };
        let id = match existing {
            Some(id) => {
                let f = &self.funcs[id];
                if f.ret != ret {
                    self.pop_scope();
                    return err(line, format!("'{name}' redeclared with a different return type"));
                }
                if f.params.iter().zip(&params).any(|((a, da), (b, db))| da != db || (self.vars[*a].storage == Storage::Const) != (self.vars[*b].storage == Storage::Const)) {
                    self.pop_scope();
                    return err(line, format!("'{name}' redeclared with different parameter qualifiers"));
                }
                if self.is("{") && f.body.is_some() {
                    self.pop_scope();
                    return err(line, format!("'{name}' function redefinition"));
                }
                if self.is(";") && self.version < 300 {
                    // ESSL 1.00 allows only one prototype per function? It allows several.
                }
                id
            }
            None => {
                // Overloads that differ only by return type are errors.
                if let Some(Sym::Funcs(ids)) = self.scopes[1].get(&name) {
                    let _ = ids;
                }
                let precision = _precision.or_else(|| self.precision_of(&ret));
                self.reserve_slot(&ret, line)?;
                self.funcs.push(Function { name: name.clone(), ret: ret.clone(), precision, params: params.clone(), body: None, line });
                self.calls.push(Vec::new());
                let id = self.funcs.len() - 1;
                // Declare in the global scope (scopes[1]).
                let global = &mut self.scopes[1];
                match global.get_mut(&name) {
                    Some(Sym::Funcs(ids)) => ids.push(id),
                    Some(_) => {
                        self.pop_scope();
                        return err(line, format!("'{name}' redefinition"));
                    }
                    None => {
                        global.insert(name.clone(), Sym::Funcs(vec![id]));
                    }
                }
                id
            }
        };
        if self.eat(";") {
            self.pop_scope();
            return Ok(());
        }
        // Definition: parameters of the definition are the ones in scope.
        self.funcs[id].params = params;
        if params_unnamed(&self.funcs[id], &self.vars) {
            self.pop_scope();
            return err(line, "function definition parameters must be named");
        }
        self.expect("{")?;
        self.ret = Some(ret.clone());
        self.current_fn = Some(id);
        let body = self.block_body()?;
        self.ret = None;
        self.current_fn = None;
        self.pop_scope();
        if !ret.is_void() && name != "main" {
            // Missing returns are undefined behaviour, not compile errors.
        }
        self.funcs[id].body = Some(body);
        Ok(())
    }

    fn check_calls(&self) -> R<()> {
        // Recursion is forbidden (ESSL §6.1); detect any cycle in the call graph.
        let n = self.funcs.len();
        // Without recursion: a chain of calls may be as long as the source.
        let mut state = vec![0u8; n];
        let mut path: Vec<(FnId, usize)> = Vec::new();
        for f in 0..n {
            if state[f] != 0 {
                continue;
            }
            state[f] = 1;
            path.push((f, 0));
            while let Some((g, next)) = path.last_mut() {
                let Some(&h) = self.calls[*g].get(*next) else {
                    state[*g] = 2;
                    path.pop();
                    continue;
                };
                *next += 1;
                match state[h] {
                    0 => {
                        state[h] = 1;
                        path.push((h, 0));
                    }
                    1 => return Err(format!("ERROR: 0:{}: recursive function calls are not allowed", self.funcs[f].line)),
                    _ => {}
                }
            }
        }
        for (f, called) in self.calls.iter().enumerate() {
            for &g in called {
                if self.funcs[g].body.is_none() {
                    return Err(format!("ERROR: 0:{}: function '{}' is called but not defined", self.funcs[f].line, self.funcs[g].name));
                }
            }
        }
        Ok(())
    }

    // ---------------------------------------------------------------- statements
    fn block_body(&mut self) -> R<Vec<Stmt>> {
        let mut out = Vec::new();
        while !self.eat("}") {
            if self.at_end() {
                return err(self.line(), "unexpected end of shader");
            }
            out.push(self.statement()?);
        }
        Ok(out)
    }

    fn statement(&mut self) -> R<Stmt> {
        self.substatement(true)
    }

    // Count braced loop and conditional bodies too, even when the caller
    // has already opened their scope.
    fn substatement(&mut self, new_scope: bool) -> R<Stmt> {
        self.enter()?;
        self.statements += 1;
        let s = if self.eat("{") {
            if new_scope {
                self.push_scope();
            }
            let body = self.block_body()?;
            if new_scope {
                self.pop_scope();
            }
            Stmt::Block(body)
        } else {
            self.statement_inside()?
        };
        self.statements -= 1;
        self.leave();
        Ok(s)
    }

    fn statement_inside(&mut self) -> R<Stmt> {
        let line = self.line();
        if self.eat(";") {
            return Ok(Stmt::Block(Vec::new()));
        }
        let Tok::Ident(w) = self.peek().clone() else {
            let e = self.expr(ExprCtx::Plain)?;
            self.expect(";")?;
            return Ok(Stmt::Expr(e));
        };
        match w.as_str() {
            "if" => {
                self.next();
                self.expect("(")?;
                let c = self.expr(ExprCtx::Plain)?;
                if c.ty != Type::boolean() {
                    return err(line, "if condition must be a scalar bool");
                }
                self.expect(")")?;
                let yes = self.scoped_statement()?;
                let no = if self.eat_word("else") { Some(Box::new(self.scoped_statement()?)) } else { None };
                Ok(Stmt::If(c, Box::new(yes), no))
            }
            "for" => self.for_statement(),
            "while" => {
                self.next();
                if self.version < 300 {
                    // WebGL 1 (ESSL 1.00 Appendix A) only allows restricted for loops.
                    return err(line, "while loops are not allowed in WebGL 1 shaders");
                }
                self.expect("(")?;
                self.push_scope();
                let cond = self.condition()?;
                self.expect(")")?;
                self.loops += 1;
                let body = self.substatement(false);
                self.loops -= 1;
                self.pop_scope();
                Ok(Stmt::While(Box::new(cond), Box::new(body?)))
            }
            "do" => {
                self.next();
                if self.version < 300 {
                    return err(line, "do-while loops are not allowed in WebGL 1 shaders");
                }
                self.loops += 1;
                let body = self.scoped_statement();
                self.loops -= 1;
                let body = body?;
                if !self.eat_word("while") {
                    return err(self.line(), "expected 'while'");
                }
                self.expect("(")?;
                let c = self.expr(ExprCtx::Plain)?;
                if c.ty != Type::boolean() {
                    return err(line, "loop condition must be a scalar bool");
                }
                self.expect(")")?;
                self.expect(";")?;
                Ok(Stmt::DoWhile(Box::new(body), c))
            }
            "switch" if self.version >= 300 => self.switch_statement(),
            "case" | "default" => err(line, "case label outside a switch"),
            "break" => {
                self.next();
                if self.loops == 0 && self.switches == 0 {
                    return err(line, "break outside a loop or switch");
                }
                self.expect(";")?;
                Ok(Stmt::Break)
            }
            "continue" => {
                self.next();
                if self.loops == 0 {
                    return err(line, "continue outside a loop");
                }
                self.expect(";")?;
                Ok(Stmt::Continue)
            }
            "return" => {
                self.next();
                let ret = self.ret.clone().unwrap_or(Type::VOID);
                if self.eat(";") {
                    if !ret.is_void() {
                        return err(line, "missing return value");
                    }
                    return Ok(Stmt::Return(None));
                }
                let e = self.expr(ExprCtx::Plain)?;
                self.expect(";")?;
                if ret.is_void() {
                    return err(line, "void function cannot return a value");
                }
                if e.ty != ret {
                    return err(line, format!("return type mismatch: expected {ret}, found {}", e.ty));
                }
                Ok(Stmt::Return(Some(e)))
            }
            "discard" => {
                self.next();
                if self.vertex {
                    return err(line, "discard is only allowed in fragment shaders");
                }
                self.expect(";")?;
                Ok(Stmt::Discard)
            }
            "precision" => {
                self.precision_statement()?;
                Ok(Stmt::Block(Vec::new()))
            }
            _ if self.starts_declaration() => self.local_declaration(),
            _ => {
                let e = self.expr(ExprCtx::Plain)?;
                self.expect(";")?;
                Ok(Stmt::Expr(e))
            }
        }
    }

    /// Sub-statement of if/for that gets its own scope (ESSL 3.00 §6.3).
    fn scoped_statement(&mut self) -> R<Stmt> {
        self.push_scope();
        let s = self.substatement(false);
        self.pop_scope();
        s
    }

    fn starts_declaration(&self) -> bool {
        let Tok::Ident(w) = self.peek() else { return false };
        if matches!(w.as_str(), "const" | "lowp" | "mediump" | "highp" | "struct" | "invariant" | "uniform" | "attribute" | "varying" | "in" | "out" | "flat" | "smooth" | "layout" | "centroid") {
            return true;
        }
        let is_type = builtin_type(w, self.version).is_some() || matches!(self.lookup(w), Some(Sym::Struct(_)));
        // `vec3(…)` and `S(…)` are constructor expressions, `T name` / `T[n] name` declarations.
        is_type && matches!(self.peek_at(1), Tok::Ident(_) | Tok::Punct("[") | Tok::Punct(",") | Tok::Punct(";"))
            && !(matches!(self.peek_at(1), Tok::Punct("[")) && matches!(self.peek_at(3), Tok::Punct("]")) && matches!(self.peek_at(4), Tok::Punct("(")))
    }

    fn local_declaration(&mut self) -> R<Stmt> {
        let line = self.line();
        let q = self.qualifiers()?;
        let precision = self.skip_precision_qualifier();
        let Some(ty) = self.try_type()? else { return err(line, "expected a type") };
        if self.eat(";") {
            // Empty declarations are allowed by the grammar (single_declaration: fully_specified_type).
            if q.storage != Storage::Plain {
                return err(line, "declaration declares nothing");
            }
            return Ok(Stmt::Block(Vec::new()));
        }
        self.eat(",");
        let ty = self.array_suffix(ty)?;
        let nl = self.line();
        let name = self.ident()?;
        let decls = self.declarators(q, precision, ty, name, nl, false)?;
        Ok(if decls.len() == 1 { decls.into_iter().next().unwrap() } else { Stmt::Block(decls) })
    }

    /// Loop condition: an expression or `T name = init` (ESSL 3.00 §6.3).
    fn condition(&mut self) -> R<Stmt> {
        let line = self.line();
        if self.starts_declaration() {
            let precision = self.skip_precision_qualifier();
            let Some(ty) = self.try_type()? else { return err(line, "expected a type") };
            let nl = self.line();
            let name = self.ident()?;
            self.expect("=")?;
            let init = self.assignment(ExprCtx::Plain)?;
            if ty != Type::boolean() || init.ty != ty {
                return err(line, "loop condition must be a scalar bool");
            }
            let Stmt::Decl(id, Some(e)) = self.declare_var(&Quals::default(), precision, ty, &name, nl, Some((init, nl)), false)? else { unreachable!() };
            return Ok(Stmt::CondDecl(id, e));
        }
        let c = self.expr(ExprCtx::Plain)?;
        if c.ty != Type::boolean() {
            return err(line, "loop condition must be a scalar bool");
        }
        Ok(Stmt::Expr(c))
    }

    fn for_statement(&mut self) -> R<Stmt> {
        let line = self.line();
        self.next();
        self.expect("(")?;
        self.push_scope();
        let r = (|| {
            let init = if self.eat(";") {
                None
            } else if self.starts_declaration() {
                Some(Box::new(self.local_declaration()?))
            } else {
                let e = self.expr(ExprCtx::Plain)?;
                self.expect(";")?;
                Some(Box::new(Stmt::Expr(e)))
            };
            let cond = if self.is(";") { None } else { Some(Box::new(self.condition()?)) };
            self.expect(";")?;
            let step = if self.is(")") { None } else { Some(self.expr(ExprCtx::Plain)?) };
            self.expect(")")?;
            let index = if self.version < 300 { Some(self.check_loop_form(line, &init, &cond, &step)?) } else { None };
            if let Some(i) = index {
                self.loop_indices.push(i);
            }
            self.loops += 1;
            let body = self.substatement(false);
            self.loops -= 1;
            if index.is_some() {
                self.loop_indices.pop();
            }
            Ok(Stmt::For(init, cond, step, Box::new(body?)))
        })();
        self.pop_scope();
        r
    }

    /// ESSL 1.00 Appendix A §4: `for (type i = const; i op const; i++/--/+=/-= const)`.
    fn check_loop_form(&mut self, line: u32, init: &Option<Box<Stmt>>, cond: &Option<Box<Stmt>>, step: &Option<Expr>) -> R<VarId> {
        let bad = |m: &str| err(line, format!("invalid loop: {m}"));
        let index = match init.as_deref() {
            Some(Stmt::Decl(id, Some(e))) if e.constant && matches!(self.vars[*id].ty, Type { base: Base::Vector(Scalar::Int | Scalar::Float, 1), array: None }) => *id,
            _ => return bad("the loop index must be a declared int or float initialized with a constant expression"),
        };
        match cond.as_deref() {
            Some(Stmt::Expr(Expr { kind: ExprKind::Binary(op, a, b), .. }))
                if matches!(op, BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge | BinOp::Eq | BinOp::Ne)
                    && matches!(a.kind, ExprKind::Var(v) if v == index)
                    && b.constant => {}
            _ => return bad("the condition must compare the loop index with a constant expression"),
        }
        match step {
            Some(Expr { kind: ExprKind::IncDec(_, _, t), .. }) if matches!(t.kind, ExprKind::Var(v) if v == index) => {}
            Some(Expr { kind: ExprKind::Assign(Some(BinOp::Add | BinOp::Sub), t, v), .. })
                if matches!(t.kind, ExprKind::Var(x) if x == index) && v.constant => {}
            _ => return bad("the loop index must be incremented or decremented by a constant"),
        }
        Ok(index)
    }

    fn switch_statement(&mut self) -> R<Stmt> {
        let line = self.line();
        self.next();
        self.expect("(")?;
        let sel = self.expr(ExprCtx::Plain)?;
        if !(sel.ty == Type::int() || sel.ty == Type::uint()) {
            return err(line, "switch selector must be a scalar integer");
        }
        self.expect(")")?;
        self.expect("{")?;
        self.push_scope();
        self.switches += 1;
        let mut cases: Vec<(Option<i64>, Vec<Stmt>)> = Vec::new();
        let mut seen = Vec::new();
        let r = (|| {
            while !self.eat("}") {
                let l = self.line();
                if self.eat_word("case") {
                    let e = self.expr(ExprCtx::Plain)?;
                    if e.ty != sel.ty {
                        return err(l, "case label type must match the selector");
                    }
                    let v = self.const_int(&e, l)?;
                    if seen.contains(&Some(v)) {
                        return err(l, "duplicate case label");
                    }
                    seen.push(Some(v));
                    self.expect(":")?;
                    cases.push((Some(v), Vec::new()));
                } else if self.eat_word("default") {
                    if seen.contains(&None) {
                        return err(l, "duplicate default label");
                    }
                    seen.push(None);
                    self.expect(":")?;
                    cases.push((None, Vec::new()));
                } else {
                    let Some(last) = cases.last_mut() else { return err(l, "statement before the first case label") };
                    let s = self.statement()?;
                    last.1.push(s);
                }
            }
            if let Some((_, body)) = cases.last() {
                if body.is_empty() {
                    return err(line, "a switch must not end with a case label");
                }
            }
            Ok(())
        })();
        self.switches -= 1;
        self.pop_scope();
        r?;
        Ok(Stmt::Switch(sel, cases))
    }

    // ---------------------------------------------------------------- expressions
    fn expr(&mut self, ctx: ExprCtx) -> R<Expr> {
        let mut e = self.assignment(ctx)?;
        while self.is(",") {
            let line = self.line();
            self.next();
            let left = self.tall;
            let r = self.assignment(ctx)?;
            self.grow(left.max(self.tall))?;
            if self.version < 300 && (r.ty.is_array() || e.ty.is_array()) {
                return err(line, "sequence operator on arrays");
            }
            let ty = r.ty.clone();
            e = Expr { ty, kind: ExprKind::Comma(Box::new(e), Box::new(r)), constant: false };
        }
        Ok(e)
    }

    fn assignment(&mut self, ctx: ExprCtx) -> R<Expr> {
        self.enter()?;
        let e = self.assignment_inside(ctx)?;
        self.leave();
        Ok(e)
    }

    fn assignment_inside(&mut self, ctx: ExprCtx) -> R<Expr> {
        let line = self.line();
        let lhs = self.conditional(ctx)?;
        let op = match self.peek() {
            Tok::Punct("=") => None,
            Tok::Punct("+=") => Some(BinOp::Add),
            Tok::Punct("-=") => Some(BinOp::Sub),
            Tok::Punct("*=") => Some(BinOp::Mul),
            Tok::Punct("/=") => Some(BinOp::Div),
            Tok::Punct("%=") => Some(BinOp::Mod),
            Tok::Punct("<<=") => Some(BinOp::Shl),
            Tok::Punct(">>=") => Some(BinOp::Shr),
            Tok::Punct("&=") => Some(BinOp::And),
            Tok::Punct("|=") => Some(BinOp::Or),
            Tok::Punct("^=") => Some(BinOp::Xor),
            _ => return Ok(lhs),
        };
        self.next();
        let left = self.tall;
        let rhs = self.assignment(ctx)?;
        self.grow(left.max(self.tall))?;
        self.check_lvalue(&lhs, line)?;
        if let Some(op) = op {
            if matches!(op, BinOp::Mod | BinOp::Shl | BinOp::Shr | BinOp::And | BinOp::Or | BinOp::Xor) && self.version < 300 {
                return err(line, "operator reserved in ESSL 1.00");
            }
            let t = self.binary_type(op, &lhs, &rhs, line)?;
            if t != lhs.ty {
                return err(line, format!("cannot assign {t} to {}", lhs.ty));
            }
        } else {
            if lhs.ty != rhs.ty {
                return err(line, format!("cannot assign {} to {}", rhs.ty, lhs.ty));
            }
            if self.version < 300 && lhs.ty.contains_array() {
                return err(line, "arrays cannot be assigned in ESSL 1.00");
            }
            if lhs.ty.contains_sampler() {
                return err(line, "samplers cannot be assigned");
            }
        }
        let ty = lhs.ty.clone();
        Ok(Expr { ty, kind: ExprKind::Assign(op, Box::new(lhs), Box::new(rhs)), constant: false })
    }

    fn check_lvalue(&self, e: &Expr, line: u32) -> R<()> {
        match &e.kind {
            ExprKind::Var(id) => {
                let v = &self.vars[*id];
                if v.read_only || matches!(v.storage, Storage::Const | Storage::Uniform | Storage::VertexIn) || (v.storage == Storage::Varying && !self.vertex) {
                    return err(line, format!("'{}' is read-only", v.name));
                }
                if self.loop_indices.contains(id) {
                    return err(line, format!("loop index '{}' cannot be modified in the loop body", v.name));
                }
                Ok(())
            }
            ExprKind::Index(b, _) | ExprKind::Field(b, _) => self.check_lvalue(b, line),
            ExprKind::Swizzle(b, comps) => {
                for (i, c) in comps.iter().enumerate() {
                    if comps[..i].contains(c) {
                        return err(line, "swizzle with repeated components is not an l-value");
                    }
                }
                self.check_lvalue(b, line)
            }
            _ => err(line, "expression is not an l-value"),
        }
    }

    fn conditional(&mut self, ctx: ExprCtx) -> R<Expr> {
        let line = self.line();
        let c = self.binary(0, ctx)?;
        if !self.eat("?") {
            return Ok(c);
        }
        if c.ty != Type::boolean() {
            return err(line, "ternary condition must be a scalar bool");
        }
        let mut below = self.tall;
        let a = self.expr(ctx)?;
        below = below.max(self.tall);
        self.expect(":")?;
        let b = self.assignment(ctx)?;
        self.grow(below.max(self.tall))?;
        if a.ty != b.ty {
            return err(line, format!("ternary operands differ: {} and {}", a.ty, b.ty));
        }
        if self.version < 300 && a.ty.contains_array() {
            return err(line, "ternary operator on arrays");
        }
        if a.ty.contains_sampler() {
            return err(line, "ternary operator on samplers");
        }
        let constant = c.constant && a.constant && b.constant;
        Ok(Expr { ty: a.ty.clone(), kind: ExprKind::Ternary(Box::new(c), Box::new(a), Box::new(b)), constant })
    }

    fn binary(&mut self, min: u8, ctx: ExprCtx) -> R<Expr> {
        let mut lhs = self.unary(ctx)?;
        loop {
            let (prec, op) = match self.peek() {
                Tok::Punct("||") => (1, None),
                Tok::Punct("^^") => (2, Some(BinOp::LogicalXor)),
                Tok::Punct("&&") => (3, None),
                Tok::Punct("|") => (4, Some(BinOp::Or)),
                Tok::Punct("^") => (5, Some(BinOp::Xor)),
                Tok::Punct("&") => (6, Some(BinOp::And)),
                Tok::Punct("==") => (7, Some(BinOp::Eq)),
                Tok::Punct("!=") => (7, Some(BinOp::Ne)),
                Tok::Punct("<") => (8, Some(BinOp::Lt)),
                Tok::Punct(">") => (8, Some(BinOp::Gt)),
                Tok::Punct("<=") => (8, Some(BinOp::Le)),
                Tok::Punct(">=") => (8, Some(BinOp::Ge)),
                Tok::Punct("<<") => (9, Some(BinOp::Shl)),
                Tok::Punct(">>") => (9, Some(BinOp::Shr)),
                Tok::Punct("+") => (10, Some(BinOp::Add)),
                Tok::Punct("-") => (10, Some(BinOp::Sub)),
                Tok::Punct("*") => (11, Some(BinOp::Mul)),
                Tok::Punct("/") => (11, Some(BinOp::Div)),
                Tok::Punct("%") => (11, Some(BinOp::Mod)),
                _ => break,
            };
            if prec <= min {
                break;
            }
            let line = self.line();
            let and = self.is("&&");
            self.next();
            let left = self.tall;
            // Parentheses can restart the precedence ladder at any level.
            self.enter()?;
            let rhs = self.binary(prec, ctx)?;
            self.leave();
            self.grow(left.max(self.tall))?;
            lhs = match op {
                None => {
                    if lhs.ty != Type::boolean() || rhs.ty != Type::boolean() {
                        return err(line, "logical operators require scalar bool operands");
                    }
                    let constant = lhs.constant && rhs.constant;
                    Expr { ty: Type::boolean(), kind: ExprKind::Logical(and, Box::new(lhs), Box::new(rhs)), constant }
                }
                Some(op) => {
                    let ty = self.binary_type(op, &lhs, &rhs, line)?;
                    let constant = lhs.constant && rhs.constant;
                    Expr { ty, kind: ExprKind::Binary(op, Box::new(lhs), Box::new(rhs)), constant }
                }
            };
        }
        Ok(lhs)
    }

    /// Result type of a binary operator (ESSL 1.00 §5.9, 3.00 §5.9).
    fn binary_type(&self, op: BinOp, a: &Expr, b: &Expr, line: u32) -> R<Type> {
        use BinOp::*;
        let (ta, tb) = (&a.ty, &b.ty);
        let mismatch = || err(line, format!("operator {op:?} cannot combine {ta} and {tb}"));
        if matches!(op, Eq | Ne) {
            if ta != tb || ta.contains_sampler() || ta.is_void() {
                return mismatch();
            }
            if self.version < 300 && ta.contains_array() {
                return err(line, "arrays cannot be compared in ESSL 1.00");
            }
            return Ok(Type::boolean());
        }
        if op == LogicalXor {
            if *ta != Type::boolean() || *tb != Type::boolean() {
                return mismatch();
            }
            return Ok(Type::boolean());
        }
        let (Some(ka), Some(kb)) = (ta.scalar_kind(), tb.scalar_kind()) else { return mismatch() };
        if ka == Scalar::Bool || kb == Scalar::Bool {
            return mismatch();
        }
        match op {
            Lt | Le | Gt | Ge => {
                if !ta.is_scalar() || ta != tb {
                    return mismatch();
                }
                Ok(Type::boolean())
            }
            Shl | Shr => {
                if self.version < 300 || ka == Scalar::Float || kb == Scalar::Float || ta.is_matrix() || tb.is_matrix() {
                    return mismatch();
                }
                if !(tb.is_scalar() || ta.rows() == tb.rows()) || (ta.is_scalar() && !tb.is_scalar()) {
                    return mismatch();
                }
                Ok(ta.clone())
            }
            Mod | And | Or | Xor => {
                if self.version < 300 {
                    return err(line, "operator reserved in ESSL 1.00");
                }
                if ka == Scalar::Float || ka != kb || ta.is_matrix() || tb.is_matrix() {
                    return mismatch();
                }
                Self::broadcast(ta, tb).ok_or(()).or_else(|_| mismatch())
            }
            Add | Sub | Div | Mul => {
                if ka != kb {
                    return mismatch();
                }
                if op == Mul && (ta.is_matrix() || tb.is_matrix()) {
                    return match (&ta.base, &tb.base) {
                        (Base::Matrix(c1, r1), Base::Matrix(c2, r2)) if ta.array.is_none() && tb.array.is_none() => {
                            if c1 != r2 {
                                return mismatch();
                            }
                            Ok(Type::matrix(*c2, *r1))
                        }
                        (Base::Matrix(c, r), Base::Vector(_, n)) if *n > 1 => {
                            if c != n {
                                return mismatch();
                            }
                            Ok(Type::vector(Scalar::Float, *r))
                        }
                        (Base::Vector(_, n), Base::Matrix(c, r)) if *n > 1 => {
                            if r != n {
                                return mismatch();
                            }
                            Ok(Type::vector(Scalar::Float, *c))
                        }
                        _ => Self::broadcast(ta, tb).ok_or(()).or_else(|_| mismatch()),
                    };
                }
                Self::broadcast(ta, tb).ok_or(()).or_else(|_| mismatch())
            }
            _ => mismatch(),
        }
    }

    fn broadcast(a: &Type, b: &Type) -> Option<Type> {
        if a.is_array() || b.is_array() {
            return None;
        }
        if a == b {
            Some(a.clone())
        } else if a.is_scalar() {
            Some(b.clone())
        } else if b.is_scalar() {
            Some(a.clone())
        } else {
            None
        }
    }

    /// The operand of a prefix operator.
    fn operand(&mut self, ctx: ExprCtx) -> R<Expr> {
        self.enter()?;
        let e = self.unary(ctx)?;
        self.leave();
        self.grow(self.tall)?;
        Ok(e)
    }

    fn unary(&mut self, ctx: ExprCtx) -> R<Expr> {
        let line = self.line();
        match self.peek() {
            Tok::Punct("+") => {
                self.next();
                let e = self.operand(ctx)?;
                if !matches!(e.ty.scalar_kind(), Some(Scalar::Float | Scalar::Int | Scalar::Uint)) {
                    return err(line, "unary + requires a numeric operand");
                }
                Ok(e)
            }
            Tok::Punct("-") => {
                self.next();
                let e = self.operand(ctx)?;
                if !matches!(e.ty.scalar_kind(), Some(Scalar::Float | Scalar::Int | Scalar::Uint)) {
                    return err(line, "unary - requires a numeric operand");
                }
                let c = e.constant;
                Ok(Expr { ty: e.ty.clone(), kind: ExprKind::Unary(UnOp::Neg, Box::new(e)), constant: c })
            }
            Tok::Punct("!") => {
                self.next();
                let e = self.operand(ctx)?;
                if e.ty != Type::boolean() {
                    return err(line, "! requires a scalar bool");
                }
                let c = e.constant;
                Ok(Expr { ty: e.ty.clone(), kind: ExprKind::Unary(UnOp::Not, Box::new(e)), constant: c })
            }
            Tok::Punct("~") => {
                self.next();
                let e = self.operand(ctx)?;
                if self.version < 300 || !matches!(e.ty.scalar_kind(), Some(Scalar::Int | Scalar::Uint)) || e.ty.is_matrix() {
                    return err(line, "~ requires an integer operand");
                }
                let c = e.constant;
                Ok(Expr { ty: e.ty.clone(), kind: ExprKind::Unary(UnOp::BitNot, Box::new(e)), constant: c })
            }
            Tok::Punct("++") | Tok::Punct("--") => {
                let inc = self.is("++");
                self.next();
                let e = self.operand(ctx)?;
                self.check_incdec(&e, line)?;
                Ok(Expr { ty: e.ty.clone(), kind: ExprKind::IncDec(true, inc, Box::new(e)), constant: false })
            }
            _ => self.postfix(ctx),
        }
    }

    fn check_incdec(&self, e: &Expr, line: u32) -> R<()> {
        if !matches!(e.ty.scalar_kind(), Some(Scalar::Float | Scalar::Int | Scalar::Uint)) {
            return err(line, "++/-- require a numeric operand");
        }
        self.check_lvalue(e, line)
    }

    fn postfix(&mut self, ctx: ExprCtx) -> R<Expr> {
        let mut e = self.primary(ctx)?;
        loop {
            let line = self.line();
            if self.eat("[") {
                let base = self.tall;
                let idx = self.expr(ExprCtx::Plain)?;
                self.grow(base.max(self.tall))?;
                self.expect("]")?;
                e = self.index(e, idx, line)?;
            } else if self.eat(".") {
                let l = self.line();
                let Tok::Ident(name) = self.next() else { return err(l, "expected a field name") };
                if name == "length" && self.is("(") && e.ty.is_array() {
                    if self.version < 300 {
                        return err(l, "length() is not available in ESSL 1.00");
                    }
                    self.expect("(")?;
                    self.expect(")")?;
                    let n = e.ty.array.unwrap_or(0);
                    e = Expr::int(n as i32);
                    self.tall = 1;
                    continue;
                }
                e = self.field(e, &name, l)?;
                self.grow(self.tall)?;
            } else if self.is("++") || self.is("--") {
                let inc = self.is("++");
                self.next();
                self.check_incdec(&e, line)?;
                self.grow(self.tall)?;
                e = Expr { ty: e.ty.clone(), kind: ExprKind::IncDec(false, inc, Box::new(e)), constant: false };
            } else {
                break;
            }
        }
        Ok(e)
    }

    fn index(&mut self, e: Expr, idx: Expr, line: u32) -> R<Expr> {
        if !(idx.ty == Type::int() || (self.version >= 300 && idx.ty == Type::uint())) {
            return err(line, "index must be a scalar integer");
        }
        let (ty, len) = if let Some(n) = e.ty.array {
            (e.ty.element(), n)
        } else {
            match e.ty.base {
                Base::Vector(s, n) if n > 1 => (Type::scalar(s), n as u32),
                Base::Matrix(c, r) => (Type::vector(Scalar::Float, r), c as u32),
                _ => return err(line, format!("cannot index {}", e.ty)),
            }
        };
        if idx.constant {
            let v = self.const_int(&idx, line)?;
            if v < 0 || v >= len as i64 {
                return err(line, format!("index {v} out of range"));
            }
        } else {
            // ESSL 1.00 Appendix A §5: samplers (and in WebGL, uniforms of
            // fragment shaders are free) may only be indexed with constant-index-expressions.
            if e.ty.contains_sampler() && !self.constant_index_expression(&idx) {
                return err(line, "samplers can only be indexed with constant-index-expressions");
            }
            if self.version < 300 && !self.vertex && self.is_frag_data(&e) && !self.constant_index_expression(&idx) {
                return err(line, "gl_FragData can only be indexed with constant-index-expressions");
            }
            if self.version >= 300 && e.ty.contains_sampler() {
                return err(line, "sampler arrays can only be indexed with constant integral expressions");
            }
        }
        let constant = e.constant && idx.constant;
        Ok(Expr { ty, kind: ExprKind::Index(Box::new(e), Box::new(idx)), constant })
    }

    fn is_frag_data(&self, e: &Expr) -> bool {
        matches!(e.kind, ExprKind::Var(id) if self.vars[id].name == "gl_FragData")
    }

    /// Constant expressions and loop indices (ESSL 1.00 Appendix A §5).
    fn constant_index_expression(&self, e: &Expr) -> bool {
        if e.constant {
            return true;
        }
        match &e.kind {
            ExprKind::Var(id) => self.loop_indices.contains(id),
            ExprKind::Unary(_, a) => self.constant_index_expression(a),
            ExprKind::Binary(_, a, b) => self.constant_index_expression(a) && self.constant_index_expression(b),
            ExprKind::Construct(args) | ExprKind::Builtin(_, args) => args.iter().all(|a| self.constant_index_expression(a)),
            ExprKind::Swizzle(a, _) => self.constant_index_expression(a),
            ExprKind::Ternary(c, a, b) => self.constant_index_expression(c) && self.constant_index_expression(a) && self.constant_index_expression(b),
            _ => false,
        }
    }

    fn field(&mut self, e: Expr, name: &str, line: u32) -> R<Expr> {
        if let Base::Struct(s) = &e.ty.base {
            if e.ty.is_array() {
                return err(line, "cannot select a field of an array");
            }
            let Some(i) = s.fields.iter().position(|(n, _)| n == name) else { return err(line, format!("no field '{name}'")) };
            let ty = s.fields[i].1.clone();
            let c = e.constant;
            return Ok(Expr { ty, kind: ExprKind::Field(Box::new(e), i), constant: c });
        }
        let Base::Vector(s, n) = e.ty.base else { return err(line, format!("cannot select '{name}' of {}", e.ty)) };
        if e.ty.is_array() || name.len() > 4 {
            return err(line, format!("invalid swizzle '{name}'"));
        }
        let sets = ["xyzw", "rgba", "stpq"];
        let set = sets.iter().find(|set| name.chars().all(|c| set.contains(c))).ok_or_else(|| format!("ERROR: 0:{line}: invalid swizzle '{name}'"))?;
        let comps: Vec<u8> = name.chars().map(|c| set.find(c).unwrap() as u8).collect();
        if comps.iter().any(|c| *c >= n) {
            return err(line, format!("swizzle '{name}' out of range"));
        }
        let ty = Type::vector(s, comps.len() as u8);
        let c = e.constant;
        Ok(Expr { ty, kind: ExprKind::Swizzle(Box::new(e), comps), constant: c })
    }

    fn primary(&mut self, ctx: ExprCtx) -> R<Expr> {
        let line = self.line();
        match self.peek().clone() {
            Tok::Int { value, unsigned, overflow } => {
                self.next();
                if overflow || (!unsigned && self.version < 300 && value > i32::MAX as u32) {
                    return err(line, "integer literal is too large");
                }
                self.tall = 1;
                return Ok(if unsigned { Expr::lit(Type::uint(), vec![value]) } else { Expr::int(value as i32) });
            }
            Tok::Float(v) => {
                self.next();
                self.tall = 1;
                return Ok(Expr::float(v));
            }
            Tok::Punct("(") => {
                self.next();
                let e = self.expr(ctx)?;
                self.expect(")")?;
                return Ok(e);
            }
            Tok::Ident(w) if w == "true" || w == "false" => {
                self.next();
                self.tall = 1;
                return Ok(Expr::lit(Type::boolean(), vec![(w == "true") as u32]));
            }
            Tok::Ident(_) => {}
            t => return err(line, format!("unexpected {t:?}")),
        }
        // Constructors: built-in or structure types, optionally array-typed in ESSL 3.00.
        if let Some(ty) = self.constructor_type()? {
            return self.constructor(ty, line);
        }
        let Tok::Ident(name) = self.next() else { unreachable!() };
        if self.is("(") {
            return self.call(&name, line);
        }
        self.tall = 1;
        match self.lookup(&name) {
            Some(Sym::Var(id)) => {
                let id = *id;
                let v = &self.vars[id];
                if v.storage == Storage::Const {
                    if let Some(c) = &v.constant {
                        return Ok(Expr { ty: v.ty.clone(), kind: ExprKind::Lit(c.clone()), constant: true });
                    }
                }
                Ok(Expr { ty: v.ty.clone(), kind: ExprKind::Var(id), constant: false })
            }
            Some(Sym::Member(var, k)) => {
                let (var, k) = (*var, *k);
                self.grow(1)?;
                let Base::Struct(sd) = &self.vars[var].ty.base else { unreachable!() };
                let ty = sd.fields[k].1.clone();
                let base = Expr { ty: self.vars[var].ty.clone(), kind: ExprKind::Var(var), constant: false };
                Ok(Expr { ty, kind: ExprKind::Field(Box::new(base), k), constant: false })
            }
            Some(_) => err(line, format!("'{name}' is not a variable")),
            None => err(line, format!("unknown variable {name}: undeclared identifier")),
        }
    }

    fn constructor_type(&mut self) -> R<Option<Type>> {
        let Tok::Ident(w) = self.peek().clone() else { return Ok(None) };
        let base = match builtin_type(&w, self.version) {
            Some(t) => t,
            None => match self.lookup(&w) {
                Some(Sym::Struct(s)) => Type { base: Base::Struct(s.clone()), array: None },
                _ => return Ok(None),
            },
        };
        let line = self.line();
        self.next();
        if self.is("[") {
            if self.version < 300 {
                return err(line, "array constructors are not available in ESSL 1.00");
            }
            return self.array_suffix(base).map(Some);
        }
        if !self.is("(") {
            return err(line, format!("'{w}' type used as an expression"));
        }
        Ok(Some(base))
    }

    fn args(&mut self) -> R<Vec<Expr>> {
        self.expect("(")?;
        let mut args = Vec::new();
        if self.is_word("void") && matches!(self.peek_at(1), Tok::Punct(")")) {
            self.next();
        }
        let mut tallest = 0;
        while !self.is(")") {
            args.push(self.assignment(ExprCtx::Plain)?);
            tallest = tallest.max(self.tall);
            if !self.eat(",") {
                break;
            }
        }
        self.expect(")")?;
        // For the constructor or call these are the arguments of.
        self.grow(tallest)?;
        Ok(args)
    }

    fn constructor(&mut self, mut ty: Type, line: u32) -> R<Expr> {
        let args = self.args()?;
        if args.is_empty() {
            return err(line, "constructor needs arguments");
        }
        if ty.is_void() || ty.is_sampler() {
            return err(line, format!("cannot construct {ty}"));
        }
        // Constructors take their precision from their arguments; literals have none
        // (ESSL 1.00 §4.5.2), so `vec4(0.0)` needs no default precision.
        let constant = args.iter().all(|a| a.constant);
        if let Some(n) = ty.array {
            let elem = ty.element();
            if args.iter().any(|a| a.ty != elem) {
                return err(line, "array constructor argument type mismatch");
            }
            if n == 0 {
                ty = ty.with_array(args.len() as u32);
                value_cells(&ty, line)?;
            } else if args.len() != n as usize {
                return err(line, "array constructor needs one argument per element");
            }
            return Ok(Expr { ty, kind: ExprKind::Construct(args), constant });
        }
        if let Base::Struct(s) = &ty.base {
            if args.len() != s.fields.len() || args.iter().zip(&s.fields).any(|(a, (_, t))| a.ty != *t) {
                return err(line, format!("structure constructor for {} has wrong arguments", s.name));
            }
            return Ok(Expr { ty, kind: ExprKind::Construct(args), constant });
        }
        for a in &args {
            if a.ty.is_array() || a.ty.is_struct() || a.ty.is_sampler() || a.ty.is_void() {
                return err(line, format!("cannot construct {ty} from {}", a.ty));
            }
        }
        let want = ty.components();
        if args.len() == 1 {
            // Scalar broadcast, matrix-from-matrix, or truncation of a larger value.
            let a = &args[0].ty;
            if !a.is_scalar() && !(ty.is_matrix() && a.is_matrix()) && a.components() < want {
                return err(line, format!("not enough data for {ty} constructor"));
            }
            if ty.is_matrix() && a.is_vector() && a.components() != want {
                return err(line, format!("cannot construct {ty} from {a}"));
            }
            return Ok(Expr { ty, kind: ExprKind::Construct(args), constant });
        }
        if ty.is_matrix() && args.iter().any(|a| a.ty.is_matrix()) {
            return err(line, "matrix constructed from a matrix takes one argument");
        }
        let mut have = 0;
        for (i, a) in args.iter().enumerate() {
            if have >= want {
                return err(line, format!("too many arguments to {ty} constructor"));
            }
            have += a.ty.components();
            let _ = i;
        }
        if have < want {
            return err(line, format!("not enough data for {ty} constructor"));
        }
        Ok(Expr { ty, kind: ExprKind::Construct(args), constant })
    }

    fn call(&mut self, name: &str, line: u32) -> R<Expr> {
        let args = self.args()?;
        let types: Vec<Type> = args.iter().map(|a| a.ty.clone()).collect();
        // User functions shadow nothing: built-ins cannot be redeclared, so look there second.
        match self.lookup(name).cloned() {
            Some(Sym::Funcs(ids)) => {
                let Some(id) = ids.iter().copied().find(|id| {
                    let f = &self.funcs[*id];
                    f.params.len() == types.len() && f.params.iter().zip(&types).all(|((v, _), t)| self.vars[*v].ty == *t)
                }) else {
                    return err(line, format!("no matching overload for '{name}'"));
                };
                for (arg, (p, dir)) in args.iter().zip(self.funcs[id].params.clone()) {
                    if dir != ParamDir::In {
                        self.check_lvalue(arg, line).map_err(|_| format!("ERROR: 0:{line}: argument for out parameter of '{name}' must be an l-value"))?;
                    }
                    let _ = p;
                }
                if let Some(cur) = self.current_fn {
                    self.calls[cur].push(id);
                } else {
                    return err(line, "function calls are not allowed in global initializers");
                }
                let ret = self.funcs[id].ret.clone();
                Ok(Expr { ty: ret, kind: ExprKind::Call(id, args), constant: false })
            }
            Some(Sym::Var(_)) | Some(Sym::Struct(_)) | Some(Sym::Member(..)) => err(line, format!("'{name}' is not a callable function")),
            None => match builtins::resolve(name, &types, self.version, self.vertex, self.ext) {
                Some(Ok((b, ret))) => {
                    if b == Builtin::Modf {
                        self.check_lvalue(&args[1], line)?;
                    }
                    let constant = args.iter().all(|a| a.constant)
                        && !matches!(b, Builtin::Texture(_) | Builtin::TextureSize | Builtin::TexelFetch | Builtin::TexelFetchOffset | Builtin::Dfdx | Builtin::Dfdy | Builtin::Fwidth | Builtin::Modf);
                    let offset = match b {
                        // Keep the existing software compiler's verdict for
                        // biased lookups. The driver needs the literal offset
                        // itself checked, including when a bias follows it.
                        Builtin::Texture(t) if t.offset && t.bias && !self.limits.for_translation => args.last(),
                        Builtin::Texture(t) => t.offset_argument().and_then(|i| args.get(i)),
                        Builtin::TexelFetchOffset => args.get(3),
                        _ => None,
                    };
                    if let Some(off) = offset {
                        if !off.constant {
                            return err(line, "texel offset must be a constant expression");
                        }
                        if let Some(v) = (self.fold)(&self.vars, off) {
                            if v.iter().any(|c| !(-8..=7).contains(&(*c as i32))) {
                                return err(line, "texel offset out of range");
                            }
                        }
                    }
                    Ok(Expr { ty: ret, kind: ExprKind::Builtin(b, args), constant })
                }
                Some(Err(e)) => err(line, e),
                None => err(line, format!("'{name}' no matching overloaded function found")),
            },
        }
    }
}

#[derive(Clone, Copy)]
enum ExprCtx {
    Plain,
}

#[derive(Default)]
struct Quals {
    storage: Storage,
    invariant: bool,
    interp: Option<bool>,
    centroid: bool,
    layout: Option<u32>,
    block_layout: bool,
    row_major: Option<bool>,
}

impl Default for Storage {
    fn default() -> Self {
        Storage::Plain
    }
}

impl Quals {
    fn set(&mut self, s: Storage, line: u32) -> R<()> {
        if self.storage != Storage::Plain {
            return err(line, "more than one storage qualifier");
        }
        self.storage = s;
        Ok(())
    }
}

fn params_unnamed(f: &Function, vars: &[Var]) -> bool {
    f.params.iter().any(|(v, _)| vars[*v].name.is_empty())
}

fn is_qualifier(w: &str) -> bool {
    matches!(w, "const" | "uniform" | "attribute" | "varying" | "in" | "out" | "inout" | "flat" | "smooth" | "centroid" | "layout" | "lowp" | "mediump" | "highp" | "precision" | "struct")
}

fn is_keyword(w: &str, version: u32) -> bool {
    const K: &[&str] = &[
        "attribute", "const", "uniform", "varying", "break", "continue", "do", "for", "while", "if", "else", "in", "out", "inout",
        "true", "false", "lowp", "mediump", "highp", "precision", "invariant", "discard", "return", "struct", "void",
    ];
    const K3: &[&str] = &["layout", "centroid", "flat", "smooth", "switch", "case", "default"];
    K.contains(&w) || (version >= 300 && K3.contains(&w))
}

fn is_builtin_name(name: &str, version: u32) -> bool {
    const NAMES: &[&str] = &[
        "radians", "degrees", "sin", "cos", "tan", "asin", "acos", "atan", "pow", "exp", "log", "exp2", "log2", "sqrt", "inversesqrt",
        "abs", "sign", "floor", "ceil", "fract", "mod", "min", "max", "clamp", "mix", "step", "smoothstep", "length", "distance",
        "dot", "cross", "normalize", "faceforward", "reflect", "refract", "matrixCompMult", "lessThan", "lessThanEqual",
        "greaterThan", "greaterThanEqual", "equal", "notEqual", "any", "all", "not", "texture2D", "texture2DProj",
        "texture2DLod", "texture2DProjLod", "textureCube", "textureCubeLod",
    ];
    const NAMES3: &[&str] = &[
        "sinh", "cosh", "tanh", "asinh", "acosh", "atanh", "trunc", "round", "roundEven", "modf", "isnan", "isinf",
        "floatBitsToInt", "floatBitsToUint", "intBitsToFloat", "uintBitsToFloat", "packSnorm2x16", "unpackSnorm2x16",
        "packUnorm2x16", "unpackUnorm2x16", "packHalf2x16", "unpackHalf2x16", "outerProduct", "transpose", "determinant",
        "inverse", "texture", "textureProj", "textureLod", "textureOffset", "texelFetch", "texelFetchOffset",
        "textureProjOffset", "textureLodOffset", "textureProjLod", "textureProjLodOffset", "textureGrad",
        "textureGradOffset", "textureProjGrad", "textureProjGradOffset", "textureSize", "dFdx", "dFdy", "fwidth",
    ];
    NAMES.contains(&name) || (version >= 300 && NAMES3.contains(&name))
}
