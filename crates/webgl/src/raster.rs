//! Homogeneous clipping, perspective interpolation and triangle rasterization.
use super::*;
/// Guard against runaway draws; large scenes are slow in software but must still draw.
const MAX_WORK: usize = 2 * 1024 * 1024 * 1024;
// A terminal grid draws one instance per cell: thousands per call.
pub(super) const MAX_INSTANCES: u32 = 1 << 20;
const MAX_INSTANCE_VERTICES: usize = 4_194_304;
const MAX_PREPARED_BYTES: usize = 64 * 1024 * 1024;
/// Vertex shader work (runs x instructions, loops not counted) from which it
/// is shared out over the raster threads.
const PARALLEL_VERTEX_WORK: usize = 256 * 1024;
/// Vertices a thread takes at a time.
const VERTEX_CHUNK: usize = 256;
/// Vertex outputs of several instances held at once, when split.
const VERTEX_BATCH: usize = 64 * 1024;
#[cfg(test)]
static VERTEX_THREADS: std::sync::Mutex<Vec<std::thread::ThreadId>> = std::sync::Mutex::new(Vec::new());

/// A draw that passed every check and has something to do.
struct Checked {
    executable: std::sync::Arc<Executable>,
    memory: std::sync::Arc<crate::program::Memory>,
    lines: bool,
    capture: bool,
}

/// Vertices transform feedback records for `n` vertices of one instance.
fn feedback_vertices(mode: u32, n: usize) -> usize {
    match mode {
        gl::POINTS => n,
        gl::LINES => n / 2 * 2,
        gl::LINE_STRIP => 2 * n.saturating_sub(1),
        gl::LINE_LOOP => 2 * n,
        gl::TRIANGLES => n / 3 * 3,
        _ => 3 * n.saturating_sub(2),
    }
}

/// What one run of the vertex shader produced.
struct Shaded {
    vertex: Vertex,
    captured: Vec<u32>,
}

/// The distinct indices in first-use order, and where each position of
/// `indices` finds its own; `None` when none repeats.
fn unique_indices(indices: &[u32]) -> (std::borrow::Cow<'_, [u32]>, Option<Vec<u32>>) {
    let (Some(&low), Some(&high)) = (indices.iter().min(), indices.iter().max()) else { return (indices.into(), None) };
    let range = (high - low) as usize + 1;
    let mut unique = Vec::new();
    let mut slots = Vec::with_capacity(indices.len());
    let mut add = |at: &mut u32, index: u32| {
        if *at == u32::MAX {
            *at = unique.len() as u32;
            unique.push(index);
        }
        slots.push(*at);
    };
    // A table over the range of the indices, unless they are far apart.
    if range <= indices.len().saturating_mul(4) + 1024 {
        let mut table = vec![u32::MAX; range];
        indices.iter().for_each(|&i| add(&mut table[(i - low) as usize], i));
    } else {
        let mut table = std::collections::HashMap::new();
        indices.iter().for_each(|&i| add(table.entry(i).or_insert(u32::MAX), i));
    }
    if unique.len() == indices.len() {
        (indices.into(), None)
    } else {
        (unique.into(), Some(slots))
    }
}

#[derive(Clone)]
struct Vertex {
    position: [f64; 4],
    varyings: Vec<f64>,
    point_size: f64,
}
impl Vertex {
    fn lerp(&self, b: &Self, t: f64) -> Self {
        let mut position = [0.; 4];
        for (i, p) in position.iter_mut().enumerate() {
            *p = self.position[i] + (b.position[i] - self.position[i]) * t;
        }
        Self {
            position,
            point_size: self.point_size,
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
        // Framebuffer completeness is checked first, then the WebGL stencil rule.
        self.with_draw_framebuffer(|ctx| {
            ctx.validate_stencil_faces()?;
            ctx.validate_output_types()?;
            ctx.draw_instances_current(mode, indices, instances)
        })
    }
    /// ES 3.0 §4.2.1: an output must have the base type of the draw buffer it writes.
    pub(super) fn validate_output_types(&self) -> Result<()> {
        let Some(e) = self.programs.get(&self.current_program).and_then(|p| p.executable.as_ref()) else { return Ok(()) };
        use framebuffer::BufferKind::*;
        use glsl::types::Scalar;
        if self.blends_unsupported_floats() {
            return Err(Error::InvalidOperation);
        }
        // WebGL 2 §5.x: an active draw buffer without a matching output is an error
        // unless nothing can be written (rasterizer discard or a fully closed color mask).
        let writes = !self.rasterizer_discard && self.color_mask.iter().any(|m| *m);
        for (kind, output) in self.draw_buffer_kinds().iter().zip(e.output_kinds) {
            if kind.is_some() && output.is_none() && writes && self.webgl2() && self.draw_framebuffer != 0 {
                return Err(Error::InvalidOperation);
            }
            if let (Some(kind), Some(output)) = (kind, output) {
                let ok = matches!((kind, output), (Normalized | Float, Scalar::Float) | (Int, Scalar::Int) | (Uint, Scalar::Uint));
                if !ok {
                    return Err(Error::InvalidOperation);
                }
            }
        }
        Ok(())
    }
    /// WebGL 1.0 §6.11: with a stencil buffer and the stencil test on, front and back
    /// must agree on the reference value (clamped) and on both masks within its bits.
    pub(super) fn validate_stencil_faces(&self) -> Result<()> {
        if !self.stencil_test {
            return Ok(());
        }
        if !self.draw_has_stencil() {
            return Ok(());
        }
        let [front, back] = self.stencil_ops;
        let reference = |r: u32| (r as i32).clamp(0, 255);
        if reference(front[1]) != reference(back[1]) || front[2] & 0xFF != back[2] & 0xFF || front[6] & 0xFF != back[6] & 0xFF {
            return Err(Error::InvalidOperation);
        }
        Ok(())
    }
    /// Every check of a draw that both paths make, for `len` vertices reading
    /// up to vertex `max`. `None`: the draw does nothing and is no error.
    fn draw_checks(&mut self, mode: u32, max: Option<u32>, len: usize, instances: u32) -> Result<Option<Checked>> {
        let executable = self
            .programs
            .get(&self.current_program)
            .and_then(|p| p.executable.as_ref())
            .ok_or(Error::InvalidOperation)?
            .clone();
        self.validate_arrays_for_instances(max, instances)?;
        let memory = self.programs[&self.current_program].memory.clone();
        self.validate_samplers(&executable, &memory)?;
        self.prime_completeness(&executable, &memory);
        let lines = matches!(mode, gl::LINES | gl::LINE_STRIP | gl::LINE_LOOP);
        let minimum = if mode == gl::POINTS { 1 } else if lines { 2 } else { 3 };
        if len < minimum || instances == 0 {
            return Ok(None);
        }
        // Transform feedback: per-instance captured vertex outputs.
        let capture = {
            let f = &self.feedbacks[&self.current_feedback];
            f.active && !f.paused && !executable.feedback.is_empty()
        };
        if capture {
            let f = &self.feedbacks[&self.current_feedback];
            let ok = match f.mode {
                gl::POINTS => mode == gl::POINTS,
                gl::LINES => lines,
                _ => matches!(mode, gl::TRIANGLES | gl::TRIANGLE_STRIP | gl::TRIANGLE_FAN),
            };
            if !ok {
                return Err(Error::InvalidOperation);
            }
        }
        // Uniform blocks read their bound buffer ranges; a missing or short one is an error.
        for b in &executable.blocks {
            for i in 0..b.instances {
                match self.uniform_slice(b.binding + i) {
                    Some(bytes) if bytes.len() as u32 >= b.data_size => {}
                    _ => return Err(Error::InvalidOperation),
                }
            }
        }
        Ok(Some(Checked { executable, memory, lines, capture }))
    }
    /// The cut of a remote context, where validation is complete.
    pub(super) fn draw_remote_current(&mut self, mode: u32, max: Option<u32>, len: usize, call: crate::device::DrawCall) -> Result<()> {
        let Some(Checked { executable, capture, .. }) = self.draw_checks(mode, max, len, call.instances)? else { return Ok(()) };
        self.refuse_in_feedback(&call)?;
        // (The interpreter's work limits do not apply; the sizes do.)
        let vertex_work = len.checked_mul(call.instances as usize).ok_or(Error::OutOfMemory)?;
        if call.instances > MAX_INSTANCES || vertex_work > MAX_INSTANCE_VERTICES {
            return Err(Error::OutOfMemory);
        }
        self.before_default_write();
        let rect = self.clip_rect(true);
        if rect[0] >= rect[2] || rect[1] >= rect[3] {
            return Ok(());
        }
        let feedback = match capture {
            true => Some(self.check_feedback(&executable, feedback_vertices(mode, len) * call.instances as usize)?),
            false => None,
        };
        self.device_call(|d, cx| d.draw(cx, &call))?;
        if let Some(streams) = feedback {
            for id in self.advance_feedback(mode, &streams) {
                self.gpu_written.insert(id);
                self.buffer_changed(id);
            }
        }
        Ok(())
    }
    /// GLES 3.0 §2.15.2 (and WebGL 2): while transform feedback is active and
    /// not paused, no indexed draw, no other mode than its primitive mode and no
    /// other program. The driver would refuse; the software path allows them.
    fn refuse_in_feedback(&self, call: &crate::device::DrawCall) -> Result<()> {
        let f = &self.feedbacks[&self.current_feedback];
        if f.active && !f.paused && (call.index.is_some() || call.mode != f.mode || f.program != self.current_program) {
            return Err(Error::InvalidOperation);
        }
        Ok(())
    }
    fn draw_instances_current(&mut self, mode: u32, indices: &[u32], instances: u32) -> Result<()> {
        let Some(Checked { executable, memory, lines, capture }) = self.draw_checks(mode, indices.iter().copied().max(), indices.len(), instances)? else { return Ok(()) };
        let mut points: Vec<Vertex> = Vec::new();
        let mut captured: Vec<Vec<u32>> = Vec::new();
        let mut segments: Vec<[Vertex; 2]> = Vec::new();
        let mut vmem = memory.vs.clone();
        let mut fmem = memory.fs.clone();
        executable.load_blocks(&mut vmem, &mut fmem, &|binding| self.uniform_range(binding));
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
        // Validation is complete: a draw that can wait stops before any vertex
        // runs (transform feedback needs the vertex outputs now).
        if !capture && self.stop_to_defer() {
            return Ok(());
        }
        self.before_default_write();
        let rect = self.clip_rect(true);
        if rect[0] >= rect[2] || rect[1] >= rect[3] {
            return Ok(());
        }
        let mut triangles = Vec::new();
        let mut prepared_bytes = 0usize;
        // Indices that repeat are shaded once, when that cannot change anything.
        let independent = executable.independent_vertices;
        #[cfg(test)]
        let independent = independent && !self.serial_vertices;
        let (unique, slots) = if independent { unique_indices(indices) } else { (std::borrow::Cow::Borrowed(indices), None) };
        let slot = |i: usize| slots.as_ref().map_or(i, |s| s[i] as usize);
        let per = unique.len();
        let split = independent && per.saturating_mul(instances as usize).saturating_mul(executable.vertex.program.code.len()) >= PARALLEL_VERTEX_WORK;
        // Instances shaded together: bounded, so their outputs are too.
        let batch = if split { (VERTEX_BATCH / per).max(1) as u32 } else { 1 };
        let mut shaded: Vec<Shaded> = Vec::new();
        let count_vertices = indices.len();
        for instance in 0..instances {
            if instance % batch == 0 {
                drop(std::mem::take(&mut shaded));
                let these = instance..instances.min(instance.saturating_add(batch));
                self.vertex_runs += (per * these.len()) as u64;
                shaded = self.shade_vertices(&executable, &unique, these, &mut vmem, capture, split)?;
            }
            let block = &shaded[(instance % batch) as usize * per..][..per];
            if capture {
                captured.extend((0..count_vertices).map(|i| block[slot(i)].captured.clone()));
            }
            let vertex = |i: usize| &block[slot(i)].vertex;
            if mode == gl::POINTS {
                points.extend((0..count_vertices).map(|i| vertex(i).clone()));
                continue;
            }
            if lines {
                let n = count_vertices;
                let pairs: Vec<(usize, usize)> = match mode {
                    gl::LINES => (0..n / 2).map(|i| (2 * i, 2 * i + 1)).collect(),
                    gl::LINE_STRIP => (0..n - 1).map(|i| (i, i + 1)).collect(),
                    _ => (0..n).map(|i| (i, (i + 1) % n)).collect(),
                };
                for (a, b) in pairs {
                    segments.push([vertex(a).clone(), vertex(b).clone()]);
                }
                continue;
            }
            let count = if mode == gl::TRIANGLES {
                count_vertices / 3
            } else {
                count_vertices - 2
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
                let input = ix.map(|i| vertex(i).clone());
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
                    if self.cull && (self.cull_mode == gl::FRONT_AND_BACK || (self.cull_mode == gl::FRONT) == front_facing) {
                        continue;
                    }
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
        if capture {
            self.write_feedback(&executable, mode, indices.len(), instances, &captured)?;
        }
        if self.rasterizer_discard {
            return Ok(());
        }
        self.rasterize_triangles(&triangles, &executable, &mut fmem, work);
        for points in points.chunks(POINT_BATCH) {
            self.rasterize_points(points, &executable, &mut fmem);
        }
        for s in &segments {
            self.rasterize_line(s, &executable, &mut fmem);
        }
        Ok(())
    }
    /// Runs the vertex shader for `indices` in each of `instances`; the
    /// results are in that order. With `split` the work is shared out over the
    /// raster threads, each with its own copy of the shader's memory: only for
    /// shaders that carry nothing from one vertex to the next.
    fn shade_vertices(&self, e: &Executable, indices: &[u32], instances: std::ops::Range<u32>, vmem: &mut [u32], capture: bool, split: bool) -> Result<Vec<Shaded>> {
        let per = indices.len();
        let n = per * instances.len();
        let mut out: Vec<Option<Shaded>> = Vec::new();
        out.try_reserve_exact(n).map_err(|_| Error::OutOfMemory)?;
        out.resize_with(n, || None);
        let failed = std::sync::atomic::AtomicBool::new(false);
        let run = |at: usize, part: &mut [Option<Shaded>], vmem: &mut [u32]| {
            for (i, to) in part.iter_mut().enumerate() {
                let i = at + i;
                match self.shade_vertex(e, indices[i % per], instances.start + (i / per) as u32, vmem, capture) {
                    Some(v) => *to = Some(v),
                    None => {
                        failed.store(true, std::sync::atomic::Ordering::Relaxed);
                        return;
                    }
                }
            }
        };
        let threads = if split { std::thread::available_parallelism().map_or(1, |t| t.get()).min(MAX_THREADS).min(n.div_ceil(VERTEX_CHUNK)) } else { 1 };
        if threads <= 1 {
            run(0, &mut out, vmem);
        } else {
            let queue = std::sync::Mutex::new(out.chunks_mut(VERTEX_CHUNK).enumerate());
            let base: &[u32] = vmem;
            crate::pool::run_vertices(threads, &|| {
                #[cfg(test)]
                VERTEX_THREADS.lock().unwrap().push(std::thread::current().id());
                let mut local = base.to_vec();
                loop {
                    let next = queue.lock().unwrap().next();
                    let Some((chunk, part)) = next else { break };
                    if failed.load(std::sync::atomic::Ordering::Relaxed) {
                        break;
                    }
                    run(chunk * VERTEX_CHUNK, part, &mut local);
                }
            });
        }
        out.into_iter().collect::<Option<Vec<_>>>().ok_or(Error::OutOfMemory)
    }
    /// One run of the vertex shader; `None` when it was aborted.
    fn shade_vertex(&self, executable: &Executable, index: u32, instance: u32, vmem: &mut [u32], capture: bool) -> Option<Shaded> {
        for a in &executable.attributes {
            self.write_attribute(a, index, instance, vmem);
        }
        if let Some(at) = executable.vertex_id {
            vmem[at as usize] = index;
        }
        if let Some(at) = executable.instance_id {
            vmem[at as usize] = instance;
        }
        if executable.vertex.run(vmem, &TexAccess(self, None)) == glsl::Outcome::Aborted {
            return None;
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
        let point_size = executable.point_size.map_or(1.0, |a| f32::from_bits(vmem[a as usize]) as f64);
        let mut captured = Vec::new();
        if capture {
            for v in &executable.feedback {
                captured.extend_from_slice(&vmem[v.addr as usize..(v.addr + v.cells) as usize]);
            }
        }
        Some(Shaded { vertex: Vertex { position, varyings, point_size }, captured })
    }
    /// Rasterizes the prepared triangles of a draw in order. Large draws split
    /// the framebuffer into bands of rows shaded on several threads; each band
    /// still sees every triangle in draw order, so depth, stencil and blending
    /// results match a serial pass.
    fn rasterize_triangles(&mut self, triangles: &[Triangle], e: &Executable, fmem: &mut [u32], work: usize) {
        if triangles.is_empty() {
            return;
        }
        let parallel = work >= PARALLEL_WORK && self.height as usize > BAND_ROWS;
        self.in_bands(parallel, fmem, &|ctx, band, fmem| {
            for t in triangles {
                if t.bounds[1] < band.rows.1 && t.bounds[3] > band.rows.0 {
                    ctx.rasterize_band(t, e, fmem, band, parallel);
                }
            }
        });
    }
    /// Runs `draw` for every band of rows of the draw images: several of
    /// [`BAND_ROWS`] on the raster threads, each with its own copy of the
    /// shader's memory, or a single one here.
    fn in_bands(&mut self, parallel: bool, fmem: &mut [u32], draw: &(dyn Fn(&Context, &mut Band, &mut [u32]) + Sync)) {
        let (w, h) = (self.width as usize, self.height as usize);
        let rows = if parallel { BAND_ROWS } else { h.max(1) };
        let mut rgba = std::mem::take(&mut self.rgba);
        let mut depth = std::mem::take(&mut self.depth);
        let mut stencil = std::mem::take(&mut self.stencil);
        let mut wide = std::mem::take(&mut self.wide_colors);
        let mut extra = std::mem::take(&mut self.extra_colors);
        // A panic while the images are taken out (WebGL calls catch them and
        // the page keeps running) must still put them back.
        let pass = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            fn split<T>(v: &mut [T], unit: usize) -> Vec<&mut [T]> {
                if v.is_empty() || unit == 0 { Vec::new() } else { v.chunks_mut(unit).collect() }
            }
            let unit = rows * w;
            let mut rgba = split(&mut rgba, unit * 4);
            let mut depth = split(&mut depth, unit);
            let mut stencil = split(&mut stencil, unit);
            let mut wide: Vec<Option<(format::Format, Vec<&mut [[u32; 4]]>)>> = wide.iter_mut().map(|img| img.as_mut().map(|img| (img.fmt, split(&mut img.texels, unit)))).collect();
            let mut extra: Vec<Option<Vec<&mut [u8]>>> = extra.iter_mut().map(|img| img.as_mut().map(|img| split(img, unit * 4))).collect();
            fn take<'a, T>(parts: &mut [&'a mut [T]], b: usize) -> &'a mut [T] {
                parts.get_mut(b).map(std::mem::take).unwrap_or_default()
            }
            let mut bands = Vec::new();
            for b in 0..h.div_ceil(rows) {
                let (r0, r1) = ((b * rows) as i64, ((b + 1) * rows).min(h) as i64);
                let window = if self.drawing_to_texture { (r0, r1) } else { (h as i64 - r1, h as i64 - r0) };
                bands.push(Band {
                    first: b * unit,
                    rows: window,
                    rgba: take(&mut rgba, b),
                    depth: take(&mut depth, b),
                    stencil: take(&mut stencil, b),
                    wide: std::array::from_fn(|i| wide.get_mut(i).and_then(|w| w.as_mut()).map(|(fmt, parts)| (*fmt, take(parts, b)))),
                    extra: std::array::from_fn(|i| extra.get_mut(i).and_then(|w| w.as_mut()).map(|parts| take(parts, b))),
                    samples: 0,
                    derivs: Derivs::default(),
                });
            }
            let ctx: &Context = self;
            let run = |band: &mut Band, fmem: &mut [u32]| {
                #[cfg(test)]
                if parallel {
                    let mut seen = PARALLEL_THREADS.lock().unwrap();
                    let id = std::thread::current().id();
                    if !seen.contains(&id) {
                        seen.push(id);
                    }
                }
                draw(ctx, band, fmem);
            };
            let threads = if parallel { std::thread::available_parallelism().map_or(1, |n| n.get()).min(MAX_THREADS).min(bands.len()) } else { 1 };
            if threads <= 1 {
                for band in &mut bands {
                    run(band, fmem);
                }
                bands.iter().map(|b| b.samples).sum::<u64>()
            } else {
                let queue = std::sync::Mutex::new(bands.into_iter());
                let total = std::sync::atomic::AtomicU64::new(0);
                crate::pool::run_parallel(threads, &|| {
                    let mut local = fmem.to_vec();
                    loop {
                        let next = queue.lock().unwrap().next();
                        let Some(mut band) = next else { break };
                        run(&mut band, &mut local);
                        total.fetch_add(band.samples, std::sync::atomic::Ordering::Relaxed);
                    }
                });
                total.into_inner()
            }
        }));
        self.rgba = rgba;
        self.depth = depth;
        self.stencil = stencil;
        self.wide_colors = wide;
        self.extra_colors = extra;
        match pass {
            Ok(samples) => self.samples_passed += samples,
            Err(panic) => std::panic::resume_unwind(panic),
        }
    }
    /// Shades the pixels of `t` inside `band`, in row order. With `warm`, the
    /// row above the band is shaded first without output, so derivatives at
    /// the band's first row have their neighbours.
    fn rasterize_band(&self, t: &Triangle, e: &Executable, fmem: &mut [u32], band: &mut Band, warm: bool) {
        let mut scratch = std::mem::take(&mut band.derivs);
        scratch.clear();
        let derivs = std::cell::RefCell::new(scratch);
        let v = &t.vertices;
        // Polygon offset: factor × max depth slope + units × the smallest resolvable step.
        let offset = if self.polygon_offset {
            let (factor, units) = self.polygon_offset_values;
            let z = |i: usize| v[i].position[2] * 0.5;
            let (x1, y1, x2, y2) = (v[1].position[0] - v[0].position[0], v[1].position[1] - v[0].position[1], v[2].position[0] - v[0].position[0], v[2].position[1] - v[0].position[1]);
            let det = x1 * y2 - x2 * y1;
            let (dzdx, dzdy) = if det != 0.0 { (((z(1) - z(0)) * y2 - (z(2) - z(0)) * y1) / det, ((z(2) - z(0)) * x1 - (z(1) - z(0)) * x2) / det) } else { (0.0, 0.0) };
            factor as f64 * dzdx.abs().max(dzdy.abs()) + units as f64 / 65536.0
        } else {
            0.0
        };
        let inc = [inclusive(&v[1], &v[2]), inclusive(&v[2], &v[0]), inclusive(&v[0], &v[1])];
        // A fragment shader that reads no per-fragment input produces the same result
        // for every fragment: run it once per triangle.
        let uniform_shader = e.varyings.is_empty() && e.frag_coord.is_none() && e.front_facing.is_none() && e.frag_depth.is_none() && e.point_coord.is_none();
        let mut uniform_outcome: Option<bool> = None;
        let (near, far) = (self.depth_range.0 as f64, self.depth_range.1 as f64);
        let y_start = t.bounds[1].max(band.rows.0);
        let first = if warm && !uniform_shader && y_start > t.bounds[1] { y_start - 1 } else { y_start };
        for y in first..t.bounds[3].min(band.rows.1) {
            let warming = y < y_start;
            for x in t.bounds[0]..t.bounds[2] {
                let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
                let edges = [edge(&v[1], &v[2], px, py), edge(&v[2], &v[0], px, py), edge(&v[0], &v[1], px, py)];
                if edges.iter().zip(inc).any(|(&a, inclusive)| a < 0. || (a == 0. && !inclusive)) {
                    continue;
                }
                let bary = edges.map(|a| a / t.area);
                let ndc = bary.iter().zip(v).map(|(b, v)| b * v.position[2]).sum::<f64>() * 0.5 + 0.5;
                let depth = ((near + (far - near) * ndc) + offset).clamp(0., 1.) as f32;
                let local = self.pixel_index(x, y).wrapping_sub(band.first);
                let mut stored_depth = self.stored_depth(depth);
                if !warming {
                    if !band.stencil_apply(self, local, t.front_facing, None) {
                        continue;
                    }
                    if self.depth_test && e.frag_depth.is_none() && !band.depth_passes(self, stored_depth, local) {
                        band.stencil_apply(self, local, t.front_facing, Some(false));
                        continue;
                    }
                }
                let iw = bary.iter().zip(v).map(|(b, v)| b * v.inverse_w).sum::<f64>();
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
                {
                    let mut d = derivs.borrow_mut();
                    d.x = x;
                    d.y = y;
                }
                if let Some(a) = e.frag_depth {
                    fmem[a as usize] = depth.to_bits();
                }
                let done = match uniform_outcome {
                    Some(done) => done,
                    None => {
                        let done = e.fragment.run(fmem, &TexAccess(self, Some(&derivs))) == glsl::Outcome::Done;
                        if uniform_shader {
                            uniform_outcome = Some(done);
                        }
                        done
                    }
                };
                if !done || warming {
                    continue;
                }
                self.write_fragment(e, fmem, band, local, t.front_facing, stored_depth);
            }
        }
        band.derivs = derivs.into_inner();
    }
    /// What follows the fragment shader: late depth test, blending, masks and
    /// the writes to every image of the band.
    #[inline(always)]
    fn write_fragment(&self, e: &Executable, fmem: &[u32], band: &mut Band, local: usize, front_facing: bool, mut stored_depth: f32) {
        if let Some(a) = e.frag_depth {
            // Shader-written depth: late depth test (GLES 3.0 §4.1.5).
            stored_depth = self.stored_depth(f32::from_bits(fmem[a as usize]).clamp(0.0, 1.0));
            if self.depth_test && !band.depth_passes(self, stored_depth, local) {
                band.stencil_apply(self, local, front_facing, Some(false));
                return;
            }
        }
        let Some((color_at, _kind)) = e.color else { return };
        let c = color_at as usize;
        // Blend normalized source and destination before applying write masks.
        // Buffer bytes stay raw RGBA; canvas premultiplication is separate.
        let cells = [fmem[c], fmem[c + 1], fmem[c + 2], fmem[c + 3]];
        if !band.store_wide(self, 0, local, cells) {
            if let Some(dst) = band.rgba.get_mut(local * 4..local * 4 + 4) {
                self.blend_bytes(cells, dst, !self.alpha_channel);
            }
        }
        for &(buffer, addr) in &e.extra_outputs {
            let a = addr as usize;
            let cells = [fmem[a], fmem[a + 1], fmem[a + 2], fmem[a + 3]];
            if band.store_wide(self, buffer, local, cells) {
                continue;
            }
            if let Some(Some(img)) = band.extra.get_mut(buffer - 1) {
                if let Some(dst) = img.get_mut(local * 4..local * 4 + 4) {
                    self.blend_bytes(cells, dst, false);
                }
            }
        }
        band.samples += 1;
        band.stencil_apply(self, local, front_facing, Some(true));
        if self.depth_test && self.depth_mask {
            if let Some(d) = band.depth.get_mut(local) {
                *d = stored_depth;
            }
        }
    }
    /// Blends normalized fragment output `cells` into four RGBA8 bytes under the color mask.
    fn blend_bytes(&self, cells: [u32; 4], dst: &mut [u8], opaque: bool) {
        let source = std::array::from_fn(|k| clamp(f32::from_bits(cells[k])));
        let destination = std::array::from_fn(|k| dst[k] as f32 / 255.);
        let mut color = self.blend.apply(source, destination);
        if opaque {
            color[3] = 1.;
        }
        for k in 0..4 {
            if self.color_mask[k] {
                dst[k] = byte(color[k]);
            }
        }
    }
}

/// Rows per band of a parallel triangle pass; fixed, so results do not depend
/// on the number of threads.
const BAND_ROWS: usize = 16;
/// Estimated shading work (samples × fragment code size) above which a draw
/// runs on several threads.
const PARALLEL_WORK: usize = 4 * 1024 * 1024;
/// The same for points, whose draws are smaller: a cloud is drawn in parts.
const PARALLEL_POINT_WORK: usize = 256 * 1024;
/// Points prepared together: bounded, so what is kept of them is too.
const POINT_BATCH: usize = 64 * 1024;
pub(crate) const MAX_THREADS: usize = 8;

/// A point in window space, its square cut to the viewport.
struct Dot {
    x: (i64, i64),
    y: (i64, i64),
    /// Window position, depth and 1/w.
    at: [f64; 4],
    size: f64,
    /// Where its varyings start.
    cells: usize,
}

/// The framebuffer images of one band of rows during a triangle pass.
struct Band<'a> {
    /// Pixel index of the band's first texel.
    first: usize,
    /// Window rows covered, [lo, hi).
    rows: (i64, i64),
    rgba: &'a mut [u8],
    depth: &'a mut [f32],
    stencil: &'a mut [u8],
    wide: [Option<(format::Format, &'a mut [[u32; 4]])>; framebuffer::MAX_COLOR_ATTACHMENTS],
    extra: [Option<&'a mut [u8]>; 3],
    samples: u64,
    /// Derivative history; kept across the triangles of the band so its tables keep their
    /// capacity (they are cleared for every triangle).
    derivs: Derivs,
}
impl Band<'_> {
    fn stencil_apply(&mut self, ctx: &Context, at: usize, front: bool, depth: Option<bool>) -> bool {
        if !ctx.stencil_test || at >= self.stencil.len() {
            return true;
        }
        let (pass, new) = ctx.stencil_step(self.stencil[at], front, depth);
        if let Some(new) = new {
            self.stencil[at] = new;
        }
        pass
    }
    fn depth_passes(&self, ctx: &Context, stored: f32, at: usize) -> bool {
        self.depth.get(at).is_none_or(|&old| ctx.depth_compare(stored, old))
    }
    fn store_wide(&mut self, ctx: &Context, buffer: usize, at: usize, cells: [u32; 4]) -> bool {
        let Some(Some((fmt, texels))) = self.wide.get_mut(buffer) else { return false };
        let Some(old) = texels.get_mut(at) else { return true };
        let new = ctx.wide_value(fmt, *old, cells);
        for c in 0..4 {
            if ctx.color_mask[c] {
                old[c] = new[c];
            }
        }
        true
    }
}

/// Keeps the low `bits` of an integer output, sign-extended for signed formats.
fn truncate_int(v: u32, bits: u8, signed: bool) -> u32 {
    if bits == 0 || bits >= 32 {
        return v;
    }
    let mask = (1u32 << bits) - 1;
    let x = v & mask;
    if signed && x & (1 << (bits - 1)) != 0 { x | !mask } else { x }
}

impl Context {
    /// Writes a fragment output to draw buffer `buffer` when its image is integer or
    /// floating point; returns false for RGBA8 images.
    fn store_wide(&mut self, buffer: usize, at: usize, cells: [u32; 4]) -> bool {
        let Some(img) = self.wide_colors.get(buffer).and_then(|w| w.as_ref()) else { return false };
        let new = self.wide_value(&img.fmt, img.texels[at], cells);
        let mask = self.color_mask;
        let img = self.wide_colors[buffer].as_mut().unwrap();
        for c in 0..4 {
            if mask[c] {
                img.texels[at][c] = new[c];
            }
        }
        true
    }
    /// The texel a fragment output gives over `old` in a wide image, before the color mask.
    fn wide_value(&self, fmt: &format::Format, old: [u32; 4], cells: [u32; 4]) -> [u32; 4] {
        let fmt = *fmt;
        let mut new = match fmt.kind {
            format::Kind::Int | format::Kind::Uint => {
                let signed = fmt.kind == format::Kind::Int;
                std::array::from_fn(|c| truncate_int(cells[c], fmt.bits[c], signed))
            }
            _ if fmt.srgb => {
                // Blend in linear space against the decoded destination, then encode.
                let old = old.map(f32::from_bits);
                let dest = [framebuffer::srgb_decode(old[0]), framebuffer::srgb_decode(old[1]), framebuffer::srgb_decode(old[2]), old[3]];
                let color = self.blend.apply(cells.map(|c| clamp(f32::from_bits(c))), dest);
                framebuffer::color_texel(color, &fmt)
            }
            _ => {
                let color = self.blend.apply_unclamped(cells.map(f32::from_bits), old.map(f32::from_bits));
                format::from_rgba(color.map(|v| v as f64), &fmt)
            }
        };
        if matches!(fmt.kind, format::Kind::Int | format::Kind::Uint) {
            format::mask_layout(&mut new, fmt.layout, 0, 1);
        }
        new
    }
    /// Writes fragment outputs 1–3 to their draw buffers (MRT), blended like output 0.
    fn write_extra_outputs(&mut self, e: &Executable, fmem: &[u32], at: usize) {
        for &(buffer, addr) in &e.extra_outputs {
            let a = addr as usize;
            if self.store_wide(buffer, at, [fmem[a], fmem[a + 1], fmem[a + 2], fmem[a + 3]]) {
                continue;
            }
            let Some(Some(img)) = self.extra_colors.get(buffer - 1) else { continue };
            let source: [f32; 4] = std::array::from_fn(|k| clamp(f32::from_bits(fmem[addr as usize + k])));
            let destination: [f32; 4] = std::array::from_fn(|k| img[at * 4 + k] as f32 / 255.);
            let color = self.blend.apply(source, destination);
            let mask = self.color_mask;
            let Some(Some(img)) = self.extra_colors.get_mut(buffer - 1) else { continue };
            for k in 0..4 {
                if mask[k] {
                    img[at * 4 + k] = byte(color[k]);
                }
            }
        }
    }
    /// Writes captured vertices as independent primitives (GLES 3.0 §2.15.2).
    fn write_feedback(&mut self, e: &Executable, mode: u32, per_instance: usize, instances: u32, captured: &[Vec<u32>]) -> Result<()> {
        // Expand strips, fans and loops into the vertex order of independent primitives.
        let order = |n: usize| -> Vec<usize> {
            match mode {
                gl::POINTS => (0..n).collect(),
                gl::LINES => (0..n / 2 * 2).collect(),
                gl::LINE_STRIP => (0..n.saturating_sub(1)).flat_map(|i| [i, i + 1]).collect(),
                gl::LINE_LOOP => (0..n).flat_map(|i| [i, (i + 1) % n]).collect(),
                gl::TRIANGLES => (0..n / 3 * 3).collect(),
                gl::TRIANGLE_STRIP => (0..n.saturating_sub(2)).flat_map(|i| if i % 2 == 0 { [i, i + 1, i + 2] } else { [i + 1, i, i + 2] }).collect(),
                _ => (0..n.saturating_sub(2)).flat_map(|i| [0, i + 1, i + 2]).collect(),
            }
        };
        let mut sequence: Vec<&Vec<u32>> = Vec::new();
        for i in 0..instances as usize {
            let base = i * per_instance;
            for k in order(per_instance) {
                sequence.push(&captured[base + k]);
            }
        }
        let streams = self.check_feedback(e, sequence.len())?;
        let f = &self.feedbacks[&self.current_feedback];
        let (buffers, written) = (f.buffers, f.written);
        for &(binding, start, cells, _) in &streams {
            let (id, offset, _) = buffers[binding];
            let mut at = offset + written[binding];
            let bytes = &mut Arc::make_mut(self.buffers.get_mut(&id).unwrap()).bytes;
            for v in &sequence {
                for c in &v[start..start + cells] {
                    bytes[at..at + 4].copy_from_slice(&c.to_le_bytes());
                    at += 4;
                }
            }
        }
        for id in self.advance_feedback(mode, &streams) {
            self.buffer_changed(id);
        }
        Ok(())
    }
    /// Checks every destination range of `vertices` captured vertices before
    /// anything is written: (binding, first cell, cells, vertices) per stream.
    fn check_feedback(&self, e: &Executable, vertices: usize) -> Result<Vec<(usize, usize, usize, usize)>> {
        let streams: Vec<(usize, usize, usize, usize)> = if e.feedback_mode == 0x8C8D {
            e.feedback.iter().enumerate().scan(0usize, |cell, (i, v)| {
                let start = *cell;
                *cell += v.cells as usize;
                Some((i, start, v.cells as usize, vertices))
            }).collect()
        } else {
            vec![(0, 0, e.feedback.iter().map(|v| v.cells as usize).sum(), vertices)]
        };
        let f = &self.feedbacks[&self.current_feedback];
        for &(binding, _, cells, _) in &streams {
            let (id, offset, size) = f.buffers[binding];
            let len = self.buffers.get(&id).map_or(0, |b| b.bytes.len());
            let limit = if size == 0 { len.saturating_sub(offset) } else { size.min(len.saturating_sub(offset)) };
            if f.written[binding] + vertices * cells * 4 > limit {
                return Err(Error::InvalidOperation);
            }
        }
        Ok(streams)
    }
    /// Counts what a draw captured; returns the buffers it wrote.
    fn advance_feedback(&mut self, mode: u32, streams: &[(usize, usize, usize, usize)]) -> Vec<u32> {
        let verts_per_prim = match mode {
            gl::POINTS => 1,
            gl::LINES | gl::LINE_STRIP | gl::LINE_LOOP => 2,
            _ => 3,
        };
        let f = self.feedbacks.get_mut(&self.current_feedback).unwrap();
        let mut ids = Vec::new();
        for &(binding, _, cells, vertices) in streams {
            f.written[binding] += vertices * cells * 4;
            ids.push(f.buffers[binding].0);
        }
        f.primitives += (streams.first().map_or(0, |s| s.3) / verts_per_prim) as u64;
        ids
    }
    fn depth_passes(&self, stored: f32, at: usize) -> bool {
        self.depth_compare(stored, self.depth[at])
    }
    fn depth_compare(&self, stored: f32, old: f32) -> bool {
        match self.depth_func {
            gl::NEVER => false,
            gl::LESS => stored < old,
            gl::EQUAL => stored == old,
            gl::LEQUAL => stored <= old,
            gl::GREATER => stored > old,
            gl::NOTEQUAL => stored != old,
            gl::GEQUAL => stored >= old,
            _ => true,
        }
    }
    fn to_window(&self, p: &[f64; 4]) -> Option<[f64; 4]> {
        if p[3] <= 0.0 || !p.iter().all(|v| v.is_finite()) {
            return None;
        }
        let iw = 1.0 / p[3];
        Some([
            self.viewport[0] as f64 + (p[0] * iw + 1.0) * 0.5 * self.viewport[2] as f64,
            self.viewport[1] as f64 + (p[1] * iw + 1.0) * 0.5 * self.viewport[3] as f64,
            (self.depth_range.0 as f64 + (self.depth_range.1 - self.depth_range.0) as f64 * (p[2] * iw * 0.5 + 0.5)).clamp(0.0, 1.0),
            iw,
        ])
    }
    /// Shades one fragment with ready varying cells; applies depth test, blending and masks.
    #[allow(clippy::too_many_arguments)]
    fn shade(&mut self, e: &Executable, fmem: &mut [u32], x: i64, y: i64, depth: f32, iw: f64, cells: &[u32]) {
        let rect = self.clip_rect(true);
        if x < rect[0] || y < rect[1] || x >= rect[2] || y >= rect[3] {
            return;
        }
        let at = self.pixel_index(x, y);
        let mut stored_depth = self.stored_depth(depth);
        if !self.stencil_apply(at, true, None) {
            return;
        }
        if self.depth_test && e.frag_depth.is_none() && !self.depth_passes(stored_depth, at) {
            self.stencil_apply(at, true, Some(false));
            return;
        }
        let mut offset = 0;
        for var in &e.varyings {
            let n = var.cells as usize;
            fmem[var.fs as usize..var.fs as usize + n].copy_from_slice(&cells[offset..offset + n]);
            offset += n;
        }
        if let Some(a) = e.frag_coord {
            let a = a as usize;
            fmem[a..a + 4].copy_from_slice(&[(x as f32 + 0.5).to_bits(), (y as f32 + 0.5).to_bits(), depth.to_bits(), (iw as f32).to_bits()]);
        }
        if let Some(a) = e.front_facing {
            fmem[a as usize] = 1;
        }
        if let Some(a) = e.frag_depth {
            fmem[a as usize] = depth.to_bits();
        }
        if e.fragment.run(fmem, &TexAccess(self, None)) != glsl::Outcome::Done {
            return;
        }
        if let Some(a) = e.frag_depth {
            stored_depth = self.stored_depth(f32::from_bits(fmem[a as usize]).clamp(0.0, 1.0));
            if self.depth_test && !self.depth_passes(stored_depth, at) {
                return;
            }
        }
        let Some((color_at, _)) = e.color else { return };
        let c = color_at as usize;
        if !self.store_wide(0, at, [fmem[c], fmem[c + 1], fmem[c + 2], fmem[c + 3]]) {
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
        }
        self.write_extra_outputs(e, fmem, at);
        self.samples_passed += 1;
        self.stencil_apply(at, true, Some(true));
        if self.depth_test && self.depth_mask {
            self.depth[at] = stored_depth;
        }
    }
    fn cells(e: &Executable, varyings: &[f64]) -> Vec<u32> {
        let mut out = Vec::with_capacity(varyings.len());
        Self::push_cells(e, varyings, &mut out);
        out
    }
    fn push_cells(e: &Executable, varyings: &[f64], out: &mut Vec<u32>) {
        let mut offset = 0;
        for var in &e.varyings {
            for j in 0..var.cells as usize {
                let raw = varyings[offset + j];
                out.push(if var.float { (raw as f32).to_bits() } else { raw as u32 });
            }
            offset += var.cells as usize;
        }
    }
    /// Points are squares of gl_PointSize pixels around the vertex (GLES 3.0 §3.4).
    /// Bands of rows are shaded on several threads when there is enough to do,
    /// each with its points in draw order.
    fn rasterize_points(&mut self, points: &[Vertex], e: &Executable, fmem: &mut [u32]) {
        let rect = self.clip_rect(true);
        let mut dots: Vec<Dot> = Vec::new();
        let mut cells: Vec<u32> = Vec::new();
        let mut samples = 0usize;
        for v in points {
            let p = &v.position;
            if (0..3).any(|i| p[i] < -p[3] || p[i] > p[3]) {
                continue;
            }
            let Some(at) = self.to_window(p) else { continue };
            let size = v.point_size.clamp(1.0, 64.0);
            let span = |c: f64, lo: i64, hi: i64| {
                let (a, b) = ((c - size / 2.0).round() as i64, (c + size / 2.0).round() as i64);
                (a.max(lo), b.max(a + 1).min(hi))
            };
            let (x, y) = (span(at[0], rect[0], rect[2]), span(at[1], rect[1], rect[3]));
            if x.0 >= x.1 || y.0 >= y.1 {
                continue;
            }
            samples += ((x.1 - x.0) * (y.1 - y.0)) as usize;
            dots.push(Dot { x, y, at, size, cells: cells.len() });
            Self::push_cells(e, &v.varyings, &mut cells);
        }
        let work = samples.saturating_mul(e.fragment.program.code.len() / 4 + e.varyings.len() + 1);
        let h = self.height as usize;
        if dots.is_empty() {
            return;
        }
        let parallel = work >= PARALLEL_POINT_WORK && h > BAND_ROWS;
        #[cfg(test)]
        let parallel = parallel && !self.serial_vertices;
        if !parallel {
            return self.in_bands(false, fmem, &|ctx, band, fmem| dots.iter().for_each(|d| ctx.rasterize_point(d, &cells[d.cells..], e, fmem, band)));
        }
        // The points of each band, in order. (Bands count from the image's first row.)
        let band_of = |y: i64| (if self.drawing_to_texture { y } else { h as i64 - 1 - y }) as usize / BAND_ROWS;
        let mut bins: Vec<Vec<u32>> = vec![Vec::new(); h.div_ceil(BAND_ROWS)];
        for (i, d) in dots.iter().enumerate() {
            let (a, b) = (band_of(d.y.0), band_of(d.y.1 - 1));
            bins[a.min(b)..=a.max(b)].iter_mut().for_each(|bin| bin.push(i as u32));
        }
        let unit = BAND_ROWS * self.width as usize;
        self.in_bands(true, fmem, &|ctx, band, fmem| {
            for &i in &bins[band.first / unit] {
                let d = &dots[i as usize];
                ctx.rasterize_point(d, &cells[d.cells..], e, fmem, band);
            }
        });
    }
    /// Shades the pixels of a point inside `band`.
    fn rasterize_point(&self, d: &Dot, cells: &[u32], e: &Executable, fmem: &mut [u32], band: &mut Band) {
        let depth = d.at[2] as f32;
        let stored_depth = self.stored_depth(depth);
        for y in d.y.0.max(band.rows.0)..d.y.1.min(band.rows.1) {
            for x in d.x.0..d.x.1 {
                let local = self.pixel_index(x, y).wrapping_sub(band.first);
                if !band.stencil_apply(self, local, true, None) {
                    continue;
                }
                if self.depth_test && e.frag_depth.is_none() && !band.depth_passes(self, stored_depth, local) {
                    band.stencil_apply(self, local, true, Some(false));
                    continue;
                }
                // (Written for every fragment: the shader may change them.)
                let mut offset = 0;
                for var in &e.varyings {
                    let n = var.cells as usize;
                    fmem[var.fs as usize..var.fs as usize + n].copy_from_slice(&cells[offset..offset + n]);
                    offset += n;
                }
                if let Some(a) = e.frag_coord {
                    let a = a as usize;
                    fmem[a..a + 4].copy_from_slice(&[(x as f32 + 0.5).to_bits(), (y as f32 + 0.5).to_bits(), depth.to_bits(), (d.at[3] as f32).to_bits()]);
                }
                if let Some(a) = e.front_facing {
                    fmem[a as usize] = 1;
                }
                if let Some(a) = e.point_coord {
                    let s = ((x as f64 + 0.5 - (d.at[0] - d.size / 2.0)) / d.size) as f32;
                    let t = (0.5 - (y as f64 + 0.5 - d.at[1]) / d.size) as f32;
                    fmem[a as usize] = s.to_bits();
                    fmem[a as usize + 1] = t.to_bits();
                }
                if let Some(a) = e.frag_depth {
                    fmem[a as usize] = depth.to_bits();
                }
                if e.fragment.run(fmem, &TexAccess(self, None)) == glsl::Outcome::Done {
                    self.write_fragment(e, fmem, band, local, true, stored_depth);
                }
            }
        }
    }
    /// One-pixel-wide lines with perspective-correct varyings (GLES 3.0 §3.5).
    fn rasterize_line(&mut self, seg: &[Vertex; 2], e: &Executable, fmem: &mut [u32]) {
        // Clip against the view volume (Liang–Barsky in homogeneous space).
        let (a, b) = (&seg[0], &seg[1]);
        let (mut t0, mut t1) = (0.0f64, 1.0f64);
        for plane in 0..6 {
            let da = distance(a, plane);
            let db = distance(b, plane);
            if da < 0.0 && db < 0.0 {
                return;
            }
            if da < 0.0 {
                t0 = t0.max(da / (da - db));
            } else if db < 0.0 {
                t1 = t1.min(da / (da - db));
            }
        }
        if t0 > t1 {
            return;
        }
        let (a, b) = (a.lerp(b, t0), a.lerp(b, t1));
        let (Some(wa), Some(wb)) = (self.to_window(&a.position), self.to_window(&b.position)) else { return };
        let (dx, dy) = (wb[0] - wa[0], wb[1] - wa[1]);
        let steps = dx.abs().max(dy.abs()).ceil().max(1.0) as i64;
        let flat_cells = Self::cells(e, &b.varyings);
        for i in 0..steps {
            let t = (i as f64 + 0.5) / steps as f64;
            let (x, y) = ((wa[0] + dx * t).floor() as i64, (wa[1] + dy * t).floor() as i64);
            let iw = wa[3] + (wb[3] - wa[3]) * t;
            let depth = (wa[2] + (wb[2] - wa[2]) * t) as f32;
            let mut cells = Vec::with_capacity(flat_cells.len());
            let mut offset = 0;
            for var in &e.varyings {
                for j in 0..var.cells as usize {
                    let k = offset + j;
                    cells.push(if var.flat || !var.float {
                        flat_cells[k]
                    } else {
                        let v = (a.varyings[k] * wa[3] * (1.0 - t) + b.varyings[k] * wb[3] * t) / iw;
                        (v as f32).to_bits()
                    });
                }
                offset += var.cells as usize;
            }
            self.shade(e, fmem, x, y, depth, iw, &cells);
        }
    }
}

/// Multiplicative hash for the small integer keys of derivative sites; these
/// maps are updated for every fragment, where SipHash dominated.
#[derive(Default, Clone, Copy)]
pub(super) struct SiteHash(u64);
impl std::hash::Hasher for SiteHash {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(b as u64);
        }
    }
    fn write_u32(&mut self, i: u32) {
        self.write_u64(i as u64);
    }
    fn write_i64(&mut self, i: i64) {
        self.write_u64(i as u64);
    }
    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64);
    }
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    fn finish(&self) -> u64 {
        self.0
    }
}
type SiteMap<K, V> = std::collections::HashMap<K, V, std::hash::BuildHasherDefault<SiteHash>>;

/// Per-primitive record of values at each derivative site, for finite differences.
#[derive(Default)]
pub(super) struct Derivs {
    pub(super) x: i64,
    pub(super) y: i64,
    /// site -> (x, y, value) of the most recent fragment.
    last: SiteMap<u32, (i64, i64, [f32; 4], [f32; 4])>,
    /// (site, x) -> (y, value) from the previous rows.
    rows: SiteMap<(u32, i64), (i64, [f32; 4])>,
    /// site -> last (dx, dy) estimate, reused at primitive edges.
    est: SiteMap<u32, ([f32; 4], [f32; 4])>,
}

impl Derivs {
    fn clear(&mut self) {
        self.last.clear();
        self.rows.clear();
        self.est.clear();
    }
}

/// Texture access for shader execution.
pub(super) struct TexAccess<'a>(pub(super) &'a Context, pub(super) Option<&'a std::cell::RefCell<Derivs>>);
impl glsl::Textures for TexAccess<'_> {
    fn sample(&self, unit: u32, dim: glsl::types::SamplerDim, coord: [f32; 3], lod: Option<f32>, bias: f32, offset: [i32; 3], compare: Option<f32>, grad: Option<([f32; 3], [f32; 3])>) -> [u32; 4] {
        self.0.sample(unit, dim, coord, lod, bias, offset, compare, grad)
    }
    fn fetch(&self, unit: u32, dim: glsl::types::SamplerDim, coord: [i32; 3], lod: i32, offset: [i32; 3]) -> [u32; 4] {
        self.0.fetch(unit, dim, [coord[0] + offset[0], coord[1] + offset[1], coord[2] + offset[2]], lod)
    }
    fn size(&self, unit: u32, dim: glsl::types::SamplerDim, lod: i32) -> [i32; 3] {
        self.0.unit_level_size(unit, dim, lod)
    }
    fn derivative(&self, site: u32, v: [f32; 4]) -> ([f32; 4], [f32; 4]) {
        let Some(cell) = self.1 else { return ([0.0; 4], [0.0; 4]) };
        let mut d = cell.borrow_mut();
        let (x, y) = (d.x, d.y);
        let sub = |a: [f32; 4], b: [f32; 4]| [a[0] - b[0], a[1] - b[1], a[2] - b[2], a[3] - b[3]];
        let (mut dx, mut dy) = d.est.get(&site).copied().unwrap_or(([0.0; 4], [0.0; 4]));
        if let Some(&(px, py, pv, _)) = d.last.get(&site) {
            if py == y && px == x - 1 {
                dx = sub(v, pv);
            }
        }
        if let Some(&(py, pv)) = d.rows.get(&(site, x)) {
            if py == y - 1 {
                dy = sub(v, pv);
            }
        }
        d.last.insert(site, (x, y, v, dx));
        d.rows.insert((site, x), (y, v));
        d.est.insert(site, (dx, dy));
        (dx, dy)
    }
}

/// Threads that shaded a band of a parallel draw (test builds only).
#[cfg(test)]
static PARALLEL_THREADS: std::sync::Mutex<Vec<std::thread::ThreadId>> = std::sync::Mutex::new(Vec::new());

/// Held by tests that look at which threads the pool uses.
#[cfg(test)]
pub(crate) fn pool_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod pool_tests {
    use super::*;
    use crate::gl::*;

    /// Both tests run parallel draws; the thread count is only meaningful alone.
    use super::pool_test_lock;

    fn heavy_context() -> Context {
        let mut c = Context::new_webgl2(512, 512).unwrap();
        let p = c.create_program();
        let mut body = String::new();
        for i in 0..40 {
            body.push_str(&format!("x = sin(x * {}.5 + uv.x) * 0.5 + 0.5;", i + 1));
        }
        let fs = format!("#version 300 es\nprecision highp float;in vec2 uv;out vec4 o;void main(){{float x = uv.y;{body}o=vec4(x,uv,1.0);}}");
        for (kind, src) in [
            (VERTEX_SHADER, "#version 300 es\nlayout(location=0) in vec2 a;out vec2 uv;void main(){uv=a*0.5+0.5;gl_Position=vec4(a,0.0,1.0);}".to_string()),
            (FRAGMENT_SHADER, fs),
        ] {
            let s = c.create_shader(kind).unwrap();
            c.shader_source(s, &src).unwrap();
            c.compile_shader(s).unwrap();
            assert!(c.shader_compile_status(s).unwrap(), "{}", c.shader_info_log(s).unwrap());
            c.attach_shader(p, s).unwrap();
        }
        c.link_program(p).unwrap();
        c.use_program(p).unwrap();
        let b = c.create_buffer();
        c.bind_buffer(ARRAY_BUFFER, b).unwrap();
        let v: Vec<u8> = [-1f32, -1., 1., -1., -1., 1., 1., -1., 1., 1., -1., 1.].iter().flat_map(|x| x.to_le_bytes()).collect();
        c.buffer_data(ARRAY_BUFFER, &v).unwrap();
        c.vertex_attrib_pointer(0, 2, FLOAT, false, 0, 0).unwrap();
        c.enable_vertex_attrib_array(0, true).unwrap();
        c
    }

    #[test]
    fn parallel_draws_reuse_a_fixed_set_of_threads() {
        if std::thread::available_parallelism().map_or(1, |n| n.get()) < 2 {
            return;
        }
        let _one = pool_test_lock();
        PARALLEL_THREADS.lock().unwrap().clear();
        let mut c = heavy_context();
        for _ in 0..12 {
            c.draw_arrays(TRIANGLES, 0, 6).unwrap();
        }
        let used = PARALLEL_THREADS.lock().unwrap().len();
        assert!(used > 1, "the draw never ran in parallel");
        // (Draws of other tests may have been running, on other workers.)
        assert!(used <= 32, "12 parallel draws ran on {used} different threads");
        assert!(!PARALLEL_THREADS.lock().unwrap().contains(&std::thread::current().id()), "the drawing thread shaded a band");
    }

    #[test]
    fn parallel_result_matches_the_serial_pass() {
        let _one = pool_test_lock();
        let mut c = heavy_context();
        c.draw_arrays(TRIANGLES, 0, 6).unwrap();
        let parallel = c.read_pixels(0, 0, 512, 512).unwrap();
        // A 16-row viewport scissor draws the same pixels as a serial pass.
        let mut d = heavy_context();
        d.enable_scissor(true);
        let mut serial = Vec::new();
        for y in 0..32 {
            d.scissor(0, y * 16, 512, 16).unwrap();
            d.draw_arrays(TRIANGLES, 0, 6).unwrap();
        }
        serial.extend(d.read_pixels(0, 0, 512, 512).unwrap());
        assert!(parallel == serial, "parallel and serial passes differ");
    }
}

#[cfg(test)]
mod derivative_tables_tests {
    use super::*;
    use crate::gl::*;

    /// A grid of `n` x `n` quads over the viewport, shaded with implicit-derivative texture reads.
    fn grid_context(n: usize) -> Context {
        let mut c = Context::new_webgl2(64, 64).unwrap();
        let p = c.create_program();
        for (kind, src) in [
            (VERTEX_SHADER, "#version 300 es\nlayout(location=0) in vec2 a;out vec2 uv;void main(){uv=a*0.5+0.5;gl_Position=vec4(a,0.0,1.0);}"),
            (FRAGMENT_SHADER, "#version 300 es\nprecision mediump float;uniform sampler2D t;in vec2 uv;out vec4 o;void main(){o=texture(t,uv)+vec4(fwidth(uv.x));}"),
        ] {
            let s = c.create_shader(kind).unwrap();
            c.shader_source(s, src).unwrap();
            c.compile_shader(s).unwrap();
            c.attach_shader(p, s).unwrap();
        }
        c.link_program(p).unwrap();
        c.use_program(p).unwrap();
        let t = c.create_texture();
        c.bind_texture(TEXTURE_2D, t).unwrap();
        c.tex_image_2d(TEXTURE_2D, 0, RGBA, 4, 4, 0, RGBA, UNSIGNED_BYTE, Some(&[120u8; 64])).unwrap();
        c.generate_mipmap(TEXTURE_2D).unwrap();
        let mut v = Vec::new();
        for j in 0..n {
            for i in 0..n {
                let (x0, y0) = (-1.0 + 2.0 * i as f32 / n as f32, -1.0 + 2.0 * j as f32 / n as f32);
                let (x1, y1) = (x0 + 2.0 / n as f32, y0 + 2.0 / n as f32);
                v.extend([x0, y0, x1, y0, x0, y1, x1, y0, x1, y1, x0, y1]);
            }
        }
        let b = c.create_buffer();
        c.bind_buffer(ARRAY_BUFFER, b).unwrap();
        c.buffer_data(ARRAY_BUFFER, &v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<_>>()).unwrap();
        c.vertex_attrib_pointer(0, 2, FLOAT, false, 0, 0).unwrap();
        c.enable_vertex_attrib_array(0, true).unwrap();
        c
    }

    fn allocations_of_a_draw(n: usize) -> usize {
        let mut c = grid_context(n);
        c.draw_arrays(TRIANGLES, 0, (n * n * 6) as u32).unwrap();
        let before = crate::alloc_count::count();
        c.draw_arrays(TRIANGLES, 0, (n * n * 6) as u32).unwrap();
        crate::alloc_count::count() - before
    }

    #[test]
    fn shading_fragments_does_not_allocate_per_fragment() {
        // 8 triangles cover 64 x 64 = 4096 fragments; the heap work of a draw is per triangle
        // and per band, not per fragment (it was about one allocation per texture lookup).
        let n = allocations_of_a_draw(2);
        assert!(n < 1000, "a draw of 4096 fragments made {n} heap allocations");
    }
}

#[cfg(test)]
mod vertex_stage_tests {
    use super::*;
    use crate::gl::*;

    use super::pool_test_lock;

    const VS: &str = "#version 300 es
layout(location=0) in vec2 a;uniform sampler2D t;out vec3 c;flat out int id;
float wave(float x){float s=0.0;for(int i=0;i<6;i++){if(i>2){s+=sin(x*float(i));}else{s-=cos(x);}}return s;}
void main(){c=texelFetch(t,ivec2(gl_VertexID&3,gl_InstanceID&3),0).rgb+vec3(wave(a.x)*0.05);id=gl_VertexID;
gl_PointSize=3.0;gl_Position=vec4(a+vec2(float(gl_InstanceID)*0.07,wave(a.y)*0.01),0.0,1.0);}";
    const FS: &str = "#version 300 es
precision highp float;in vec3 c;flat in int id;out vec4 o;void main(){o=vec4(c.xy,float(id&255)/255.0,1.0);}";

    /// Vertices of a grid of `n` x `n` points and the indices of its quads.
    fn grid(n: u32) -> (Vec<f32>, Vec<u32>) {
        let at = |i: u32| -0.9 + 1.6 * i as f32 / (n - 1) as f32;
        // (Jittered, so that consecutive vertices of a plain array make triangles.)
        let v = (0..n * n).flat_map(|i| [at(i % n), at(i / n) + 0.05 * (i % 3) as f32 * (i % 3) as f32]).collect();
        let mut ix = Vec::new();
        for y in 0..n - 1 {
            for x in 0..n - 1 {
                let i = y * n + x;
                ix.extend([i, i + 1, i + n, i + 1, i + n + 1, i + n]);
            }
            ix.push(u32::MAX);
        }
        (v, ix)
    }

    fn context(vs: &str, v: &[f32], ix: &[u32]) -> (Context, u32) {
        let mut c = Context::new_webgl2(64, 64).unwrap();
        let p = c.create_program();
        for (kind, src) in [(VERTEX_SHADER, vs), (FRAGMENT_SHADER, FS)] {
            let s = c.create_shader(kind).unwrap();
            c.shader_source(s, src).unwrap();
            c.compile_shader(s).unwrap();
            assert!(c.shader_compile_status(s).unwrap(), "{}", c.shader_info_log(s).unwrap());
            c.attach_shader(p, s).unwrap();
        }
        c.transform_feedback_varyings(p, vec!["c".into(), "id".into()], 0x8C8C).unwrap();
        c.link_program(p).unwrap();
        assert!(c.program_link_status(p).unwrap(), "{}", c.program_info_log(p).unwrap());
        c.use_program(p).unwrap();
        let t = c.create_texture();
        c.bind_texture(TEXTURE_2D, t).unwrap();
        let texels: Vec<u8> = (0..64).map(|i| (i * 4) as u8).collect();
        c.tex_image_2d(TEXTURE_2D, 0, RGBA, 4, 4, 0, RGBA, UNSIGNED_BYTE, Some(&texels)).unwrap();
        c.tex_parameter_i(TEXTURE_2D, TEXTURE_MIN_FILTER, NEAREST as i32).unwrap();
        let b = c.create_buffer();
        c.bind_buffer(ARRAY_BUFFER, b).unwrap();
        c.buffer_data(ARRAY_BUFFER, &v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<_>>()).unwrap();
        c.vertex_attrib_pointer(0, 2, FLOAT, false, 0, 0).unwrap();
        c.enable_vertex_attrib_array(0, true).unwrap();
        let e = c.create_buffer();
        c.bind_buffer(ELEMENT_ARRAY_BUFFER, e).unwrap();
        c.buffer_data(ELEMENT_ARRAY_BUFFER, &ix.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<_>>()).unwrap();
        (c, p)
    }

    /// The picture and the captured bytes of one draw.
    fn draw(c: &mut Context, mode: u32, elements: Option<u32>, count: u32, instances: u32) -> (Vec<u8>, Vec<u8>) {
        const CAPTURE: u32 = 0x8C8E;
        const BYTES: usize = 1 << 22;
        let out = c.create_buffer();
        c.bind_buffer(CAPTURE, out).unwrap();
        c.buffer_data(CAPTURE, &vec![0; BYTES]).unwrap();
        c.bind_buffer_range(CAPTURE, 0, out, 0, BYTES as i64).unwrap();
        c.clear(COLOR_BUFFER_BIT).unwrap();
        let primitive = match mode {
            POINTS => POINTS,
            LINES | LINE_STRIP | LINE_LOOP => LINES,
            _ => TRIANGLES,
        };
        c.begin_transform_feedback(primitive).unwrap();
        match elements {
            Some(n) => c.draw_elements_instanced(mode, n, UNSIGNED_INT, 0, instances),
            None => c.draw_arrays_instanced(mode, 0, count, instances),
        }
        .unwrap_or_else(|e| panic!("mode {mode} {elements:?} {count} x{instances}: {e:?}"));
        c.end_transform_feedback().unwrap();
        let captured = c.get_buffer_sub_data(CAPTURE, 0, BYTES).unwrap();
        (c.read_pixels(0, 0, 64, 64).unwrap(), captured)
    }

    #[test]
    fn repeated_indices_are_shaded_once_per_instance() {
        let (v, ix) = grid(5);
        let (mut c, _) = context(VS, &v, &ix);
        let before = c.vertex_runs;
        c.draw_elements_instanced(TRIANGLES, 24, UNSIGNED_INT, 0, 3).unwrap();
        // Four quads of one row: ten corners, not twenty-four.
        assert_eq!(c.vertex_runs - before, 10 * 3);
    }

    /// Each vertex shaded once, by the pool and not by the drawing thread,
    /// and every byte as the serial stage makes it.
    #[test]
    fn split_vertex_shading_gives_the_serial_result() {
        if std::thread::available_parallelism().map_or(1, |n| n.get()) < 2 {
            return;
        }
        let _one = pool_test_lock();
        let (v, ix) = grid(96);
        let (all, row) = (ix.len() as u32, 95 * 6);
        let (mut c, _) = context(VS, &v, &ix);
        for mode in [POINTS, LINES, LINE_STRIP, LINE_LOOP, TRIANGLES, TRIANGLE_STRIP, TRIANGLE_FAN] {
            for (elements, count, instances) in [(Some(all), 0, 1), (None, 96 * 96, 1), (None, 240, 300), (Some(row), 0, 100)] {
                c.serial_vertices = true;
                let serial = draw(&mut c, mode, elements, count, instances);
                c.serial_vertices = false;
                VERTEX_THREADS.lock().unwrap().clear();
                let split = draw(&mut c, mode, elements, count, instances);
                let case = format!("mode {mode} elements {elements:?} count {count} x{instances}");
                assert!(serial.0 == split.0, "picture differs: {case}");
                assert!(serial.1 == split.1, "capture differs: {case}");
                assert!(serial.0.iter().any(|b| *b != 0) && serial.1.iter().any(|b| *b != 0), "nothing drawn: {case}");
                let threads = VERTEX_THREADS.lock().unwrap();
                assert!(!threads.is_empty(), "not split: {case}");
                assert!(!threads.contains(&std::thread::current().id()), "the drawing thread shaded: {case}");
            }
        }
    }

    /// (The clock of the test: each look at it is one millisecond later on
    /// its thread, so that each worker of a draw spends one.)
    #[test]
    fn the_time_of_the_workers_counts_for_vertices_and_not_for_pixels() {
        if std::thread::available_parallelism().map_or(1, |n| n.get()) < 2 {
            return;
        }
        rabbithole_tls::thread_local! {
            static LOOKS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
        }
        crate::set_cpu_clock(|| Some(std::time::Duration::from_millis(LOOKS.with(|n| n.replace(n.get() + 1)))));
        let _one = pool_test_lock();
        let (v, ix) = grid(96);
        let (mut c, _) = context(VS, &v, &ix);
        let ms = || crate::vertex_time().as_millis();
        let start = ms();
        VERTEX_THREADS.lock().unwrap().clear();
        draw(&mut c, POINTS, None, 96 * 96, 1);
        let workers = VERTEX_THREADS.lock().unwrap().len() as u128;
        assert!(workers > 0, "not split");
        assert_eq!(ms() - start, workers, "one millisecond for each worker that shaded vertices");
        // A draw of few vertices and many pixels on several threads.
        let waited = crate::waited();
        crate::pool::run_parallel(4, &|| std::thread::yield_now());
        assert!(crate::waited() > waited);
        assert_eq!(ms() - start, workers, "pixels do not count");
    }

    /// Points of several rows each, over one another, in every kind of image.
    #[test]
    fn points_shaded_in_bands_give_the_serial_result() {
        if std::thread::available_parallelism().map_or(1, |n| n.get()) < 2 {
            return;
        }
        let _one = pool_test_lock();
        let vs = "attribute vec2 a;varying vec4 v;void main(){float n=fract(sin(dot(a,vec2(12.9,78.2)))*43758.5);v=vec4(fract(n*7.0),fract(n*31.0),n,0.5);gl_Position=vec4(a+n*0.2,n*2.0-1.0,1.0);gl_PointSize=1.0+n*24.0;}";
        let fs = "#extension GL_EXT_frag_depth : enable\nprecision highp float;varying vec4 v;uniform float late;void main(){vec2 p=gl_PointCoord-0.5;if(dot(p,p)>0.2)discard;gl_FragColor=vec4(v.xyz+gl_FragCoord.y/640.0,v.w);WRITE}";
        let (v, _) = grid(64);
        for late in [false, true] {
            for offscreen in [None, Some(gl::UNSIGNED_BYTE), Some(gl::FLOAT)] {
                for blend in [false, true] {
                    let mut pictures = Vec::new();
                    for serial in [true, false] {
                        let mut c = Context::new(64, 64).unwrap();
                        ["EXT_frag_depth", "OES_texture_float", "WEBGL_depth_texture"].iter().for_each(|e| c.enable_extension(e));
                        c.set_stencil_channel(true);
                        let p = c.create_program();
                        for (kind, source) in [(gl::VERTEX_SHADER, vs.to_string()), (gl::FRAGMENT_SHADER, fs.replace("WRITE", if late { "gl_FragDepthEXT=v.y;" } else { "" }))] {
                            let s = c.create_shader(kind).unwrap();
                            c.shader_source(s, &source).unwrap();
                            c.compile_shader(s).unwrap();
                            assert!(c.shader_compile_status(s).unwrap(), "{}", c.shader_info_log(s).unwrap());
                            c.attach_shader(p, s).unwrap();
                        }
                        c.link_program(p).unwrap();
                        c.use_program(p).unwrap();
                        let b = c.create_buffer();
                        c.bind_buffer(gl::ARRAY_BUFFER, b).unwrap();
                        c.buffer_data(gl::ARRAY_BUFFER, &v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<_>>()).unwrap();
                        c.vertex_attrib_pointer(0, 2, gl::FLOAT, false, 0, 0).unwrap();
                        c.enable_vertex_attrib_array(0, true).unwrap();
                        if let Some(ty) = offscreen {
                            let f = c.create_framebuffer();
                            c.bind_framebuffer(gl::FRAMEBUFFER, f).unwrap();
                            for (point, format, ty) in [(gl::COLOR_ATTACHMENT0, gl::RGBA, ty), (gl::DEPTH_STENCIL_ATTACHMENT, gl::DEPTH_STENCIL, gl::UNSIGNED_INT_24_8)] {
                                let t = c.create_texture();
                                c.bind_texture(gl::TEXTURE_2D, t).unwrap();
                                c.tex_image_2d(gl::TEXTURE_2D, 0, format, 64, 64, 0, format, ty, None).unwrap();
                                c.framebuffer_texture_2d(gl::FRAMEBUFFER, point, gl::TEXTURE_2D, t, 0).unwrap();
                            }
                            c.bind_texture(gl::TEXTURE_2D, 0).unwrap();
                        }
                        c.clear_depth(1.0);
                        c.clear(gl::COLOR_BUFFER_BIT | gl::DEPTH_BUFFER_BIT | gl::STENCIL_BUFFER_BIT).unwrap();
                        c.enable_depth_test(true);
                        c.enable_blend(blend);
                        c.blend_func(gl::SRC_ALPHA, gl::ONE).unwrap();
                        c.serial_vertices = serial;
                        PARALLEL_THREADS.lock().unwrap().clear();
                        c.draw_arrays(gl::POINTS, 0, 64 * 64).unwrap();
                        let threads = PARALLEL_THREADS.lock().unwrap().len();
                        // (Other tests may use the threads meanwhile: only this side is certain.)
                        assert!(serial || threads > 0);
                        let picture = if offscreen == Some(gl::FLOAT) { c.read_pixels_wide(0, 0, 64, 64).unwrap() } else { c.read_pixels(0, 0, 64, 64).unwrap() };
                        assert!(picture.iter().any(|b| *b != 0));
                        pictures.push((picture, c.samples_passed()));
                    }
                    assert!(pictures[0] == pictures[1], "late {late} {offscreen:?} blend {blend}");
                }
            }
        }
    }

    #[test]
    fn a_deferred_draw_replays_to_the_same_picture() {
        let _one = pool_test_lock();
        let (v, ix) = grid(48);
        let mut pictures = Vec::new();
        for (serial, defer) in [(true, false), (false, true)] {
            let (mut c, _) = context(VS, &v, &ix);
            c.serial_vertices = serial;
            c.set_defer_draws(defer);
            c.clear(COLOR_BUFFER_BIT).unwrap();
            c.draw_elements_instanced(TRIANGLES, ix.len() as u32, UNSIGNED_INT, 0, 2).unwrap();
            assert_eq!(c.deferred_commands() > 0, defer);
            c.flush_deferred();
            pictures.push(c.read_pixels(0, 0, 64, 64).unwrap());
        }
        assert!(pictures[0] == pictures[1]);
    }

    #[test]
    fn an_aborted_vertex_on_a_worker_leaves_the_picture_alone() {
        let _one = pool_test_lock();
        let (v, ix) = grid(192);
        let vs = "#version 300 es
layout(location=0) in vec2 a;out vec3 c;flat out int id;
void main(){c=vec3(1.0);id=0;int n=0;while(gl_VertexID==30000){n++;}gl_Position=vec4(a,float(n),1.0);gl_PointSize=3.0;}";
        let (mut c, _) = context(vs, &v, &ix);
        let before = c.read_pixels(0, 0, 64, 64).unwrap();
        VERTEX_THREADS.lock().unwrap().clear();
        assert!(c.draw_arrays(POINTS, 0, 192 * 192).is_err());
        if std::thread::available_parallelism().map_or(1, |n| n.get()) > 1 {
            assert!(!VERTEX_THREADS.lock().unwrap().is_empty(), "not split");
        }
        assert!(c.read_pixels(0, 0, 64, 64).unwrap() == before);
        c.draw_arrays(POINTS, 0, 20000).unwrap();
        assert!(c.read_pixels(0, 0, 64, 64).unwrap() != before);
    }

    #[test]
    fn only_shaders_that_carry_nothing_between_vertices_are_reordered() {
        let independent = |body: &str| {
            let vs = format!("#version 300 es\nlayout(location=0) in vec2 a;uniform vec4 u[8];uniform int k;out vec3 c;flat out int id;\n{body}");
            let (c, p) = context(&vs, &[0.0; 6], &[0]);
            c.programs[&p].executable.as_ref().unwrap().independent_vertices
        };
        let done = "id=0;gl_Position=vec4(a,0.0,1.0);";
        assert!(independent(&format!("void main(){{c=vec3(1.0);{done}}}")));
        assert!(independent(&format!("void main(){{vec3 t;if(a.x>0.0){{t=vec3(1.0);}}else{{t=u[k].xyz;}}c=t;{done}}}")));
        assert!(independent(&format!("float f(float x){{if(x>0.0){{return x;}}return -x;}}void main(){{c=vec3(f(a.x),f(a.y),f(1.0));{done}}}")));
        assert!(independent(&format!("struct S{{vec2 p;float w;}};void g(out S s){{s.p=a;s.w=2.0;}}void main(){{S s;g(s);c=vec3(s.p,s.w);for(int i=0;i<k;i++){{c+=u[i].xyz;}}{done}}}")));
        assert!(independent(&format!("void main(){{switch(k){{case 0:c=vec3(0.0);break;default:c=vec3(1.0);}}{done}}}")));
        // A global counted up, a variable and an output written on one path only.
        assert!(!independent(&format!("float n;void main(){{n+=1.0;c=vec3(n);{done}}}")));
        assert!(!independent(&format!("void main(){{vec3 t;if(a.x>0.0){{t=vec3(1.0);}}c=t;{done}}}")));
        assert!(!independent(&format!("void main(){{if(a.x>0.0){{c=vec3(1.0);}}{done}}}")));
        assert!(!independent(&format!("void main(){{if(a.x>0.0){{c.z=1.0;}}c.xy=a;{done}}}")));
        assert!(!independent(&format!("float n;void f(){{n=n+a.x;}}void main(){{f();c=vec3(n);{done}}}")));
        assert!(!independent(&format!("void main(){{float t[4];t[k]=a.x;c=vec3(t[0]);{done}}}")));
    }
}
