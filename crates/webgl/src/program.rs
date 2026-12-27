//! Program linking, reflection and uniform storage over [`crate::glsl`] shaders
//! (GLES 2.0 §2.10, GLES 3.0 §2.12, WebGL 1/2 linking rules).
use std::collections::BTreeMap;

use crate::glsl::ast::{Precision, Storage};
use crate::glsl::types::{Base, SamplerDim, Scalar, Type};
use crate::glsl::{self, Compiled, Interface};
use crate::{gl, ActiveInfo, MAX_UNIFORM_BUFFER_BINDINGS, MAX_VERTEX_ATTRIBS};

const MAX_STAGE_BLOCKS: u32 = 12;
const MAX_UNIFORM_BLOCK_SIZE: u64 = 16_384;

/// One active uniform: a non-struct, non-array-of-struct leaf, possibly an array of basic type.
#[derive(Clone, Debug)]
pub(crate) struct UniformSlot {
    /// Reported name; arrays use the `name[0]` form.
    pub name: String,
    /// Name without the trailing `[0]`.
    pub base_name: String,
    /// Element type (never an array).
    pub ty: Type,
    pub size: u32,
    pub vs: Option<u32>,
    pub fs: Option<u32>,
    /// First location; element `i` has location `first + i`.
    pub first: i32,
}

#[derive(Clone, Debug)]
pub(crate) struct Varying {
    pub vs: u32,
    pub fs: u32,
    pub cells: u32,
    pub flat: bool,
    /// Scalar kind of every cell (ints are not interpolated).
    pub float: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct Attribute {
    pub name: String,
    pub location: u32,
    pub ty: Type,
    pub addr: u32,
}

/// A vertex output captured by transform feedback.
#[derive(Clone, Debug)]
pub(crate) struct FeedbackVarying {
    pub name: String,
    pub ty: Type,
    pub addr: u32,
    pub cells: u32,
}

/// Resolves transformFeedbackVaryings names against the vertex outputs.
pub(crate) fn feedback_layout(e: &Executable, names: &[String]) -> Result<Vec<FeedbackVarying>, String> {
    let mut out: Vec<FeedbackVarying> = Vec::new();
    for n in names {
        if out.iter().any(|v| v.name == *n) {
            return Err(format!("transform feedback varying '{n}' is listed twice"));
        }
        let found = e.vertex.interface.iter().find(|i| i.storage == Storage::Varying && i.name == *n).map(|i| (i.ty.clone(), i.addr)).or_else(|| {
            e.vertex.builtins.iter().find(|b| b.0 == *n && (b.0 == "gl_Position" || b.0 == "gl_PointSize")).map(|b| (b.2.clone(), b.1))
        });
        let Some((ty, addr)) = found else { return Err(format!("transform feedback varying '{n}' is not a vertex output")) };
        out.push(FeedbackVarying { name: n.clone(), cells: ty.cells() as u32, ty, addr });
    }
    Ok(out)
}

/// One member leaf of a uniform block with its std140 placement.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BlockMember {
    /// Reported name (`Block.member` with an instance name, else `member`; arrays end in `[0]`).
    pub name: String,
    pub ty: Type,
    pub size: u32,
    pub offset: u32,
    pub array_stride: u32,
    pub matrix_stride: u32,
    pub row_major: bool,
    /// Cell offset of the leaf inside the block variable.
    pub cell: u32,
}

#[derive(Clone, Debug)]
pub(crate) struct UniformBlock {
    pub name: String,
    pub members: Vec<BlockMember>,
    pub data_size: u32,
    pub binding: u32,
    pub vs: Option<u32>,
    pub fs: Option<u32>,
    /// Cells of the whole block variable (all instances of an array).
    pub cells: u32,
    /// For block arrays: the number of instances (each instance is a block).
    pub instances: u32,
}

/// The shader memory images holding the current uniform values. Kept apart from
/// the compiled [`Executable`] so that setting a uniform while a recorded draw
/// still needs the old values copies this, not the program.
#[derive(Clone, Debug, Default)]
pub(crate) struct Memory {
    pub vs: Vec<u32>,
    pub fs: Vec<u32>,
}

impl Memory {
    pub fn new(e: &Executable) -> Self {
        Self { vs: e.vertex.memory(), fs: e.fragment.memory() }
    }
    pub fn bytes(&self) -> usize {
        (self.vs.len() + self.fs.len()) * 4
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Executable {
    /// Driver source accepted at link, shared across uniform block rebindings.
    pub emitted: Option<std::sync::Arc<glsl::emit::Emitted>>,
    pub vertex: Compiled,
    pub fragment: Compiled,
    pub attributes: Vec<Attribute>,
    pub varyings: Vec<Varying>,
    pub uniforms: Vec<UniformSlot>,
    pub blocks: Vec<UniformBlock>,
    /// Captured vertex outputs, in transformFeedbackVaryings order.
    pub feedback: Vec<FeedbackVarying>,
    pub feedback_mode: u32,
    /// Location → (slot, element).
    pub locations: BTreeMap<i32, (usize, u32)>,
    pub position: u32,
    pub point_size: Option<u32>,
    /// Fragment colour output address and whether it holds floats, ints or uints.
    pub color: Option<(u32, Scalar)>,
    /// Outputs for draw buffers 1–3: (draw buffer, address).
    pub extra_outputs: Vec<(usize, u32)>,
    /// Base type (float/int/uint) of the fragment output for each draw buffer.
    pub output_kinds: [Option<Scalar>; 4],
    pub frag_depth: Option<u32>,
    pub frag_coord: Option<u32>,
    pub front_facing: Option<u32>,
    pub point_coord: Option<u32>,
    pub vertex_id: Option<u32>,
    pub instance_id: Option<u32>,
    /// Each vertex's outputs depend on its inputs alone (nothing is carried
    /// in memory from the vertex before), so vertices may be shaded once per
    /// index, in any order and on any thread.
    pub independent_vertices: bool,
}

impl Executable {
    /// What [`Executable::independent_vertices`] must hold, from the outputs
    /// read now (the captured ones included).
    pub fn computes_independent_vertices(&self) -> bool {
        let at = self.position as usize;
        let mut outputs: Vec<usize> = (at..at + 4).chain(self.point_size.map(|a| a as usize)).collect();
        self.varyings.iter().for_each(|v| outputs.extend(v.vs as usize..(v.vs + v.cells) as usize));
        self.feedback.iter().for_each(|v| outputs.extend(v.addr as usize..(v.addr + v.cells) as usize));
        !glsl::carried::carries_state(&self.vertex.program, &outputs)
    }
}

pub(crate) fn gl_kind(t: &Type) -> u32 {
    match &t.base {
        Base::Vector(Scalar::Float, n) => [gl::FLOAT, 0x8B50, 0x8B51, 0x8B52][*n as usize - 1],
        Base::Vector(Scalar::Int, n) => [gl::INT, 0x8B53, 0x8B54, 0x8B55][*n as usize - 1],
        Base::Vector(Scalar::Uint, n) => [gl::UNSIGNED_INT, 0x8DC6, 0x8DC7, 0x8DC8][*n as usize - 1],
        Base::Vector(Scalar::Bool, n) => [gl::BOOL, 0x8B57, 0x8B58, 0x8B59][*n as usize - 1],
        Base::Matrix(c, r) => match (c, r) {
            (2, 2) => 0x8B5A,
            (3, 3) => 0x8B5B,
            (4, 4) => 0x8B5C,
            (2, 3) => 0x8B65,
            (2, 4) => 0x8B66,
            (3, 2) => 0x8B67,
            (3, 4) => 0x8B68,
            (4, 2) => 0x8B69,
            _ => 0x8B6A,
        },
        Base::Sampler { dim, shadow, result } => match (dim, shadow, result) {
            (SamplerDim::D2, false, Scalar::Float) => 0x8B5E,
            (SamplerDim::D3, false, Scalar::Float) => 0x8B5F,
            (SamplerDim::Cube, false, Scalar::Float) => 0x8B60,
            (SamplerDim::D2, true, _) => 0x8B62,
            (SamplerDim::D2Array, false, Scalar::Float) => 0x8DC1,
            (SamplerDim::D2Array, true, _) => 0x8DC4,
            (SamplerDim::Cube, true, _) => 0x8DC5,
            (SamplerDim::D2, _, Scalar::Int) => 0x8DCA,
            (SamplerDim::D3, _, Scalar::Int) => 0x8DCB,
            (SamplerDim::Cube, _, Scalar::Int) => 0x8DCC,
            (SamplerDim::D2Array, _, Scalar::Int) => 0x8DCF,
            (SamplerDim::D2, _, _) => 0x8DD2,
            (SamplerDim::D3, _, _) => 0x8DD3,
            (SamplerDim::Cube, _, _) => 0x8DD4,
            (SamplerDim::D2Array, _, _) => 0x8DD7,
        },
        _ => 0,
    }
}

/// Number of attribute locations a vertex input occupies.
pub(crate) fn attribute_slots(t: &Type) -> u32 {
    match t.base {
        Base::Matrix(c, _) => c as u32,
        _ => 1,
    }
}

/// Expands a uniform variable into its leaves (GLES 3.0 §2.12.6).
fn leaves(name: &str, t: &Type, addr: u32, out: &mut Vec<(String, String, Type, u32, u32)>) {
    match (&t.base, t.array) {
        (Base::Struct(_), Some(n)) => {
            let stride = t.element().cells() as u32;
            for i in 0..n {
                leaves(&format!("{name}[{i}]"), &t.element(), addr + i * stride, out);
            }
        }
        (Base::Struct(s), None) => {
            let mut off = 0;
            for (f, ft) in &s.fields {
                leaves(&format!("{name}.{f}"), ft, addr + off, out);
                off += ft.cells() as u32;
            }
        }
        (_, Some(n)) => out.push((format!("{name}[0]"), name.to_string(), t.element(), n, addr)),
        (_, None) => out.push((name.to_string(), name.to_string(), t.clone(), 1, addr)),
    }
}

/// Rectangles (components per row, rows) a uniform occupies in the packing grid.
fn uniform_items(ty: &Type, count: u32, out: &mut Vec<(u32, u32)>) {
    let n = count * ty.array.unwrap_or(1);
    match &ty.base {
        Base::Vector(_, c) => out.push((*c as u32, n)),
        // A mat2 takes two full rows; other matrices one row per column.
        Base::Matrix(2, _) => out.push((4, 2 * n)),
        Base::Matrix(c, r) => out.push((*r as u32, *c as u32 * n)),
        Base::Struct(def) => {
            for _ in 0..n {
                for (_, field) in &def.fields {
                    uniform_items(field, 1, out);
                }
            }
        }
        _ => {}
    }
}

/// Greedy packing of uniform rectangles into a grid of `rows` × 4 components:
/// widest first, each placed at the first free spot of its preferred columns.
fn pack_uniforms(mut items: Vec<(u32, u32)>, rows: u32) -> bool {
    items.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
    let total: u64 = items.iter().map(|&(c, r)| c as u64 * r as u64).sum();
    if total > rows as u64 * 4 {
        return false;
    }
    let rows = rows as usize;
    let mut free = vec![[true; 4]; rows];
    for (comps, height) in items {
        let (comps, height) = (comps as usize, height as usize);
        if height > rows {
            return false;
        }
        let columns: &[usize] = match comps {
            4 => &[0],
            3 => &[0, 1],
            2 => &[0, 2, 1],
            _ => &[3, 2, 1, 0],
        };
        let mut placed = false;
        'search: for &col in columns {
            let mut run = 0;
            for row in 0..rows {
                if free[row][col..col + comps].iter().all(|f| *f) {
                    run += 1;
                    if run == height {
                        for r in row + 1 - height..=row {
                            free[r][col..col + comps].iter_mut().for_each(|f| *f = false);
                        }
                        placed = true;
                        break 'search;
                    }
                } else {
                    run = 0;
                }
            }
        }
        if !placed {
            return false;
        }
    }
    true
}

fn used<'a>(c: &'a Compiled, storage: Storage) -> impl Iterator<Item = &'a Interface> {
    c.interface.iter().filter(move |i| i.storage == storage)
}

/// Links two compiled stages. `bindings` are bindAttribLocation requests.
pub(crate) fn link(vertex: Compiled, fragment: Compiled, bindings: &BTreeMap<String, u32>, next_location: &mut i32, max_varying_vectors: u32) -> Result<Executable, String> {
    if vertex.version != fragment.version {
        return Err("shader versions differ between the vertex and fragment shaders".into());
    }
    let es3 = vertex.version >= 300;
    // Varyings: every fragment input that is statically used must be written by the vertex shader.
    let mut varyings = Vec::new();
    let mut packed = 0u32;
    for fi in used(&fragment, Storage::Varying) {
        let Some(vi) = vertex.find(&fi.name).filter(|v| v.storage == Storage::Varying) else {
            if fi.used {
                return Err(format!("fragment input '{}' is not written by the vertex shader", fi.name));
            }
            continue;
        };
        if vi.ty != fi.ty {
            return Err(format!("varying '{}' has different types in the two shaders", fi.name));
        }
        if es3 && vi.flat != fi.flat {
            return Err(format!("varying '{}' has different interpolation qualifiers", fi.name));
        }
        if !es3 && vi.invariant != fi.invariant {
            return Err(format!("varying '{}' has different invariance", fi.name));
        }
        if !es3 && fi.used && vi.precision != fi.precision {
            // WebGL 1 allows differing varying precisions; only types must match.
        }
        let rows = match fi.ty.base {
            Base::Matrix(c, _) => c as u32,
            _ => 1,
        } * fi.ty.array.unwrap_or(1);
        packed += rows;
        varyings.push(Varying {
            vs: vi.addr,
            fs: fi.addr,
            cells: fi.ty.cells() as u32,
            flat: fi.flat,
            float: matches!(fi.ty.scalar_kind(), Some(Scalar::Float)) || fi.ty.is_matrix() || fi.ty.array.is_some() && fi.ty.element().scalar_kind() == Some(Scalar::Float),
        });
    }
    if packed > max_varying_vectors {
        return Err("too many varyings".into());
    }
    // Default-block uniforms each stage uses must fit its uniform vectors (ESSL 1.00 Appendix A.7).
    let defaults = glsl::Limits::default();
    for (c, max, stage) in [(&vertex, defaults.vertex_uniform_vectors, "vertex"), (&fragment, defaults.fragment_uniform_vectors, "fragment")] {
        let mut items = Vec::new();
        for u in used(c, Storage::Uniform).filter(|u| u.block.is_none() && u.used) {
            uniform_items(&u.ty, 1, &mut items);
        }
        if !pack_uniforms(items, max) {
            return Err(format!("too many uniforms in the {stage} shader"));
        }
    }
    // gl_FragCoord/gl_PointCoord/gl_FrontFacing invariance must match gl_Position in ESSL 1.00.
    // Uniforms: same name must have the same type and precision in both stages.
    let mut slots: Vec<UniformSlot> = Vec::new();
    for (stage, c) in [(0, &vertex), (1, &fragment)] {
        for u in used(c, Storage::Uniform).filter(|u| u.block.is_none()) {
            let other = if stage == 0 { &fragment } else { &vertex };
            if let Some(o) = other.find(&u.name).filter(|o| o.storage == Storage::Uniform) {
                if o.ty != u.ty {
                    return Err(format!("uniform type mismatch for '{}'", u.name));
                }
                if o.precision != u.precision && precision_matters(&u.ty) {
                    return Err(format!("uniform precision mismatch for '{}'", u.name));
                }
            }
            if !u.used {
                continue;
            }
            let mut l = Vec::new();
            leaves(&u.name, &u.ty, u.addr, &mut l);
            for (name, base_name, ty, size, addr) in l {
                match slots.iter_mut().find(|s| s.name == name) {
                    Some(s) => {
                        if stage == 0 { s.vs = Some(addr) } else { s.fs = Some(addr) }
                    }
                    None => slots.push(UniformSlot {
                        name,
                        base_name,
                        ty,
                        size,
                        vs: (stage == 0).then_some(addr),
                        fs: (stage == 1).then_some(addr),
                        first: 0,
                    }),
                }
            }
        }
    }
    let mut blocks: Vec<UniformBlock> = Vec::new();
    let mut combined = 0;
    for (stage, c) in [(0, &vertex), (1, &fragment)] {
        let mut count = 0;
        for b in c.blocks.iter().filter(|b| b.used) {
            // An array consumes one block per element in every stage using it.
            let instances = b.ty.array.unwrap_or(1);
            if instances == 0 || instances > MAX_STAGE_BLOCKS - count || instances > MAX_UNIFORM_BUFFER_BINDINGS - combined {
                return Err("too many active uniform blocks".into());
            }
            count += instances;
            combined += instances;
            let (members, data_size) = std140_block(b)?;
            if let Some(existing) = blocks.iter_mut().find(|x| x.name == b.name) {
                if instances != existing.instances || data_size != existing.data_size || members != existing.members {
                    return Err(format!("uniform block '{}' differs between the shaders", b.name));
                }
                existing.fs = Some(b.addr);
                continue;
            }
            let block = UniformBlock {
                name: b.name.clone(),
                members,
                data_size,
                binding: 0,
                vs: (stage == 0).then_some(b.addr),
                fs: (stage == 1).then_some(b.addr),
                cells: b.ty.cells() as u32,
                instances,
            };
            blocks.push(block);
        }
    }
    let mut locations = BTreeMap::new();
    for (i, s) in slots.iter_mut().enumerate() {
        s.first = *next_location;
        for e in 0..s.size {
            locations.insert(*next_location, (i, e));
            *next_location = next_location.checked_add(1).ok_or("uniform location space exhausted")?;
        }
    }
    // Attributes: explicit layout, then bindAttribLocation, then first free.
    let mut attributes: Vec<Attribute> = Vec::new();
    let mut taken = vec![false; MAX_VERTEX_ATTRIBS as usize];
    let inputs: Vec<&Interface> = used(&vertex, Storage::VertexIn).filter(|i| i.used).collect();
    let place = |loc: u32, a: &Interface, attributes: &mut Vec<Attribute>, taken: &mut Vec<bool>| -> Result<(), String> {
        let n = attribute_slots(&a.ty);
        if loc + n > MAX_VERTEX_ATTRIBS {
            return Err(format!("attribute '{}' location out of range", a.name));
        }
        for k in loc..loc + n {
            if taken[k as usize] {
                return Err(format!("attribute '{}' is aliased with another attribute", a.name));
            }
            taken[k as usize] = true;
        }
        attributes.push(Attribute { name: a.name.clone(), location: loc, ty: a.ty.clone(), addr: a.addr });
        Ok(())
    };
    for a in &inputs {
        if let Some(loc) = a.location {
            place(loc, a, &mut attributes, &mut taken)?;
        }
    }
    for a in &inputs {
        if a.location.is_none() {
            if let Some(&loc) = bindings.get(&a.name) {
                place(loc, a, &mut attributes, &mut taken)?;
            }
        }
    }
    for a in &inputs {
        if a.location.is_none() && !bindings.contains_key(&a.name) {
            let n = attribute_slots(&a.ty) as usize;
            let loc = (0..=MAX_VERTEX_ATTRIBS as usize - n).find(|&s| taken[s..s + n].iter().all(|t| !t)).ok_or("too many active attributes")?;
            place(loc as u32, a, &mut attributes, &mut taken)?;
        }
    }
    // Fragment output.
    let color = if es3 {
        let outs: Vec<&Interface> = used(&fragment, Storage::FragOut).collect();
        outs.iter()
            .find(|o| o.location.unwrap_or(0) == 0)
            .map(|o| (o.addr, o.ty.scalar_kind().or_else(|| o.ty.element().scalar_kind()).unwrap_or(Scalar::Float)))
    } else {
        let written = |n: &str| fragment.builtins.iter().find(|b| b.0 == n).filter(|b| b.3).map(|b| b.1);
        written("gl_FragColor").or_else(|| written("gl_FragData")).map(|a| (a, Scalar::Float))
    };
    // GL_EXT_draw_buffers (WebGL 1): gl_FragData[i] goes to draw buffer i, and gl_FragColor is
    // broadcast to every draw buffer.
    let mut es1_outputs = Vec::new();
    if !es3 {
        let data = fragment.builtins.iter().find(|b| b.0 == "gl_FragData");
        let buffers = data.and_then(|b| b.2.array).unwrap_or(1) as usize;
        if let (Some(data), true) = (data, buffers > 1) {
            let colored = fragment.builtins.iter().find(|b| b.0 == "gl_FragColor").filter(|b| b.3).map(|b| b.1);
            for loc in 1..buffers.min(4) {
                if data.3 {
                    es1_outputs.push((loc, data.1 + 4 * loc as u32));
                } else if let Some(a) = colored {
                    es1_outputs.push((loc, a));
                }
            }
        }
    }
    // Base type of the output written to each draw buffer (location).
    let mut output_kinds = [None; 4];
    if let Some((_, kind)) = color {
        output_kinds[0] = Some(kind);
    }
    let mut extra_outputs = Vec::new();
    for &(loc, _) in &es1_outputs {
        output_kinds[loc] = Some(Scalar::Float);
    }
    extra_outputs.extend(es1_outputs);
    if es3 {
        for o in used(&fragment, Storage::FragOut) {
            let kind = o.ty.element().scalar_kind().unwrap_or(Scalar::Float);
            for i in 0..o.ty.array.unwrap_or(1) {
                if let Some(slot) = output_kinds.get_mut((o.location.unwrap_or(0) + i) as usize) {
                    *slot = Some(kind);
                }
            }
        }
        for o in used(&fragment, Storage::FragOut) {
            let base = o.location.unwrap_or(0);
            let stride = o.ty.element().cells() as u32;
            for i in 0..o.ty.array.unwrap_or(1) {
                let loc = (base + i) as usize;
                if loc > 0 {
                    extra_outputs.push((loc, o.addr + i * stride));
                }
            }
        }
    }
    let b = |c: &Compiled, n: &str| c.builtins.iter().find(|x| x.0 == n).map(|x| x.1);
    let bu = |c: &Compiled, n: &str| c.builtins.iter().find(|x| x.0 == n && x.3).map(|x| x.1);
    let position = b(&vertex, "gl_Position").unwrap_or(0);
    let point_size = bu(&vertex, "gl_PointSize");
    let mut executable = Executable {
        emitted: None,
        independent_vertices: false,
        position,
        point_size,
        color,
        extra_outputs,
        output_kinds,
        frag_depth: bu(&fragment, "gl_FragDepth").or_else(|| bu(&fragment, "gl_FragDepthEXT")),
        frag_coord: bu(&fragment, "gl_FragCoord"),
        front_facing: bu(&fragment, "gl_FrontFacing"),
        point_coord: bu(&fragment, "gl_PointCoord"),
        vertex_id: bu(&vertex, "gl_VertexID"),
        instance_id: bu(&vertex, "gl_InstanceID"),
        vertex,
        fragment,
        attributes,
        varyings,
        uniforms: slots,
        blocks,
        feedback: Vec::new(),
        feedback_mode: 0x8C8C,
        locations,
    };
    executable.independent_vertices = executable.computes_independent_vertices();
    Ok(executable)
}

fn precision_matters(t: &Type) -> bool {
    !matches!(t.base, Base::Vector(Scalar::Bool, _) | Base::Struct(_))
}

impl Executable {
    pub fn attribute_location(&self, name: &str) -> i32 {
        self.attributes.iter().find(|a| a.name == name).map_or(-1, |a| a.location as i32)
    }
    /// Resolves `name`, `name[i]`, `s.f`, `a[2].f[1]` to a location.
    pub fn uniform_location(&self, name: &str) -> Option<i32> {
        if let Some(s) = self.uniforms.iter().find(|s| s.name == name || (s.size >= 1 && s.base_name == name)) {
            return Some(s.first);
        }
        // Trailing array index on an array-of-basic-type leaf.
        let open = name.rfind('[')?;
        if !name.ends_with(']') {
            return None;
        }
        let idx: u32 = name[open + 1..name.len() - 1].parse().ok()?;
        if name[open + 1..name.len() - 1].starts_with('+') || (name[open + 1..name.len() - 1].len() > 1 && name[open + 1..].starts_with('0')) {
            return None;
        }
        let base = &name[..open];
        let s = self.uniforms.iter().find(|s| s.base_name == base && s.name != s.base_name)?;
        (idx < s.size).then(|| s.first + idx as i32)
    }
    pub fn active_uniforms(&self) -> Vec<ActiveInfo> {
        self.uniforms.iter().map(|s| ActiveInfo { name: s.name.clone(), size: s.size as i32, kind: gl_kind(&s.ty) }).collect()
    }
    pub fn active_attributes(&self) -> Vec<ActiveInfo> {
        self.attributes.iter().map(|a| ActiveInfo { name: a.name.clone(), size: 1, kind: gl_kind(&a.ty) }).collect()
    }
    pub fn slot(&self, location: i32) -> Option<(&UniformSlot, u32)> {
        let (i, e) = *self.locations.get(&location)?;
        Some((&self.uniforms[i], e))
    }
    /// Writes `cells` for consecutive elements starting at `location`.
    pub fn write_uniform(&self, memory: &mut Memory, location: i32, cells: &[u32]) {
        let Some(&(i, e)) = self.locations.get(&location) else { return };
        let s = &self.uniforms[i];
        let stride = s.ty.cells() as u32;
        let max = ((s.size - e) * stride) as usize;
        let cells = &cells[..cells.len().min(max)];
        let off = e * stride;
        for (mem, addr) in [(&mut memory.vs, s.vs), (&mut memory.fs, s.fs)] {
            if let Some(a) = addr {
                let a = (a + off) as usize;
                mem[a..a + cells.len()].copy_from_slice(cells);
            }
        }
    }
    pub fn read_uniform(&self, memory: &Memory, location: i32) -> Option<(Vec<u32>, Type)> {
        let (s, e) = self.slot(location)?;
        let stride = s.ty.cells() as u32;
        let (mem, a) = match (s.vs, s.fs) {
            (Some(a), _) => (&memory.vs, a),
            (None, Some(a)) => (&memory.fs, a),
            _ => return None,
        };
        let a = (a + e * stride) as usize;
        Some((mem[a..a + stride as usize].to_vec(), s.ty.clone()))
    }
    /// Texture units referenced by active samplers, with their sampler types.
    pub fn samplers(&self, memory: &Memory) -> Vec<(u32, Type)> {
        let mut out = Vec::new();
        for s in &self.uniforms {
            if s.ty.is_sampler() {
                for e in 0..s.size {
                    if let Some((cells, _)) = self.read_uniform(memory, s.first + e as i32) {
                        out.push((cells[0], s.ty.clone()));
                    }
                }
            }
        }
        out
    }
    pub fn uniform_precision(&self) -> Option<Precision> {
        None
    }
}

fn round(x: u64, a: u64) -> u64 {
    x.div_ceil(a).saturating_mul(a)
}

/// std140 base alignment and size of a type (GLES 3.0 §2.12.6.4).
/// Compute the padded size in wide arithmetic before flattening any array.
fn std140(t: &Type, row_major: bool) -> (u64, u64) {
    if let Some(n) = t.array {
        let (a, s) = std140(&t.element(), row_major);
        let stride = round(s, 16.max(a));
        return (round(a, 16), stride.saturating_mul(u64::from(n)));
    }
    match &t.base {
        Base::Vector(_, 1) => (4, 4),
        Base::Vector(_, 2) => (8, 8),
        Base::Vector(_, n) => (16, 4 * u64::from(*n)),
        Base::Matrix(c, r) => {
            let vectors = if row_major { *r } else { *c };
            (16, 16 * u64::from(vectors))
        }
        Base::Struct(s) => {
            let mut off = 0;
            let mut align = 16;
            for (_, f) in &s.fields {
                let (a, sz) = std140(f, row_major);
                align = align.max(a);
                off = round(off, a).saturating_add(sz);
            }
            (round(align, 16), round(off, 16))
        }
        _ => (4, 4),
    }
}

/// Flattens a block into member leaves with offsets and cell positions.
fn std140_block(b: &crate::glsl::BlockInfo) -> Result<(Vec<BlockMember>, u32), String> {
    let Base::Struct(s) = &b.ty.base else { return Err("invalid uniform block".into()) };
    let mut out = Vec::new();
    let mut off = 0u64;
    let mut cell = 0u32;
    let prefix = |f: &str| match &b.instance { Some(_) => format!("{}.{f}", b.name), None => f.to_string() };
    for (k, (f, t)) in s.fields.iter().enumerate() {
        let rm = b.row_major.get(k).copied().unwrap_or(false);
        let (a, size) = std140(t, rm);
        off = round(off, a);
        let end = off.saturating_add(size);
        if end > MAX_UNIFORM_BLOCK_SIZE {
            return Err(format!("uniform block '{}' exceeds MAX_UNIFORM_BLOCK_SIZE", b.name));
        }
        leaves140(&prefix(f), t, off, cell, rm, &mut out);
        off = end;
        cell += t.cells() as u32;
    }
    // The limit is a multiple of the final block alignment.
    Ok((out, round(off, 16) as u32))
}

// Every leaf, stride and byte offset fits in its already checked member.
fn leaves140(name: &str, t: &Type, offset: u64, cell: u32, row_major: bool, out: &mut Vec<BlockMember>) {
    match (&t.base, t.array) {
        (Base::Struct(_), Some(n)) => {
            let (a, size) = std140(&t.element(), row_major);
            let stride = round(size, 16.max(a));
            let cells = t.element().cells() as u32;
            for i in 0..n {
                leaves140(&format!("{name}[{i}]"), &t.element(), offset + u64::from(i) * stride, cell + i * cells, row_major, out);
            }
        }
        (Base::Struct(s), None) => {
            let mut off = offset;
            let mut c = cell;
            for (f, ft) in &s.fields {
                let (a, size) = std140(ft, row_major);
                off = round(off, a);
                leaves140(&format!("{name}.{f}"), ft, off, c, row_major, out);
                off += size;
                c += ft.cells() as u32;
            }
        }
        (_, n) => {
            let elem = t.element();
            let (a, size) = std140(&elem, row_major);
            let array_stride = if n.is_some() { round(size, 16.max(a)) } else { 0 };
            let matrix_stride = if elem.is_matrix() { 16 } else { 0 };
            out.push(BlockMember {
                name: if n.is_some() { format!("{name}[0]") } else { name.to_string() },
                ty: elem,
                size: n.unwrap_or(1),
                offset: offset as u32,
                array_stride: array_stride as u32,
                matrix_stride,
                row_major: row_major && matrix_stride != 0,
                cell,
            });
        }
    }
}

impl Executable {
    /// Copies uniform buffer contents into the stage memories (std140 decode).
    pub fn load_blocks(&self, vs: &mut [u32], fs: &mut [u32], data: &dyn Fn(u32) -> Option<Vec<u8>>) {
        for (bi, b) in self.blocks.iter().enumerate() {
            let _ = bi;
            for instance in 0..b.instances {
                let Some(bytes) = data(b.binding + instance) else { continue };
                let per = b.cells / b.instances;
                for m in &b.members {
                    let elem_cells = m.ty.cells() as u32;
                    for e in 0..m.size {
                        let base = m.offset + e * m.array_stride;
                        let cells = elem_cells as usize;
                        let mut vals = vec![0u32; cells];
                        match m.ty.base {
                            Base::Matrix(c, r) => {
                                for col in 0..c as u32 {
                                    for row in 0..r as u32 {
                                        let at = if m.row_major { base + row * 16 + col * 4 } else { base + col * 16 + row * 4 };
                                        vals[(col * r as u32 + row) as usize] = word(&bytes, at);
                                    }
                                }
                            }
                            _ => {
                                for (i, v) in vals.iter_mut().enumerate() {
                                    *v = word(&bytes, base + i as u32 * 4);
                                }
                            }
                        }
                        if m.ty.scalar_kind() == Some(Scalar::Bool) {
                            for v in vals.iter_mut() {
                                *v = (*v != 0) as u32;
                            }
                        }
                        let dst = instance * per + m.cell + e * elem_cells;
                        for (mem, addr) in [(&mut *vs, b.vs), (&mut *fs, b.fs)] {
                            if let Some(a) = addr {
                                let a = (a + dst) as usize;
                                mem[a..a + cells].copy_from_slice(&vals);
                            }
                        }
                    }
                }
            }
        }
    }
}

fn word(bytes: &[u8], at: u32) -> u32 {
    let a = at as usize;
    bytes.get(a..a + 4).map_or(0, |w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]))
}

#[cfg(test)]
pub(crate) fn pack_uniforms_for_tests(items: Vec<(u32, u32)>, rows: u32) -> bool {
    pack_uniforms(items, rows)
}
