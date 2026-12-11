//! Peephole optimization of generated code, run once per compiled stage.
//!
//! Code generation gives every variable and function result a fixed cell
//! below `Program::temps`, and every expression temporary and constant a
//! fresh cell above it that is never reused. A temporary with one static
//! writer therefore holds a single value, as in SSA form, which makes these
//! rewrites local:
//!
//! - identity conversions and contiguous loads and stores become copies, and
//!   other constant-offset loads become swizzles;
//! - operations whose inputs are all constants are evaluated into the
//!   initial memory;
//! - reads of a temporary that copies a constant or another temporary read
//!   the source instead, and the copy is dropped;
//! - an operation that writes a temporary only copied into a variable writes
//!   the variable directly.
//!
//! The rasterizer and uniform uploads write only variable cells, below
//! `temps`, so a temporary or constant never changes outside the code.
use super::builtins::Builtin;
use super::exec;
use super::ir::*;

/// Effectively unbounded length for reads and writes at a run-time offset.
const DYNAMIC: usize = usize::MAX / 4;
/// Readers recorded per cell; a temporary read more often is left alone.
const MAX_READERS: usize = 6;

pub(crate) fn optimize(p: &mut Program) {
    let mut code: Vec<Option<Op>> = std::mem::take(&mut p.code).into_iter().map(|op| Some(canonical(op))).collect();
    for _ in 0..32 {
        let a = Analysis::new(&mut code, p.init.len(), p.entry);
        let mut changed = fold_constants(&mut code, &mut p.init, &a, p.temps as usize);
        let a = Analysis::new(&mut code, p.init.len(), p.entry);
        changed |= propagate_copies(&mut code, &a, p.temps as usize);
        let a = Analysis::new(&mut code, p.init.len(), p.entry);
        changed |= forward_writes(&mut code, &a, p.temps as usize);
        if !changed {
            break;
        }
    }
    compact(p, code);
}

fn contiguous(c: &[u8; 4], k: u8) -> bool {
    (0..k as usize).all(|i| c[i] == c[0] + i as u8)
}

fn canonical(op: Op) -> Op {
    match op {
        Op::Conv { dst, src, n, from, to, splat } if from == to && (!splat || n == 1) => Op::Copy { dst, src, n },
        Op::Load { dst, base, off: None, n, comps: None } => Op::Copy { dst, src: base, n },
        Op::Load { dst, base, off: None, comps: Some((c, k)), .. } if contiguous(&c, k) => Op::Copy { dst, src: base + c[0] as Addr, n: k as u32 },
        Op::Load { dst, base, off: None, comps: Some((comps, n)), .. } => Op::Swz { dst, src: base, comps, n },
        Op::Store { base, off: None, src, n, comps: None } => Op::Copy { dst: base, src, n },
        Op::Store { base, off: None, src, comps: Some((c, k)), .. } if contiguous(&c, k) => Op::Copy { dst: base + c[0] as Addr, src, n: k as u32 },
        op => op,
    }
}

/// Cells an operation reads, as (address field, length). A read at a
/// run-time offset reports its base with an unbounded length.
fn reads(op: &mut Op) -> Vec<(&mut Addr, usize)> {
    let span = |c: &[u8; 4], k: u8| c[..k as usize].iter().max().map_or(0, |m| *m as usize + 1);
    match op {
        Op::Copy { src, n, .. } => vec![(src, *n as usize)],
        Op::Conv { src, n, splat, .. } => {
            let l = if *splat { 1 } else { *n as usize };
            vec![(src, l)]
        }
        Op::Swz { src, comps, n, .. } => {
            let l = span(comps, *n);
            vec![(src, l)]
        }
        Op::Arith { a, b, n, sa, sb, .. } => {
            let (la, lb) = (if *sa { 1 } else { *n as usize }, if *sb { 1 } else { *n as usize });
            vec![(a, la), (b, lb)]
        }
        Op::Neg { a, n, .. } | Op::BitNot { a, n, .. } => vec![(a, *n as usize)],
        Op::Not { a, .. } => vec![(a, 1)],
        Op::Cmp { a, b, .. } | Op::LogicalXor { a, b, .. } => vec![(a, 1), (b, 1)],
        Op::Eq { a, b, kinds, .. } => {
            let l = kinds.len();
            vec![(a, l), (b, l)]
        }
        Op::MatMul { a, b, r, k, c, .. } => {
            let (la, lb) = (*r as usize * *k as usize, *k as usize * *c as usize);
            vec![(a, la), (b, lb)]
        }
        Op::MatResize { src, sc, sr, .. } => {
            let l = *sc as usize * *sr as usize;
            vec![(src, l)]
        }
        Op::MatDiag { src, .. } => vec![(src, 1)],
        Op::Call1 { args, .. } | Op::Tex { args, .. } => args.iter_mut().map(|(a, t)| {
            let l = t.cells();
            (a, l)
        }).collect(),
        Op::Index { acc, idx, first, .. } => {
            let mut v = vec![(idx, 1)];
            if !*first {
                v.push((acc, 1));
            }
            v
        }
        Op::Load { base, off, n, comps, .. } => {
            let l = match (&off, comps) {
                (Some(_), _) => DYNAMIC,
                (None, Some((c, k))) => span(c, *k),
                (None, None) => *n as usize,
            };
            let mut v = vec![(base, l)];
            if let Some(o) = off {
                v.push((o, 1));
            }
            v
        }
        Op::Store { off, src, n, comps, .. } => {
            let l = comps.map_or(*n as usize, |(_, k)| k as usize);
            let mut v = vec![(src, l)];
            if let Some(o) = off {
                v.push((o, 1));
            }
            v
        }
        Op::Jz(c, _) | Op::Jnz(c, _) => vec![(c, 1)],
        Op::Switch { sel, .. } => vec![(sel, 1)],
        Op::Jmp(_) | Op::Call(_) | Op::Ret | Op::Discard | Op::Halt => Vec::new(),
    }
}

/// The cells an operation writes, as (address field, length, whole), where
/// `whole` means every cell of the range is written on every execution.
fn write(op: &mut Op) -> Option<(&mut Addr, usize, bool)> {
    match op {
        Op::Copy { dst, n, .. } | Op::Conv { dst, n, .. } | Op::Arith { dst, n, .. } | Op::Neg { dst, n, .. } | Op::BitNot { dst, n, .. } => Some((dst, *n as usize, true)),
        Op::Swz { dst, n, .. } => Some((dst, *n as usize, true)),
        Op::Not { dst, .. } | Op::Cmp { dst, .. } | Op::Eq { dst, .. } | Op::LogicalXor { dst, .. } => Some((dst, 1, true)),
        Op::MatMul { dst, r, c, .. } => Some((dst, *r as usize * *c as usize, true)),
        Op::MatResize { dst, dc, dr, .. } => Some((dst, *dc as usize * *dr as usize, true)),
        Op::MatDiag { dst, c, r, .. } => Some((dst, *c as usize * *r as usize, true)),
        Op::Call1 { dst, ret, .. } => Some((dst, ret.cells(), true)),
        Op::Tex { dst, .. } => Some((dst, 4, false)),
        Op::Index { acc, .. } => Some((acc, 1, true)),
        Op::Load { dst, n, comps, .. } => Some((dst, comps.map_or(*n as usize, |(_, k)| k as usize), true)),
        Op::Store { base, off, n, comps, .. } => {
            let l = match (&off, comps) {
                (Some(_), _) => DYNAMIC,
                (None, Some((c, k))) => c[..*k as usize].iter().max().map_or(0, |m| *m as usize + 1),
                (None, None) => *n as usize,
            };
            Some((base, l, false))
        }
        _ => None,
    }
}

fn read_ranges(op: &Op) -> Vec<(usize, usize)> {
    reads(&mut op.clone()).into_iter().map(|(a, l)| (*a as usize, l)).collect()
}

fn write_range(op: &Op) -> Option<(usize, usize, bool)> {
    write(&mut op.clone()).map(|(a, l, whole)| (*a as usize, l, whole))
}

struct Analysis {
    writers: Vec<u16>,
    readers: Vec<u16>,
    /// Indices of the first `MAX_READERS` operations reading each cell.
    reader_ops: Vec<[u32; MAX_READERS]>,
    /// Index of the first operation writing each cell.
    writer_ops: Vec<u32>,
    /// Operations control can reach other than from the previous one.
    targets: Vec<bool>,
}

impl Analysis {
    fn new(code: &mut [Option<Op>], cells: usize, entry: u32) -> Self {
        let mut a = Analysis { writers: vec![0; cells], readers: vec![0; cells], reader_ops: vec![[0; MAX_READERS]; cells], writer_ops: vec![0; cells], targets: vec![false; code.len() + 1] };
        a.targets[(entry as usize).min(code.len())] = true;
        let len = code.len();
        for (i, op) in code.iter_mut().enumerate() {
            let Some(op) = op else { continue };
            for (s, l) in reads(op).into_iter().map(|(a, l)| (*a as usize, l)) {
                for c in s..(s.saturating_add(l)).min(cells) {
                    if (a.readers[c] as usize) < MAX_READERS {
                        a.reader_ops[c][a.readers[c] as usize] = i as u32;
                    }
                    a.readers[c] = a.readers[c].saturating_add(1);
                }
            }
            if let Some((s, l, _)) = write(op).map(|(a, l, w)| (*a as usize, l, w)) {
                for c in s..(s.saturating_add(l)).min(cells) {
                    if a.writers[c] == 0 {
                        a.writer_ops[c] = i as u32;
                    }
                    a.writers[c] = a.writers[c].saturating_add(1);
                }
            }
            let mut mark = |t: u32| a.targets[(t as usize).min(len)] = true;
            match op {
                Op::Jmp(t) | Op::Jz(_, t) | Op::Jnz(_, t) => mark(*t),
                Op::Call(t) => {
                    mark(*t);
                    mark(i as u32 + 1);
                }
                Op::Switch { cases, default, .. } => {
                    cases.iter().for_each(|(_, t)| mark(*t));
                    mark(*default);
                }
                _ => {}
            }
        }
        a
    }
    fn constant(&self, temps: usize, s: usize, l: usize) -> bool {
        s >= temps && s + l <= self.writers.len() && (s..s + l).all(|c| self.writers[c] == 0)
    }
    /// A temporary range written by exactly one operation, `by`, in full.
    fn single(&self, temps: usize, s: usize, l: usize, by: usize) -> bool {
        s >= temps && s + l <= self.writers.len() && (s..s + l).all(|c| self.writers[c] == 1 && self.writer_ops[c] as usize == by)
    }
}

/// Whether evaluating `op` once ahead of time is equivalent to running it.
fn foldable(op: &Op) -> bool {
    match op {
        Op::Copy { .. } | Op::Conv { .. } | Op::Swz { .. } | Op::Arith { .. } | Op::Neg { .. } | Op::Not { .. } | Op::BitNot { .. } | Op::Cmp { .. } | Op::Eq { .. } | Op::LogicalXor { .. } | Op::MatMul { .. } | Op::MatResize { .. } | Op::MatDiag { .. } => true,
        Op::Call1 { b, .. } => !matches!(b, Builtin::Dfdx | Builtin::Dfdy | Builtin::Fwidth),
        _ => false,
    }
}

fn fold_constants(code: &mut [Option<Op>], init: &mut [u32], a: &Analysis, temps: usize) -> bool {
    let mut changed = false;
    for i in 0..code.len() {
        let Some(op) = &code[i] else { continue };
        if !foldable(op) {
            continue;
        }
        let Some((d, l, true)) = write_range(op) else { continue };
        if !a.single(temps, d, l, i) || !read_ranges(op).iter().all(|&(s, n)| a.constant(temps, s, n)) {
            continue;
        }
        let prog = Program { code: vec![op.clone(), Op::Halt], init: Vec::new(), entry: 0, var_addr: Vec::new(), temps: 0 };
        if exec::run(&prog, init, &exec::NoTextures, 4) != exec::Outcome::Done {
            continue;
        }
        // Later operations in this pass still count this one as a writer, so
        // they wait for the next pass to see its result as a constant.
        code[i] = None;
        changed = true;
    }
    changed
}

fn propagate_copies(code: &mut [Option<Op>], a: &Analysis, temps: usize) -> bool {
    let mut changed = false;
    let mut touched = vec![false; code.len()];
    for c in 0..code.len() {
        let Some(Op::Copy { dst, src, n }) = code[c] else { continue };
        let (t, x, n) = (dst as usize, src as usize, n as usize);
        if touched[c] || !a.single(temps, t, n, c) || t < x + n && x < t + n {
            continue;
        }
        // The source must hold the same value wherever the copy is read:
        // a constant, or a temporary written once, before the copy, with no
        // reader of the copy between that write and the copy.
        if (t..t + n).any(|cell| a.readers[cell] as usize > MAX_READERS) {
            continue;
        }
        let mut users: Vec<usize> = (t..t + n).flat_map(|cell| a.reader_ops[cell][..a.readers[cell] as usize].iter().map(|&r| r as usize)).collect();
        users.sort_unstable();
        users.dedup();
        if users.is_empty() || users.iter().any(|&u| touched[u]) {
            continue;
        }
        let single_temp = a.writer_ops.get(x).filter(|_| a.writers[x] > 0).map(|&w| w as usize).filter(|&w| w < c && a.single(temps, x, n, w));
        if a.constant(temps, x, n) {
        } else if let Some(w) = single_temp {
            if users.iter().any(|&u| u > w && u <= c) {
                continue;
            }
        } else if !same_block(code, a, c, &users, t, x, n) {
            continue;
        }
        // Every read touching the copy must lie inside it.
        let inside = users.iter().all(|&u| read_ranges(code[u].as_ref().unwrap()).iter().all(|&(s, l)| s + l <= t || s >= t + n || (s >= t && s.saturating_add(l) <= t + n)));
        if !inside {
            continue;
        }
        for &u in &users {
            let op = code[u].as_mut().unwrap();
            for (addr, l) in reads(op) {
                let s = *addr as usize;
                if s >= t && s + l <= t + n {
                    *addr = (x + (s - t)) as Addr;
                }
            }
            touched[u] = true;
        }
        code[c] = None;
        touched[c] = true;
        changed = true;
    }
    changed
}

/// Whether every reader of a copy made at `c` from `x..x+n` follows it in
/// straight-line code that leaves the source unchanged until the last read.
fn same_block(code: &[Option<Op>], a: &Analysis, c: usize, users: &[usize], t: usize, x: usize, n: usize) -> bool {
    let last = *users.last().unwrap();
    if users[0] <= c {
        return false;
    }
    for k in c + 1..=last {
        if a.targets[k] {
            return false;
        }
        let Some(op) = &code[k] else { continue };
        if matches!(op, Op::Call(_)) {
            return false;
        }
        let Some((s, l, _)) = write_range(op) else { continue };
        if s.saturating_add(l) <= x || s >= x + n {
            continue;
        }
        // The last reader may overwrite the source as it reads it, when its
        // operands are read before the cells are written.
        let mut rewritten = op.clone();
        for (addr, len) in reads(&mut rewritten) {
            let r = *addr as usize;
            if r >= t && r + len <= t + n {
                *addr = (x + (r - t)) as Addr;
            }
        }
        if k != last || matches!(op, Op::Store { .. } | Op::Index { .. }) || !safe_target(&rewritten, s, l) {
            return false;
        }
    }
    true
}

/// Whether `op` may write `dst..dst+n` while reading its operands, when the
/// destination is moved to a range that may overlap them.
fn safe_target(op: &Op, v: usize, n: usize) -> bool {
    let elementwise = matches!(op, Op::Arith { .. } | Op::Conv { .. } | Op::Neg { .. } | Op::BitNot { .. });
    if !elementwise {
        // These compute into a local buffer (or a single cell) before writing.
        return true;
    }
    read_ranges(op).iter().all(|&(s, l)| s.saturating_add(l) <= v || s >= v + n || (s == v && l == n))
}

fn forward_writes(code: &mut [Option<Op>], a: &Analysis, temps: usize) -> bool {
    let mut changed = false;
    let mut i = 0;
    while i + 1 < code.len() {
        let (Some(w), Some(Op::Copy { dst, src, n })) = (&code[i], &code[i + 1]) else {
            i += 1;
            continue;
        };
        let (v, t, n) = (*dst as usize, *src as usize, *n as usize);
        let ok = matches!(write_range(w), Some((d, l, true)) if d == t && l == n)
            && !matches!(w, Op::Index { .. } | Op::Load { off: Some(_), .. } | Op::Tex { .. })
            && !a.targets[i + 1]
            && a.single(temps, t, n, i)
            && (t..t + n).all(|cell| a.readers[cell] == 1 && a.reader_ops[cell][0] as usize == i + 1)
            && (v + n <= t || v >= t + n)
            && safe_target(w, v, n);
        if ok {
            let mut w = code[i].take().unwrap();
            if let Some((d, _, _)) = write(&mut w) {
                *d = v as Addr;
            }
            code[i] = Some(w);
            code[i + 1] = None;
            changed = true;
            i += 2;
        } else {
            i += 1;
        }
    }
    changed
}

fn compact(p: &mut Program, code: Vec<Option<Op>>) {
    // New index of each old operation; a removed one maps to the next survivor.
    let mut map = Vec::with_capacity(code.len() + 1);
    let mut next = 0u32;
    for op in &code {
        map.push(next);
        if op.is_some() {
            next += 1;
        }
    }
    map.push(next);
    let at = |t: u32| map[(t as usize).min(map.len() - 1)];
    p.entry = at(p.entry);
    p.code = code
        .into_iter()
        .flatten()
        .map(|mut op| {
            match &mut op {
                Op::Jmp(t) | Op::Jz(_, t) | Op::Jnz(_, t) | Op::Call(t) => *t = at(*t),
                Op::Switch { cases, default, .. } => {
                    cases.iter_mut().for_each(|(_, t)| *t = at(*t));
                    *default = at(*default);
                }
                _ => {}
            }
            op
        })
        .collect();
}
