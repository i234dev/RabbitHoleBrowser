//! Homogeneous clipping, perspective interpolation and triangle rasterization.
use super::*;
const MAX_WORK: usize = 32 * 1024 * 1024;
const MAX_INSTANCES: u32 = 1024;
const MAX_INSTANCE_VERTICES: usize = 262_144;
const MAX_PREPARED_BYTES: usize = 64 * 1024 * 1024;
#[derive(Clone)]
struct Vertex {
    position: [f64; 4],
    varyings: Vec<f64>,
}
impl Vertex {
    fn lerp(&self, b: &Self, t: f64) -> Self {
        let mut position = [0.; 4];
        for (i, p) in position.iter_mut().enumerate() {
            *p = self.position[i] + (b.position[i] - self.position[i]) * t;
        }
        Self {
            position,
            varyings: self
                .varyings
                .iter()
                .zip(&b.varyings)
                .map(|(a, b)| a + (b - a) * t)
                .collect(),
        }
    }
}
struct Screen {
    position: [f64; 3],
    inverse_w: f64,
    varyings: Vec<f64>,
}
struct Triangle {
    vertices: [Screen; 3],
    bounds: [i64; 4],
    area: f64,
    front_facing: bool,
}
fn edge(a: &Screen, b: &Screen, x: f64, y: f64) -> f64 {
    (b.position[0] - a.position[0]) * (y - a.position[1])
        - (b.position[1] - a.position[1]) * (x - a.position[0])
}
fn inclusive(a: &Screen, b: &Screen) -> bool {
    let (dx, dy) = (b.position[0] - a.position[0], b.position[1] - a.position[1]);
    dy < 0. || (dy == 0. && dx < 0.)
}
fn distance(v: &Vertex, plane: usize) -> f64 {
    let axis = plane / 2;
    v.position[3]
        + if plane % 2 == 0 {
            v.position[axis]
        } else {
            -v.position[axis]
        }
}
fn clip(vertices: [Vertex; 3]) -> Vec<Vertex> {
    let mut polygon = vertices.to_vec();
    for plane in 0..6 {
        if polygon.is_empty() {
            break;
        }
        let mut out = Vec::new();
        let mut a = polygon.last().unwrap();
        let mut da = distance(a, plane);
        for b in &polygon {
            let db = distance(b, plane);
            if (da >= 0.) != (db >= 0.) {
                let t = da / (da - db);
                out.push(a.lerp(b, t));
            }
            if db >= 0. {
                out.push(b.clone());
            }
            a = b;
            da = db;
        }
        polygon = out;
    }
    polygon
}
impl Context {
    pub(super) fn draw(&mut self, mode: u32, indices: &[u32]) -> Result<()> {
        self.draw_instances(mode, indices, 1)
    }
    pub(super) fn draw_instances(
        &mut self,
        mode: u32,
        indices: &[u32],
        instances: u32,
    ) -> Result<()> {
        self.with_draw_framebuffer(|ctx| ctx.draw_instances_current(mode, indices, instances))
    }
    fn draw_instances_current(&mut self, mode: u32, indices: &[u32], instances: u32) -> Result<()> {
        let executable = self
            .programs
            .get(&self.current_program)
            .and_then(|p| p.executable.as_ref())
            .ok_or(Error::InvalidOperation)?
            .clone();
        self.validate_arrays_for_instances(indices.iter().copied().max(), instances)?;
        self.validate_samplers(&executable)?;
        if indices.len() < 3 || instances == 0 {
            return Ok(());
        }
        let mut vmem = executable.vs_mem.clone();
        let mut fmem = executable.fs_mem.clone();
        let vertex_work = indices
            .len()
            .checked_mul(instances as usize)
            .ok_or(Error::OutOfMemory)?;
        let mut work = vertex_work
            .checked_mul(executable.vertex.program.code.len().max(1))
            .ok_or(Error::OutOfMemory)?;
        if instances > MAX_INSTANCES || vertex_work > MAX_INSTANCE_VERTICES || work > MAX_WORK {
            return Err(Error::OutOfMemory);
        }
        let rect = self.clip_rect(true);
        if rect[0] >= rect[2] || rect[1] >= rect[3] {
            return Ok(());
        }
        let mut triangles = Vec::new();
        let mut prepared_bytes = 0usize;
        for instance in 0..instances {
            let mut vertices = Vec::new();
            vertices
                .try_reserve_exact(indices.len())
                .map_err(|_| Error::OutOfMemory)?;
            for &index in indices {
                for a in &executable.attributes {
                    self.write_attribute(a, index, instance, &mut vmem);
                }
                if let Some(at) = executable.vertex_id {
                    vmem[at as usize] = index;
                }
                if let Some(at) = executable.instance_id {
                    vmem[at as usize] = instance;
                }
                if executable.vertex.run(&mut vmem, &TexAccess(self)) == glsl::Outcome::Aborted {
                    return Err(Error::OutOfMemory);
                }
                let p = executable.position as usize;
                let position = std::array::from_fn(|i| f32::from_bits(vmem[p + i]) as f64);
                let mut varyings = Vec::new();
                for v in &executable.varyings {
                    let cells = &vmem[v.vs as usize..(v.vs + v.cells) as usize];
                    if v.float {
                        varyings.extend(cells.iter().map(|c| f32::from_bits(*c) as f64));
                    } else {
                        varyings.extend(cells.iter().map(|c| *c as f64));
                    }
                }
                vertices.push(Vertex { position, varyings });
            }
            let count = if mode == gl::TRIANGLES {
                vertices.len() / 3
            } else {
                vertices.len() - 2
            };
            for i in 0..count {
                let ix = match mode {
                    gl::TRIANGLES => [i * 3, i * 3 + 1, i * 3 + 2],
                    gl::TRIANGLE_FAN => [0, i + 1, i + 2],
                    _ => {
                        if i % 2 == 0 {
                            [i, i + 1, i + 2]
                        } else {
                            [i + 1, i, i + 2]
                        }
                    }
                };
                let input = ix.map(|i| vertices[i].clone());
                if input
                    .iter()
                    .any(|v| v.position.iter().any(|v| !v.is_finite()))
                {
                    continue;
                }
                let polygon = clip(input);
                for i in 1..polygon.len().saturating_sub(1) {
                    let p = [&polygon[0], &polygon[i], &polygon[i + 1]];
                    if p.iter().any(|v| v.position[3] <= 0.) {
                        continue;
                    }
                    let mut v = p.map(|v| {
                        let iw = 1. / v.position[3];
                        Screen {
                            position: [
                                self.viewport[0] as f64
                                    + (v.position[0] * iw + 1.) * 0.5 * self.viewport[2] as f64,
                                self.viewport[1] as f64
                                    + (v.position[1] * iw + 1.) * 0.5 * self.viewport[3] as f64,
                                v.position[2] * iw,
                            ],
                            inverse_w: iw,
                            varyings: v.varyings.clone(),
                        }
                    });
                    let mut area = edge(&v[0], &v[1], v[2].position[0], v[2].position[1]);
                    if area == 0. || !area.is_finite() {
                        continue;
                    }
                    // Preserve the projected polygon's original orientation.
                    // The swap below only canonicalizes coverage edge tests.
                    let front_facing = (area > 0.) == (self.front_face == gl::CCW);
                    if area < 0. {
                        v.swap(1, 2);
                        area = -area;
                    }
                    let minx = v
                        .iter()
                        .map(|v| v.position[0])
                        .fold(f64::INFINITY, f64::min)
                        .floor() as i64;
                    let miny = v
                        .iter()
                        .map(|v| v.position[1])
                        .fold(f64::INFINITY, f64::min)
                        .floor() as i64;
                    let maxx = v
                        .iter()
                        .map(|v| v.position[0])
                        .fold(f64::NEG_INFINITY, f64::max)
                        .ceil() as i64;
                    let maxy = v
                        .iter()
                        .map(|v| v.position[1])
                        .fold(f64::NEG_INFINITY, f64::max)
                        .ceil() as i64;
                    let bounds = [
                        minx.max(rect[0]),
                        miny.max(rect[1]),
                        maxx.min(rect[2]),
                        maxy.min(rect[3]),
                    ];
                    if bounds[2] <= bounds[0] || bounds[3] <= bounds[1] {
                        continue;
                    }
                    let samples =
                        (bounds[2] - bounds[0]) as usize * (bounds[3] - bounds[1]) as usize;
                    work = work
                        .checked_add(
                            samples
                                .saturating_mul(executable.fragment.program.code.len() / 4 + v[0].varyings.len() + 1),
                        )
                        .ok_or(Error::OutOfMemory)?;
                    if work > MAX_WORK {
                        return Err(Error::OutOfMemory);
                    }
                    let bytes = std::mem::size_of::<Triangle>()
                        + v.iter()
                            .map(|v| v.varyings.len() * std::mem::size_of::<f64>())
                            .sum::<usize>();
                    prepared_bytes = prepared_bytes
                        .checked_add(bytes)
                        .ok_or(Error::OutOfMemory)?;
                    if prepared_bytes > MAX_PREPARED_BYTES {
                        return Err(Error::OutOfMemory);
                    }
                    triangles.try_reserve(1).map_err(|_| Error::OutOfMemory)?;
                    triangles.push(Triangle {
                        vertices: v,
                        bounds,
                        area,
                        front_facing,
                    });
                }
            }
        } // Prepare every instance before the first framebuffer write.
          // All array ranges, indices and resource budgets were checked
          // before the first pixel changes. Error draws leave the buffer intact.
        for triangle in triangles {
            self.rasterize(&triangle, &executable, &mut fmem);
        }
        Ok(())
    }
    fn rasterize(&mut self, t: &Triangle, e: &Executable, fmem: &mut [u32]) {
        let v = &t.vertices;
        let inc = [
            inclusive(&v[1], &v[2]),
            inclusive(&v[2], &v[0]),
            inclusive(&v[0], &v[1]),
        ];
        for y in t.bounds[1]..t.bounds[3] {
            for x in t.bounds[0]..t.bounds[2] {
                let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
                let edges = [
                    edge(&v[1], &v[2], px, py),
                    edge(&v[2], &v[0], px, py),
                    edge(&v[0], &v[1], px, py),
                ];
                if edges
                    .iter()
                    .zip(inc)
                    .any(|(&a, inclusive)| a < 0. || (a == 0. && !inclusive))
                {
                    continue;
                }
                let bary = edges.map(|a| a / t.area);
                let depth = (bary
                    .iter()
                    .zip(v)
                    .map(|(b, v)| b * v.position[2])
                    .sum::<f64>()
                    * 0.5
                    + 0.5)
                    .clamp(0., 1.) as f32;
                let at = self.pixel_index(x, y);
                let stored_depth = self.stored_depth(depth);
                if self.depth_test {
                    let old = self.depth[at];
                    let pass = match self.depth_func {
                        gl::NEVER => false,
                        gl::LESS => stored_depth < old,
                        gl::EQUAL => stored_depth == old,
                        gl::LEQUAL => stored_depth <= old,
                        gl::GREATER => stored_depth > old,
                        gl::NOTEQUAL => stored_depth != old,
                        gl::GEQUAL => stored_depth >= old,
                        _ => true,
                    };
                    if !pass {
                        continue;
                    }
                }
                let iw = bary
                    .iter()
                    .zip(v)
                    .map(|(b, v)| b * v.inverse_w)
                    .sum::<f64>();
                if iw <= 0. || !iw.is_finite() {
                    continue;
                }
                let mut offset = 0;
                for var in &e.varyings {
                    for j in 0..var.cells as usize {
                        let cell = if var.flat || !var.float {
                            let raw = v[0].varyings[offset + j];
                            if var.float { (raw as f32).to_bits() } else { raw as u32 }
                        } else {
                            ((bary.iter().zip(v).map(|(b, v)| b * v.varyings[offset + j] * v.inverse_w).sum::<f64>() / iw) as f32).to_bits()
                        };
                        fmem[var.fs as usize + j] = cell;
                    }
                    offset += var.cells as usize;
                }
                if let Some(a) = e.frag_coord {
                    let a = a as usize;
                    fmem[a..a + 4].copy_from_slice(&[(px as f32).to_bits(), (py as f32).to_bits(), depth.to_bits(), (iw as f32).to_bits()]);
                }
                if let Some(a) = e.front_facing {
                    fmem[a as usize] = t.front_facing as u32;
                }
                if e.fragment.run(fmem, &TexAccess(self)) != glsl::Outcome::Done {
                    continue;
                }
                let Some((color_at, _kind)) = e.color else { continue };
                let c = color_at as usize;
                // Blend normalized source and destination before applying write masks.
                // Buffer bytes stay raw RGBA; canvas premultiplication is separate.
                let source = std::array::from_fn(|k| clamp(f32::from_bits(fmem[c + k])));
                let destination = std::array::from_fn(|k| self.rgba[at * 4 + k] as f32 / 255.);
                let mut color = self.blend.apply(source, destination);
                if !self.alpha_channel {
                    color[3] = 1.;
                }
                for k in 0..4 {
                    if self.color_mask[k] {
                        self.rgba[at * 4 + k] = byte(color[k]);
                    }
                }
                if self.depth_test && self.depth_mask {
                    self.depth[at] = stored_depth;
                }
            }
        }
    }
}

/// Texture access for shader execution.
pub(super) struct TexAccess<'a>(pub(super) &'a Context);
impl glsl::Textures for TexAccess<'_> {
    fn sample(&self, unit: u32, dim: glsl::types::SamplerDim, coord: [f32; 3], lod: Option<f32>, bias: f32, offset: [i32; 3], compare: Option<f32>) -> [u32; 4] {
        self.0.sample(unit, dim, coord, lod, bias, offset, compare)
    }
    fn fetch(&self, unit: u32, dim: glsl::types::SamplerDim, coord: [i32; 3], lod: i32, offset: [i32; 3]) -> [u32; 4] {
        self.0.fetch(unit, dim, [coord[0] + offset[0], coord[1] + offset[1], coord[2] + offset[2]], lod)
    }
    fn size(&self, unit: u32, dim: glsl::types::SamplerDim, lod: i32) -> [i32; 3] {
        self.0.unit_level_size(unit, dim, lod)
    }
}
