//! Estimates for storage retained between WebGL commands. Both ends of a
//! connection charge the same objects, including space for the driver's text.
//! Walk a tree only when compiling. Command and draw accounting use saved totals.
use std::collections::HashSet;
use std::mem::{size_of, size_of_val};

use super::ast::{Expr, ExprKind, Stmt};
use super::emit::{walk, Emitted, Node};
use super::front::Module;
use super::ir::Op;
use super::types::{Base, Type};
use super::Compiled;
use crate::program::Executable;

fn allocation<T>(v: &Vec<T>) -> usize {
    v.capacity().saturating_mul(size_of::<T>())
}

/// Structure definitions are shared throughout a stage, including its tree.
#[derive(Default)]
struct Layouts(HashSet<u32>);

impl Layouts {
    fn bytes(&mut self, ty: &Type) -> usize {
        let Base::Struct(s) = &ty.base else { return 0 };
        if !self.0.insert(s.id) {
            return 0;
        }
        let mut bytes = size_of_val(s.as_ref()) + s.name.capacity() + allocation(&s.fields);
        for (name, field) in &s.fields {
            bytes = bytes.saturating_add(name.capacity()).saturating_add(self.bytes(field));
        }
        bytes
    }
}

fn tree_bytes(m: &Module, layouts: &mut Layouts) -> usize {
    let mut bytes = size_of::<Module>() + allocation(&m.vars) + allocation(&m.funcs) + allocation(&m.interface) + allocation(&m.blocks);
    for v in &m.vars {
        bytes += v.name.capacity() + layouts.bytes(&v.ty);
        if let Some(value) = &v.constant {
            bytes += allocation(value);
        }
    }
    for f in &m.funcs {
        bytes += f.name.capacity() + allocation(&f.params) + layouts.bytes(&f.ret);
    }
    for b in &m.blocks {
        bytes += b.name.capacity() + b.instance.as_ref().map_or(0, String::capacity) + allocation(&b.row_major);
    }
    let bodies = m.funcs.iter().filter_map(|f| f.body.as_ref()).flatten();
    for s in m.globals.iter().chain(bodies) {
        walk(Node::S(s), |n, _| {
            bytes += match n {
                Node::S(_) => size_of::<Stmt>(),
                Node::E(e) => {
                    // Large folded arrays are shared with the constant variable.
                    let extra = match &e.kind {
                        ExprKind::Lit(c) if c.len() <= 16 => size_of::<Vec<u32>>() + allocation(c),
                        ExprKind::Swizzle(_, v) => allocation(v),
                        _ => 0,
                    };
                    size_of::<Expr>() + layouts.bytes(&e.ty) + extra
                }
            };
        });
    }
    bytes
}

impl Compiled {
    pub(crate) fn storage_bytes(&self) -> usize {
        let p = &self.program;
        let mut layouts = Layouts::default();
        let mut bytes = size_of::<Self>() + allocation(&p.init) + allocation(&p.var_addr) + allocation(&p.code);
        for op in &p.code {
            bytes += match op {
                Op::Eq { kinds, .. } => size_of_val(kinds.as_ref()),
                Op::Call1 { args, .. } | Op::Tex { args, .. } => size_of_val(args.as_ref()),
                Op::Switch { cases, .. } => size_of_val(cases.as_ref()),
                _ => 0,
            };
        }
        bytes += allocation(&self.interface) + allocation(&self.blocks) + allocation(&self.builtins);
        for v in &self.interface {
            bytes += v.name.capacity() + layouts.bytes(&v.ty);
        }
        for b in &self.blocks {
            bytes += b.name.capacity() + b.instance.as_ref().map_or(0, String::capacity) + allocation(&b.row_major);
        }
        for (name, _, ty, _) in &self.builtins {
            bytes += name.capacity() + layouts.bytes(ty);
        }
        if let Some(m) = &self.tree {
            bytes += tree_bytes(m, &mut layouts);
        }
        bytes
    }
}

impl Emitted {
    pub(crate) fn storage_bytes(&self) -> usize {
        let mut bytes = size_of::<Self>() + self.vertex.capacity() + self.fragment.capacity();
        bytes += allocation(&self.uniforms) + allocation(&self.blocks) + allocation(&self.feedback);
        for (name, _) in self.uniforms.iter().chain(&self.blocks) {
            bytes += name.capacity();
        }
        bytes + self.feedback.iter().map(String::capacity).sum::<usize>()
    }
}

impl Executable {
    /// Linked stages and reflection tables. The mutable uniform images and
    /// translated text are charged separately when installing the executable.
    pub(crate) fn storage_bytes(&self) -> usize {
        let mut bytes = size_of::<Self>() + self.vertex.storage_bytes() + self.fragment.storage_bytes();
        bytes += allocation(&self.attributes) + allocation(&self.varyings) + allocation(&self.uniforms);
        bytes += allocation(&self.blocks) + allocation(&self.feedback) + allocation(&self.extra_outputs);
        bytes += self.locations.len() * (size_of::<(i32, (usize, u32))>() + 2 * size_of::<usize>());
        for a in &self.attributes {
            bytes += a.name.capacity();
        }
        for u in &self.uniforms {
            bytes += u.name.capacity() + u.base_name.capacity();
        }
        for b in &self.blocks {
            bytes += b.name.capacity() + allocation(&b.members);
            for m in &b.members {
                bytes += m.name.capacity();
            }
        }
        bytes + self.feedback.iter().map(|v| v.name.capacity()).sum::<usize>()
    }
}
