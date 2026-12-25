//! Whether a run of a shader can see what an earlier run left in its memory.
//!
//! A vertex shader's memory is not reset between vertices, so a shader that
//! reads a variable before writing it sees the value of the vertex before. A
//! shader that provably never does gives each vertex the same outputs wherever
//! and however often it is run.
//!
//! The proof is a must-write analysis over the bytecode, and errs towards "it
//! carries": a cell that any instruction may write must have been written on
//! every path before it is read, and so must the outputs before the run ends.
use super::builtins::Builtin;
use super::ir::{Op, Program};
use std::collections::HashMap;

#[derive(Clone, PartialEq)]
struct Cells(Vec<u64>);

impl Cells {
    fn none(n: usize) -> Cells {
        Cells(vec![0; n.div_ceil(64)])
    }
    fn set(&mut self, at: usize) {
        if let Some(w) = self.0.get_mut(at / 64) {
            *w |= 1 << (at % 64);
        }
    }
    fn has(&self, at: usize) -> bool {
        self.0.get(at / 64).is_some_and(|w| w & (1 << (at % 64)) != 0)
    }
    fn union(&mut self, o: &Cells) {
        self.0.iter_mut().zip(&o.0).for_each(|(a, b)| *a |= b);
    }
    /// Keeps what is in both; whether that dropped anything.
    fn meet(&mut self, o: &Cells) -> bool {
        let mut changed = false;
        for (a, b) in self.0.iter_mut().zip(&o.0) {
            changed |= *a & b != *a;
            *a &= b;
        }
        changed
    }
}

/// The cells one instruction reads, those it certainly writes and those it may.
#[derive(Default)]
struct Access {
    reads: Vec<usize>,
    writes: Vec<usize>,
    may: Vec<usize>,
}

fn range(v: &mut Vec<usize>, at: u32, n: usize) {
    v.extend(at as usize..at as usize + n);
}

/// `None` when the instruction addresses memory the analysis cannot bound.
fn access(op: &Op, offsets: &HashMap<u32, usize>) -> Option<Access> {
    let mut a = Access::default();
    match op {
        Op::Copy { dst, src, n } => {
            range(&mut a.reads, *src, *n as usize);
            range(&mut a.writes, *dst, *n as usize);
        }
        Op::Conv { dst, src, n, splat, .. } => {
            range(&mut a.reads, *src, if *splat { 1 } else { *n as usize });
            range(&mut a.writes, *dst, *n as usize);
        }
        Op::Swz { dst, src, comps, n } => {
            a.reads.extend(comps[..*n as usize].iter().map(|c| *src as usize + *c as usize));
            range(&mut a.writes, *dst, *n as usize);
        }
        Op::Arith { dst, a: x, b: y, n, sa, sb, .. } => {
            range(&mut a.reads, *x, if *sa { 1 } else { *n as usize });
            range(&mut a.reads, *y, if *sb { 1 } else { *n as usize });
            range(&mut a.writes, *dst, *n as usize);
        }
        Op::Neg { dst, a: x, n, .. } | Op::BitNot { dst, a: x, n } => {
            range(&mut a.reads, *x, *n as usize);
            range(&mut a.writes, *dst, *n as usize);
        }
        Op::Not { dst, a: x } => {
            range(&mut a.reads, *x, 1);
            range(&mut a.writes, *dst, 1);
        }
        Op::Cmp { dst, a: x, b: y, .. } | Op::LogicalXor { dst, a: x, b: y } => {
            range(&mut a.reads, *x, 1);
            range(&mut a.reads, *y, 1);
            range(&mut a.writes, *dst, 1);
        }
        Op::Eq { dst, a: x, b: y, kinds, .. } => {
            range(&mut a.reads, *x, kinds.len());
            range(&mut a.reads, *y, kinds.len());
            range(&mut a.writes, *dst, 1);
        }
        Op::MatMul { dst, a: x, b: y, r, k, c } => {
            range(&mut a.reads, *x, *r as usize * *k as usize);
            range(&mut a.reads, *y, *k as usize * *c as usize);
            range(&mut a.writes, *dst, *r as usize * *c as usize);
        }
        Op::MatResize { dst, src, sc, sr, dc, dr } => {
            range(&mut a.reads, *src, *sc as usize * *sr as usize);
            range(&mut a.writes, *dst, *dc as usize * *dr as usize);
        }
        Op::MatDiag { dst, src, c, r } => {
            range(&mut a.reads, *src, 1);
            range(&mut a.writes, *dst, *c as usize * *r as usize);
        }
        Op::Call1 { dst, args, ret, .. } => {
            args.iter().for_each(|(at, t)| range(&mut a.reads, *at, t.cells()));
            range(&mut a.writes, *dst, ret.cells());
        }
        Op::Tex { b, dst, args, shadow, .. } => {
            args.iter().for_each(|(at, t)| range(&mut a.reads, *at, t.cells()));
            // (At least this many: a `textureSize` of a volume writes more.)
            let n = if *b == Builtin::TextureSize { 2 } else if *shadow { 1 } else { 4 };
            range(&mut a.writes, *dst, n);
        }
        Op::Index { acc, idx, first, .. } => {
            range(&mut a.reads, *idx, 1);
            if !*first {
                range(&mut a.reads, *acc, 1);
            }
            range(&mut a.writes, *acc, 1);
        }
        Op::Load { dst, base, off, n, comps } => {
            let reach = match off {
                Some(o) => {
                    range(&mut a.reads, *o, 1);
                    *offsets.get(o)?
                }
                None => 0,
            };
            let count = match comps {
                Some((c, k)) => {
                    for c in &c[..*k as usize] {
                        (0..=reach).for_each(|r| a.reads.push(*base as usize + r + *c as usize));
                    }
                    *k as usize
                }
                None => {
                    range(&mut a.reads, *base, reach + *n as usize);
                    *n as usize
                }
            };
            range(&mut a.writes, *dst, count);
        }
        Op::Store { base, off, src, n, comps } => {
            let reach = match off {
                Some(o) => {
                    range(&mut a.reads, *o, 1);
                    *offsets.get(o)?
                }
                None => 0,
            };
            range(&mut a.reads, *src, comps.map_or(*n as usize, |(_, k)| k as usize));
            let mut to = Vec::new();
            match comps {
                Some((c, k)) => c[..*k as usize].iter().for_each(|c| to.push(*base as usize + *c as usize)),
                None => range(&mut to, *base, *n as usize),
            }
            if off.is_some() {
                a.may = to.iter().flat_map(|t| (0..=reach).map(move |r| t + r)).collect();
            } else {
                a.writes = to;
            }
        }
        Op::Jz(c, _) | Op::Jnz(c, _) => range(&mut a.reads, *c, 1),
        Op::Switch { sel, .. } => range(&mut a.reads, *sel, 1),
        Op::Jmp(_) | Op::Call(_) | Op::Ret | Op::Discard | Op::Halt => {}
    }
    Some(a)
}

/// What calling the function at an address does to its caller.
#[derive(Clone)]
struct Summary {
    /// Cells written on every way back.
    must: Cells,
    /// Cells it (or what it calls) may read before writing them.
    exposed: Cells,
}

struct Analysis<'a> {
    code: &'a [Op],
    access: Vec<Access>,
    written: Cells,
    cells: usize,
    done: HashMap<usize, Summary>,
}

impl Analysis<'_> {
    fn function(&mut self, start: usize, root: Option<&[usize]>, depth: usize) -> Option<Summary> {
        if let Some(s) = self.done.get(&start) {
            return Some(s.clone());
        }
        if depth > 64 {
            return None;
        }
        // Cells certainly written before each instruction reached.
        let mut before: HashMap<usize, Cells> = HashMap::from([(start, Cells::none(self.cells))]);
        let mut work = vec![start];
        let mut steps = 0usize;
        while let Some(pc) = work.pop() {
            steps += 1;
            if steps > 200_000 {
                return None;
            }
            let mut after = before[&pc].clone();
            self.access[pc].writes.iter().for_each(|c| after.set(*c));
            let next: Vec<usize> = match &self.code[pc] {
                Op::Jmp(t) => vec![*t as usize],
                Op::Jz(_, t) | Op::Jnz(_, t) => vec![pc + 1, *t as usize],
                Op::Switch { cases, default, .. } => cases.iter().map(|c| c.1 as usize).chain([*default as usize]).collect(),
                Op::Call(t) => {
                    let callee = self.function(*t as usize, None, depth + 1)?;
                    after.union(&callee.must);
                    vec![pc + 1]
                }
                Op::Ret | Op::Halt | Op::Discard => vec![],
                _ => vec![pc + 1],
            };
            for n in next {
                if n >= self.code.len() {
                    return None;
                }
                let changed = match before.get_mut(&n) {
                    Some(b) => b.meet(&after),
                    None => {
                        before.insert(n, after.clone());
                        true
                    }
                };
                if changed {
                    work.push(n);
                }
            }
        }
        let mut must: Option<Cells> = None;
        let mut exposed = Cells::none(self.cells);
        for (&pc, defined) in &before {
            for &c in &self.access[pc].reads {
                if self.written.has(c) && !defined.has(c) {
                    exposed.set(c);
                }
            }
            match &self.code[pc] {
                Op::Call(t) => {
                    let callee = self.done.get(&(*t as usize))?;
                    for (i, (e, d)) in callee.exposed.0.clone().iter().zip(&defined.0).enumerate() {
                        exposed.0[i] |= e & !d;
                    }
                }
                Op::Ret | Op::Halt | Op::Discard => {
                    match (&self.code[pc], root) {
                        // The end of the run: the outputs are read.
                        (Op::Halt, Some(outputs)) => {
                            for &c in outputs {
                                if self.written.has(c) && !defined.has(c) {
                                    exposed.set(c);
                                }
                            }
                        }
                        (Op::Ret, _) => {}
                        // A run that ends inside a function.
                        _ => return None,
                    }
                    match &mut must {
                        Some(m) => {
                            m.meet(defined);
                        }
                        None => must = Some(defined.clone()),
                    }
                }
                _ => {}
            }
        }
        let summary = Summary { must: must.unwrap_or_else(|| Cells::none(self.cells)), exposed };
        self.done.insert(start, summary.clone());
        Some(summary)
    }
}

/// True unless every run of `p` provably computes `outputs` from its inputs,
/// uniforms and constants alone.
pub(crate) fn carries_state(p: &Program, outputs: &[usize]) -> bool {
    // How far each computed offset can reach.
    let mut offsets: HashMap<u32, usize> = HashMap::new();
    for op in &p.code {
        if let Op::Index { acc, stride, len, first, .. } = op {
            let reach = (*len as usize).saturating_sub(1) * *stride as usize;
            let at = offsets.entry(*acc).or_insert(0);
            *at = if *first { (*at).max(reach) } else { *at + reach };
        }
    }
    let cells = p.init.len();
    let Some(access) = p.code.iter().map(|op| access(op, &offsets)).collect::<Option<Vec<_>>>() else { return true };
    let mut written = Cells::none(cells);
    access.iter().for_each(|a| a.writes.iter().chain(&a.may).for_each(|c| written.set(*c)));
    let mut analysis = Analysis { code: &p.code, access, written, cells, done: HashMap::new() };
    match analysis.function(p.entry as usize, Some(outputs), 0) {
        Some(s) => s.exposed.0.iter().any(|w| *w != 0),
        None => true,
    }
}
