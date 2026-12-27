//! Lowers the typed tree to [`ir::Program`].
use super::ast::*;
use super::builtins::Builtin;
use super::front::{Module, MAX_SOFTWARE_CELLS};
use super::ir::*;
use super::types::{Base, Scalar, Type};

/// Where an l-value lives: a static base plus an optional runtime cell offset
/// and an optional swizzle of the final vector.
#[derive(Clone)]
struct Place {
    base: Addr,
    off: Option<Addr>,
    comps: Option<([u8; 4], u8)>,
    ty: Type,
}

type R<T> = Result<T, &'static str>;

pub(crate) struct Gen<'a> {
    vars: &'a [Var],
    funcs: &'a [Function],
    code: Vec<Op>,
    mem: Vec<u32>,
    var_addr: Vec<Addr>,
    fn_entry: Vec<Option<u32>>,
    fn_ret: Vec<Addr>,
    /// Call sites to patch once every function has an address.
    calls: Vec<(usize, FnId)>,
    breaks: Vec<Vec<usize>>,
    continues: Vec<Vec<usize>>,
    ret_addr: Option<Addr>,
    temps: Addr,
    /// Where each long literal of the tree is held.
    literals: std::collections::HashMap<usize, Addr>,
    /// Per-component scalar kinds stored in comparison instructions.
    comparison_cells: usize,
    /// Cells the stage may have.
    most: usize,
}

pub(crate) fn generate(m: &Module, most: usize) -> R<Program> {
    let mut g = Gen::new(&m.vars, &m.funcs, most)?;
    // Prelude: global initializers, then main; Halt ends the invocation.
    let entry = g.code.len() as u32;
    for s in &m.globals {
        g.stmt(s)?;
    }
    g.calls.push((g.code.len(), m.main));
    g.code.push(Op::Call(0));
    g.code.push(Op::Halt);
    for (id, f) in m.funcs.iter().enumerate() {
        if let Some(body) = &f.body {
            g.fn_entry[id] = Some(g.code.len() as u32);
            g.ret_addr = Some(g.fn_ret[id]);
            for s in body {
                g.stmt(s)?;
            }
            g.code.push(Op::Ret);
        }
    }
    for (at, f) in std::mem::take(&mut g.calls) {
        if let Op::Call(t) = &mut g.code[at] {
            *t = g.fn_entry[f].unwrap_or(0);
        }
    }
    let mut p = Program { code: g.code, init: g.mem, entry, var_addr: g.var_addr, temps: g.temps };
    super::opt::optimize(&mut p);
    Ok(p)
}

/// Compiles a single constant expression; the result is at the returned address.
pub(crate) fn generate_expr(vars: &[Var], e: &Expr) -> R<(Program, Addr)> {
    let mut g = Gen::new(vars, &[], MAX_SOFTWARE_CELLS)?;
    let a = g.expr(e)?;
    g.code.push(Op::Halt);
    Ok((Program { code: g.code, init: g.mem, entry: 0, var_addr: g.var_addr, temps: g.temps }, a))
}

fn kind(t: &Type) -> Scalar {
    t.scalar_kind().unwrap_or(Scalar::Float)
}

/// Scalar kind of every cell of a type, for whole-value comparison.
fn cell_kinds(t: &Type, out: &mut Vec<Scalar>) {
    for _ in 0..t.array.unwrap_or(1) {
        match &t.base {
            Base::Vector(s, n) => out.extend(std::iter::repeat_n(*s, *n as usize)),
            Base::Matrix(c, r) => out.extend(std::iter::repeat_n(Scalar::Float, (*c * *r) as usize)),
            Base::Struct(s) => s.fields.iter().for_each(|(_, f)| cell_kinds(f, out)),
            Base::Sampler { .. } => out.push(Scalar::Int),
            Base::Void => {}
        }
    }
}

impl<'a> Gen<'a> {
    fn new(vars: &'a [Var], funcs: &'a [Function], most: usize) -> R<Self> {
        let mut g = Gen {
            vars,
            funcs,
            code: Vec::new(),
            mem: Vec::new(),
            var_addr: Vec::new(),
            fn_entry: vec![None; funcs.len()],
            fn_ret: Vec::new(),
            calls: Vec::new(),
            breaks: Vec::new(),
            continues: Vec::new(),
            ret_addr: None,
            temps: 0,
            literals: Default::default(),
            comparison_cells: 0,
            most,
        };
        for v in vars {
            let a = g.alloc(v.ty.cells().max(1))?;
            if let Some(c) = &v.constant {
                g.mem[a as usize..a as usize + c.len()].copy_from_slice(c);
            }
            g.var_addr.push(a);
        }
        for f in funcs {
            let a = g.alloc(f.ret.cells().max(1))?;
            g.fn_ret.push(a);
        }
        g.temps = g.mem.len() as Addr;
        Ok(g)
    }

    fn alloc(&mut self, n: usize) -> R<Addr> {
        let a = self.mem.len();
        if n > self.most - a {
            return Err("shader stage exceeds the cell limit");
        }
        self.mem.try_reserve(n).map_err(|_| "could not allocate shader memory")?;
        self.mem.resize(a + n, 0);
        Ok(a as Addr)
    }
    fn emit(&mut self, op: Op) -> usize {
        self.code.push(op);
        self.code.len() - 1
    }
    fn here(&self) -> u32 {
        self.code.len() as u32
    }
    fn patch(&mut self, at: usize, to: u32) {
        match &mut self.code[at] {
            Op::Jmp(t) | Op::Jz(_, t) | Op::Jnz(_, t) => *t = to,
            _ => unreachable!("patching a non-jump"),
        }
    }
    fn constant(&mut self, cells: &[u32]) -> R<Addr> {
        let a = self.alloc(cells.len().max(1))?;
        self.mem[a as usize..a as usize + cells.len()].copy_from_slice(cells);
        Ok(a)
    }
    /// A value of the page's. One that is long is held once however often it is
    /// named: nothing writes into a literal.
    fn literal(&mut self, cells: &std::sync::Arc<Vec<u32>>) -> R<Addr> {
        if cells.len() <= 16 {
            return self.constant(cells);
        }
        let key = std::sync::Arc::as_ptr(cells) as usize;
        if let Some(at) = self.literals.get(&key) {
            return Ok(*at);
        }
        let at = self.constant(cells)?;
        self.literals.insert(key, at);
        Ok(at)
    }
    fn one(&mut self, k: Scalar) -> R<Addr> {
        let c = match k {
            Scalar::Float => 1f32.to_bits(),
            _ => 1,
        };
        self.constant(&[c])
    }

    // ------------------------------------------------------------- statements
    fn stmt(&mut self, s: &Stmt) -> R<()> {
        match s {
            Stmt::Expr(e) => {
                self.expr(e)?;
            }
            Stmt::Decl(id, init) => {
                if let Some(e) = init {
                    let src = self.expr(e)?;
                    let dst = self.var_addr[*id];
                    if src != dst {
                        self.emit(Op::Copy { dst, src, n: e.ty.cells() as u32 });
                    }
                }
            }
            Stmt::CondDecl(..) => unreachable!("condition declarations are handled by loops"),
            Stmt::Block(b) => b.iter().try_for_each(|s| self.stmt(s))?,
            Stmt::If(c, yes, no) => {
                let ca = self.expr(c)?;
                let jz = self.emit(Op::Jz(ca, 0));
                self.stmt(yes)?;
                if let Some(no) = no {
                    let jmp = self.emit(Op::Jmp(0));
                    let else_at = self.here();
                    self.patch(jz, else_at);
                    self.stmt(no)?;
                    let end = self.here();
                    self.patch(jmp, end);
                } else {
                    let end = self.here();
                    self.patch(jz, end);
                }
            }
            Stmt::For(init, cond, step, body) => {
                if let Some(i) = init {
                    self.stmt(i)?;
                }
                let top = self.here();
                let exit = cond.as_ref().map(|c| self.cond_jump(c)).transpose()?;
                self.loop_body(body)?;
                let cont = self.here();
                if let Some(st) = step {
                    self.expr(st)?;
                }
                self.emit(Op::Jmp(top));
                let end = self.here();
                self.end_loop(cont, end);
                if let Some(x) = exit {
                    self.patch(x, end);
                }
            }
            Stmt::While(cond, body) => {
                let top = self.here();
                let exit = self.cond_jump(cond)?;
                self.loop_body(body)?;
                self.emit(Op::Jmp(top));
                let end = self.here();
                self.end_loop(top, end);
                self.patch(exit, end);
            }
            Stmt::DoWhile(body, cond) => {
                let top = self.here();
                self.loop_body(body)?;
                let cont = self.here();
                let c = self.expr(cond)?;
                self.emit(Op::Jnz(c, top));
                let end = self.here();
                self.end_loop(cont, end);
            }
            Stmt::Switch(sel, cases) => {
                let s = self.expr(sel)?;
                let dispatch = self.emit(Op::Halt);
                self.breaks.push(Vec::new());
                let mut targets = Vec::new();
                let mut default = None;
                for (label, body) in cases {
                    let at = self.here();
                    match label {
                        Some(v) => targets.push((*v, at)),
                        None => default = Some(at),
                    }
                    body.iter().try_for_each(|s| self.stmt(s))?;
                }
                let end = self.here();
                for b in self.breaks.pop().unwrap() {
                    self.patch(b, end);
                }
                self.code[dispatch] = Op::Switch { sel: s, unsigned: sel.ty == Type::uint(), cases: targets.into(), default: default.unwrap_or(end) };
            }
            Stmt::Break => {
                let j = self.emit(Op::Jmp(0));
                self.breaks.last_mut().expect("break outside a loop").push(j);
            }
            Stmt::Continue => {
                let j = self.emit(Op::Jmp(0));
                self.continues.last_mut().expect("continue outside a loop").push(j);
            }
            Stmt::Return(v) => {
                if let (Some(e), Some(r)) = (v, self.ret_addr) {
                    let a = self.expr(e)?;
                    self.emit(Op::Copy { dst: r, src: a, n: e.ty.cells() as u32 });
                }
                self.emit(Op::Ret);
            }
            Stmt::Discard => {
                self.emit(Op::Discard);
            }
        }
        Ok(())
    }

    /// Evaluates a loop condition and returns the exit jump to patch.
    fn cond_jump(&mut self, c: &Stmt) -> R<usize> {
        let a = match c {
            Stmt::Expr(e) => self.expr(e)?,
            Stmt::CondDecl(id, e) => {
                let src = self.expr(e)?;
                let dst = self.var_addr[*id];
                self.emit(Op::Copy { dst, src, n: 1 });
                dst
            }
            _ => unreachable!(),
        };
        Ok(self.emit(Op::Jz(a, 0)))
    }
    fn loop_body(&mut self, body: &Stmt) -> R<()> {
        self.breaks.push(Vec::new());
        self.continues.push(Vec::new());
        self.stmt(body)
    }
    fn end_loop(&mut self, cont: u32, end: u32) {
        for c in self.continues.pop().unwrap() {
            self.patch(c, cont);
        }
        for b in self.breaks.pop().unwrap() {
            self.patch(b, end);
        }
    }

    // ------------------------------------------------------------- places
    fn place(&mut self, e: &Expr) -> R<Place> {
        Ok(match &e.kind {
            ExprKind::Var(id) => Place { base: self.var_addr[*id], off: None, comps: None, ty: e.ty.clone() },
            ExprKind::Index(b, i) => {
                let mut p = self.place(b)?;
                let (stride, len) = Self::index_shape(&b.ty);
                self.index_place(&mut p, i, stride, len)?;
                p.ty = e.ty.clone();
                p
            }
            ExprKind::Field(b, f) => {
                let mut p = self.place(b)?;
                let Base::Struct(s) = &b.ty.base else { unreachable!() };
                let off: usize = s.fields[..*f].iter().map(|(_, t)| t.cells()).sum();
                p.base += off as Addr;
                p.ty = e.ty.clone();
                p
            }
            ExprKind::Swizzle(b, comps) => {
                let mut p = self.place(b)?;
                let mut c = [0u8; 4];
                match p.comps {
                    // Swizzle of a swizzle composes.
                    Some((outer, _)) => comps.iter().enumerate().for_each(|(i, x)| c[i] = outer[*x as usize]),
                    None => c[..comps.len()].copy_from_slice(comps),
                }
                p.comps = Some((c, comps.len() as u8));
                p.ty = e.ty.clone();
                p
            }
            // Non-l-value expressions used as a base for indexing/field reads.
            _ => {
                let a = self.expr(e)?;
                Place { base: a, off: None, comps: None, ty: e.ty.clone() }
            }
        })
    }

    fn index_shape(t: &Type) -> (u32, u32) {
        if let Some(n) = t.array {
            (t.element().cells() as u32, n)
        } else {
            match t.base {
                Base::Vector(_, n) => (1, n as u32),
                Base::Matrix(c, r) => (r as u32, c as u32),
                _ => (1, 1),
            }
        }
    }

    fn index_place(&mut self, p: &mut Place, i: &Expr, stride: u32, len: u32) -> R<()> {
        if let ExprKind::Lit(c) = &i.kind {
            let v = if i.ty == Type::uint() { c[0] as i64 } else { c[0] as i32 as i64 };
            let v = v.clamp(0, len as i64 - 1) as u32;
            match p.comps {
                Some((comps, _)) => {
                    // Indexing a swizzle selects one of its components.
                    p.comps = Some(([comps[v as usize], 0, 0, 0], 1));
                }
                None => p.base += v * stride,
            }
            return Ok(());
        }
        let idx = self.expr(i)?;
        if let Some((comps, n)) = p.comps {
            // Dynamic index into a swizzled vector: gather to a temp and index that.
            let tmp = self.alloc(n as usize)?;
            self.emit(Op::Load { dst: tmp, base: p.base, off: p.off, n: n as u32, comps: Some((comps, n)) });
            *p = Place { base: tmp, off: None, comps: None, ty: p.ty.clone() };
        }
        match p.off {
            Some(acc) => {
                self.emit(Op::Index { acc, idx, stride, len, unsigned: i.ty == Type::uint(), first: false });
            }
            None => {
                let acc = self.alloc(1)?;
                self.emit(Op::Index { acc, idx, stride, len, unsigned: i.ty == Type::uint(), first: true });
                p.off = Some(acc);
            }
        }
        Ok(())
    }

    fn load(&mut self, p: &Place) -> R<Addr> {
        if p.off.is_none() && p.comps.is_none() {
            return Ok(p.base);
        }
        let n = p.ty.cells();
        let dst = self.alloc(n)?;
        self.emit(Op::Load { dst, base: p.base, off: p.off, n: n as u32, comps: p.comps });
        Ok(dst)
    }
    fn store(&mut self, p: &Place, src: Addr) {
        let n = p.ty.cells() as u32;
        if p.off.is_none() && p.comps.is_none() {
            if p.base != src {
                self.emit(Op::Copy { dst: p.base, src, n });
            }
            return;
        }
        self.emit(Op::Store { base: p.base, off: p.off, src, n, comps: p.comps });
    }

    // ------------------------------------------------------------- expressions
    /// Evaluates `e` and returns the address of its value.
    pub(crate) fn expr(&mut self, e: &Expr) -> R<Addr> {
        Ok(match &e.kind {
            ExprKind::Lit(c) => self.literal(c)?,
            ExprKind::Var(id) => self.var_addr[*id],
            ExprKind::Index(..) | ExprKind::Field(..) | ExprKind::Swizzle(..) => {
                let p = self.place(e)?;
                self.load(&p)?
            }
            ExprKind::Unary(op, a) => {
                let x = self.expr(a)?;
                let n = a.ty.cells() as u32;
                let dst = self.alloc(n as usize)?;
                match op {
                    UnOp::Neg => self.emit(Op::Neg { k: kind(&a.ty), dst, a: x, n }),
                    UnOp::Not => self.emit(Op::Not { dst, a: x }),
                    UnOp::BitNot => self.emit(Op::BitNot { dst, a: x, n }),
                };
                dst
            }
            ExprKind::Binary(op, a, b) => {
                let (x, y) = (self.expr(a)?, self.expr(b)?);
                self.binary(*op, &a.ty, x, &b.ty, y, &e.ty)?
            }
            ExprKind::Logical(and, a, b) => {
                let dst = self.alloc(1)?;
                let x = self.expr(a)?;
                self.emit(Op::Copy { dst, src: x, n: 1 });
                let j = if *and { self.emit(Op::Jz(dst, 0)) } else { self.emit(Op::Jnz(dst, 0)) };
                let y = self.expr(b)?;
                self.emit(Op::Copy { dst, src: y, n: 1 });
                let end = self.here();
                self.patch(j, end);
                dst
            }
            ExprKind::Ternary(c, a, b) => {
                let n = e.ty.cells() as u32;
                let dst = self.alloc(n as usize)?;
                let ca = self.expr(c)?;
                let jz = self.emit(Op::Jz(ca, 0));
                let x = self.expr(a)?;
                self.emit(Op::Copy { dst, src: x, n });
                let jmp = self.emit(Op::Jmp(0));
                let else_at = self.here();
                self.patch(jz, else_at);
                let y = self.expr(b)?;
                self.emit(Op::Copy { dst, src: y, n });
                let end = self.here();
                self.patch(jmp, end);
                dst
            }
            ExprKind::Assign(op, lhs, rhs) => {
                let p = self.place(lhs)?;
                let r = self.expr(rhs)?;
                let v = match op {
                    None => r,
                    Some(op) => {
                        let cur = self.load(&p)?;
                        let cur = if cur == p.base && p.off.is_none() {
                            // Copy so the arithmetic does not alias its destination.
                            let t = self.alloc(lhs.ty.cells())?;
                            self.emit(Op::Copy { dst: t, src: cur, n: lhs.ty.cells() as u32 });
                            t
                        } else {
                            cur
                        };
                        self.binary(*op, &lhs.ty, cur, &rhs.ty, r, &lhs.ty)?
                    }
                };
                self.store(&p, v);
                v
            }
            ExprKind::IncDec(prefix, inc, t) => {
                let p = self.place(t)?;
                let n = t.ty.cells();
                let cur = self.load(&p)?;
                let old = self.alloc(n)?;
                self.emit(Op::Copy { dst: old, src: cur, n: n as u32 });
                let k = kind(&t.ty);
                let one = self.one(k)?;
                let new = self.alloc(n)?;
                let op = if *inc { AOp::Add } else { AOp::Sub };
                self.emit(Op::Arith { op, k, dst: new, a: old, b: one, n: n as u32, sa: false, sb: true });
                self.store(&p, new);
                if *prefix { new } else { old }
            }
            ExprKind::Construct(args) => self.construct(&e.ty, args)?,
            ExprKind::Call(f, args) => self.call(*f, args)?,
            ExprKind::Builtin(b, args) => self.builtin(*b, args, &e.ty)?,
            ExprKind::Comma(a, b) => {
                self.expr(a)?;
                self.expr(b)?
            }
        })
    }

    fn binary(&mut self, op: BinOp, ta: &Type, x: Addr, tb: &Type, y: Addr, ty: &Type) -> R<Addr> {
        use BinOp::*;
        let dst = self.alloc(ty.cells().max(1))?;
        let k = kind(ta);
        let aop = match op {
            Add => AOp::Add,
            Sub => AOp::Sub,
            Mul => AOp::Mul,
            Div => AOp::Div,
            Mod => AOp::Mod,
            Shl => AOp::Shl,
            Shr => AOp::Shr,
            And => AOp::And,
            Or => AOp::Or,
            Xor => AOp::Xor,
            Lt | Le | Gt | Ge => {
                let c = match op {
                    Lt => COp::Lt,
                    Le => COp::Le,
                    Gt => COp::Gt,
                    _ => COp::Ge,
                };
                self.emit(Op::Cmp { op: c, k, dst, a: x, b: y });
                return Ok(dst);
            }
            Eq | Ne => {
                let n = ta.cells();
                if n > self.most - self.comparison_cells {
                    return Err("shader comparisons exceed the cell limit");
                }
                self.comparison_cells += n;
                let mut kinds = Vec::with_capacity(n);
                cell_kinds(ta, &mut kinds);
                self.emit(Op::Eq { dst, a: x, b: y, kinds: kinds.into(), ne: op == Ne });
                return Ok(dst);
            }
            LogicalXor => {
                self.emit(Op::LogicalXor { dst, a: x, b: y });
                return Ok(dst);
            }
        };
        if op == Mul && (ta.is_matrix() || tb.is_matrix()) && !(ta.is_scalar() || tb.is_scalar()) {
            let shape = |t: &Type, left: bool| -> (u8, u8) {
                match t.base {
                    Base::Matrix(c, r) => (r, c),
                    Base::Vector(_, n) => if left { (1, n) } else { (n, 1) },
                    _ => (1, 1),
                }
            };
            let (r, k1) = shape(ta, true);
            let (_, c) = shape(tb, false);
            self.emit(Op::MatMul { dst, a: x, b: y, r, k: k1, c });
            return Ok(dst);
        }
        let n = ty.cells() as u32;
        let sa = ta.is_scalar() && !ty.is_scalar();
        let sb = tb.is_scalar() && !ty.is_scalar() && !matches!(op, Shl | Shr if ta.is_scalar());
        let k = if matches!(op, Shl | Shr) { kind(ta) } else { k };
        self.emit(Op::Arith { op: aop, k, dst, a: x, b: y, n, sa, sb });
        Ok(dst)
    }

    fn construct(&mut self, ty: &Type, args: &[Expr]) -> R<Addr> {
        let dst = self.alloc(ty.cells().max(1))?;
        if ty.is_array() || ty.is_struct() {
            let mut at = dst;
            for a in args {
                let v = self.expr(a)?;
                let n = a.ty.cells() as u32;
                self.emit(Op::Copy { dst: at, src: v, n });
                at += n;
            }
            return Ok(dst);
        }
        let to = kind(ty);
        let want = ty.components() as u32;
        if args.len() == 1 {
            let a = &args[0];
            let v = self.expr(a)?;
            let from = kind(&a.ty);
            if a.ty.is_scalar() {
                if ty.is_matrix() {
                    let f = self.alloc(1)?;
                    self.emit(Op::Conv { dst: f, src: v, n: 1, from, to: Scalar::Float, splat: false });
                    let Base::Matrix(c, r) = ty.base else { unreachable!() };
                    self.emit(Op::MatDiag { dst, src: f, c, r });
                } else {
                    self.emit(Op::Conv { dst, src: v, n: want, from, to, splat: true });
                }
                return Ok(dst);
            }
            if let (Base::Matrix(sc, sr), Base::Matrix(dc, dr)) = (&a.ty.base, &ty.base) {
                self.emit(Op::MatResize { dst, src: v, sc: *sc, sr: *sr, dc: *dc, dr: *dr });
                return Ok(dst);
            }
            self.emit(Op::Conv { dst, src: v, n: want, from, to, splat: false });
            return Ok(dst);
        }
        let mut at = 0u32;
        for a in args {
            if at >= want {
                break;
            }
            let v = self.expr(a)?;
            let n = (a.ty.components() as u32).min(want - at);
            self.emit(Op::Conv { dst: dst + at, src: v, n, from: kind(&a.ty), to, splat: false });
            at += n;
        }
        Ok(dst)
    }

    fn call(&mut self, f: FnId, args: &[Expr]) -> R<Addr> {
        let func = &self.funcs[f];
        let params = func.params.clone();
        let ret_ty = func.ret.clone();
        // Evaluate all arguments (and out-argument places) before copying in.
        let mut places = Vec::new();
        let mut values = Vec::new();
        for (a, (_, dir)) in args.iter().zip(&params) {
            match dir {
                ParamDir::In => {
                    values.push(Some(self.expr(a)?));
                    places.push(None);
                }
                ParamDir::Out => {
                    values.push(None);
                    places.push(Some(self.place(a)?));
                }
                ParamDir::InOut => {
                    let p = self.place(a)?;
                    values.push(Some(self.load(&p)?));
                    places.push(Some(p));
                }
            }
        }
        for ((v, (id, _)), a) in values.iter().zip(&params).zip(args) {
            if let Some(v) = v {
                let dst = self.var_addr[*id];
                self.emit(Op::Copy { dst, src: *v, n: a.ty.cells() as u32 });
            }
        }
        let at = self.emit(Op::Call(0));
        self.calls.push((at, f));
        for (p, (id, _)) in places.iter().zip(&params) {
            if let Some(p) = p {
                let src = self.var_addr[*id];
                self.store(p, src);
            }
        }
        // Copy the return value so nested calls do not overwrite it.
        let n = ret_ty.cells();
        if n == 0 {
            return self.alloc(1);
        }
        let dst = self.alloc(n)?;
        self.emit(Op::Copy { dst, src: self.fn_ret[f], n: n as u32 });
        Ok(dst)
    }

    fn builtin(&mut self, b: Builtin, args: &[Expr], ret: &Type) -> R<Addr> {
        let dst = self.alloc(ret.cells().max(1))?;
        let vals = args.iter().map(|a| Ok((self.expr(a)?, a.ty.clone()))).collect::<R<Vec<_>>>()?;
        match b {
            Builtin::Texture(_) | Builtin::TextureSize | Builtin::TexelFetch | Builtin::TexelFetchOffset => {
                let (result, shadow) = match &args[0].ty.base {
                    Base::Sampler { result, shadow, .. } => (*result, *shadow),
                    _ => (Scalar::Float, false),
                };
                let t = match b {
                    Builtin::Texture(t) => t,
                    _ => super::builtins::Tex { proj: false, lod: false, bias: false, grad: false, offset: b == Builtin::TexelFetchOffset },
                };
                self.emit(Op::Tex { t, b, dst, args: vals.into(), result, shadow });
            }
            Builtin::Modf => {
                self.emit(Op::Call1 { b, dst, args: vals[..1].to_vec().into(), ret: ret.clone() });
                // The whole part goes to the out argument.
                let whole = self.alloc(ret.cells())?;
                self.emit(Op::Call1 { b: Builtin::Trunc, dst: whole, args: vals[..1].to_vec().into(), ret: ret.clone() });
                let p = self.place(&args[1])?;
                self.store(&p, whole);
            }
            _ => {
                self.emit(Op::Call1 { b, dst, args: vals.into(), ret: ret.clone() });
            }
        }
        Ok(dst)
    }
}
