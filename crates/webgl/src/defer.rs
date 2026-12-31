//! Draws into the default framebuffer that are validated now and rasterised
//! only if somebody looks at the result, for a canvas nobody can see.
//!
//! A deferred command is recorded with a snapshot of the state it reads.
//! Buffers, textures, programs and uniform values are shared with the live
//! context and copied on the first write, so a snapshot costs reference counts.
//! Replaying the list gives, bit for bit, what running the commands at once
//! would have given.
//!
//! Commands are only deferred while the planes of the default framebuffer are
//! clean (new, resized or presented): a list is always drawn over a cleared
//! buffer, so once presented it *is* the presented picture.

use super::*;
use std::collections::HashMap;

/// Commands one list may hold before it is rasterised after all.
pub(crate) const MAX_DEFERRED_COMMANDS: usize = 2048;

static STOP_CHECK: std::sync::OnceLock<fn() -> bool> = std::sync::OnceLock::new();

/// Set how to ask whether the page the calling thread runs is being stopped for
/// good. Between two draws of a long list that wait to be rasterised a script
/// is not looked at, and nobody will see the picture. The first check set stays.
pub fn set_stop_check(check: fn() -> bool) {
    let _ = STOP_CHECK.set(check);
}
/// Estimated bytes of old resource versions one list may keep alive.
pub(crate) const MAX_DEFERRED_BYTES: usize = 64 << 20;

rabbithole_tls::thread_local! {
    static RASTERS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Draws and clears rasterised into a default framebuffer on this thread, at
/// once or replayed. For tests.
#[doc(hidden)]
pub fn default_framebuffer_rasters() -> u64 {
    RASTERS.with(|c| c.get())
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Call {
    Clear(u32),
    Arrays { mode: u32, first: u32, count: u32 },
    ArraysInstanced { mode: u32, first: u32, count: u32, instances: u32 },
    Elements { mode: u32, count: u32, kind: u32, offset: usize },
    ElementsInstanced { mode: u32, count: u32, kind: u32, offset: usize, instances: u32 },
}

#[derive(Debug)]
struct Deferred {
    state: Context,
    call: Call,
}

impl Deferred {
    fn run(&mut self) {
        let ctx = &mut self.state;
        // The command passed validation when it was recorded. Only a resource
        // limit reached while rasterising can fail here, and it draws nothing.
        let _ = match self.call {
            Call::Clear(mask) => ctx.clear(mask),
            Call::Arrays { mode, first, count } => ctx.draw_arrays(mode, first, count),
            Call::ArraysInstanced { mode, first, count, instances } => ctx.draw_arrays_instanced(mode, first, count, instances),
            Call::Elements { mode, count, kind, offset } => ctx.draw_elements(mode, count, kind, offset),
            Call::ElementsInstanced { mode, count, kind, offset, instances } => ctx.draw_elements_instanced(mode, count, kind, offset, instances),
        };
    }
}

#[derive(Debug, Default)]
pub(crate) struct Deferral {
    /// The embedder asks for the next commands to be deferred.
    requested: bool,
    /// The running command may stop once it has been validated.
    active: bool,
    /// It did.
    stopped: bool,
    /// Something was written into the planes since they were last cleared.
    pub(crate) drawn: bool,
    /// Commands on top of the (clean) planes, part of the drawing buffer.
    pending: Vec<Deferred>,
    /// The picture last presented, as commands over a cleared buffer.
    presented: Vec<Deferred>,
    /// Estimate of what `pending` keeps alive.
    bytes: usize,
    /// The version (address) of each resource last recorded in `pending`.
    versions: HashMap<(u8, u32), usize>,
}

impl Deferral {
    /// The planes were replaced: recorded commands no longer apply.
    pub(crate) fn forget(&mut self) {
        self.drawn = false;
        self.presented.clear();
        self.clear_pending();
    }
    fn clear_pending(&mut self) -> Vec<Deferred> {
        self.bytes = 0;
        self.versions.clear();
        std::mem::take(&mut self.pending)
    }
    /// What recording version `at` (`len` bytes) of a resource keeps alive.
    /// The first version seen is taken to be the live one.
    fn version_cost(&mut self, key: (u8, u32), at: usize, len: usize) -> usize {
        match self.versions.insert(key, at) {
            Some(old) if old != at => len,
            _ => 0,
        }
    }
}

impl Context {
    /// While set, `clear` and the draw calls on the default framebuffer are
    /// validated exactly as usual and then only recorded, when the planes are
    /// clean and no transform feedback needs their vertices. They run when
    /// [`Context::flush_deferred`] is called (blits, copies and draws that are
    /// not deferred call it themselves; `read_pixels` and `framebuffer_rgba`
    /// do not, the caller does).
    pub fn set_defer_draws(&mut self, on: bool) {
        self.deferral.requested = on;
    }
    /// Commands waiting to be rasterised into the drawing buffer.
    pub fn deferred_commands(&self) -> usize {
        self.deferral.pending.len()
    }
    /// Is the presented picture still only a list of commands?
    pub fn has_deferred_presentation(&self) -> bool {
        !self.deferral.presented.is_empty()
    }
    /// Was anything written into the planes since they were last cleared?
    pub fn default_framebuffer_drawn(&self) -> bool {
        self.deferral.drawn
    }
    /// Drops the deferred picture: the caller holds a newer one.
    pub fn drop_deferred_presentation(&mut self) {
        self.deferral.presented.clear();
    }
    /// Rasterises the deferred commands of the drawing buffer.
    pub fn flush_deferred(&mut self) {
        if self.deferral.pending.is_empty() {
            return;
        }
        let list = self.deferral.clear_pending();
        self.deferral.drawn = true;
        self.replay(list);
    }
    /// What presentation does to a drawing buffer that is not preserved: the
    /// buffer is cleared for the next frame. A deferred frame becomes the
    /// deferred picture without having been rasterised; a frame that drew
    /// nothing leaves the earlier one.
    pub fn present_drawing_buffer(&mut self) {
        self.present();
        self.sweep_device();
    }

    /// A frame boundary even if the drawing buffer is preserved.
    pub(crate) fn sweep_device(&self) {
        if self.remote {
            let _ = self.device_call(|d, cx| {
                d.sweep(cx);
                Ok(())
            });
        }
    }
    /// Waits for the GPU, if there is one.
    pub(crate) fn finish_device(&self) -> crate::Result<()> {
        if self.remote {
            self.device_call(|d, _| d.finish())?;
        }
        Ok(())
    }
    pub(crate) fn flush_device(&self) -> crate::Result<()> {
        if self.remote {
            self.device_call(|d, _| d.flush())?;
        }
        Ok(())
    }
    fn present(&mut self) {
        if !self.deferral.pending.is_empty() {
            self.deferral.presented = self.deferral.clear_pending();
        } else if self.deferral.drawn {
            self.reset_drawing_buffer();
            self.deferral.presented.clear();
        }
    }
    /// Rasterises the deferred picture: RGBA8 rows like `framebuffer_rgba`.
    /// The drawing buffer is not touched. Without the memory for the planes
    /// the picture is drawn on, it is lost and the error says so.
    pub fn take_deferred_presentation(&mut self) -> Option<Result<Vec<u8>>> {
        if self.deferral.presented.is_empty() {
            return None;
        }
        let list = std::mem::take(&mut self.deferral.presented);
        let n = self.width as usize * self.height as usize;
        let planes = filled(n * 4, 0u8).and_then(|rgba| Ok((rgba, filled(n, 1.)?, filled(self.stencil.len(), 0u8)?)));
        let (mut rgba, depth, stencil) = match planes {
            Ok(planes) => planes,
            Err(error) => return Some(Err(error)),
        };
        if !self.alpha_channel {
            for pixel in rgba.chunks_exact_mut(4) {
                pixel[3] = 255;
            }
        }
        let rgba = std::mem::replace(&mut self.rgba, rgba);
        let depth = std::mem::replace(&mut self.depth, depth);
        let stencil = std::mem::replace(&mut self.stencil, stencil);
        self.replay(list);
        let out = std::mem::replace(&mut self.rgba, rgba);
        self.depth = depth;
        self.stencil = stencil;
        Some(Ok(out))
    }
    /// Runs `list` on this context's planes, up to where the page is stopped
    /// (see [`set_stop_check`]).
    fn replay(&mut self, list: Vec<Deferred>) {
        for mut d in list {
            if STOP_CHECK.get().is_some_and(|stopped| stopped()) {
                break;
            }
            std::mem::swap(&mut d.state.rgba, &mut self.rgba);
            std::mem::swap(&mut d.state.depth, &mut self.depth);
            std::mem::swap(&mut d.state.stencil, &mut self.stencil);
            // The planes must come back even if a command panics (WebGL calls
            // catch panics and the page keeps running).
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| d.run()));
            std::mem::swap(&mut d.state.rgba, &mut self.rgba);
            std::mem::swap(&mut d.state.depth, &mut self.depth);
            std::mem::swap(&mut d.state.stencil, &mut self.stencil);
            self.samples_passed += d.state.samples_passed;
            if let Err(panic) = result {
                std::panic::resume_unwind(panic);
            }
        }
    }
    /// Runs a draw or clear command, deferring it when asked and possible.
    pub(crate) fn deferrable(&mut self, call: Call, run: impl FnOnce(&mut Self) -> Result<()>) -> Result<()> {
        let mut defer = self.deferral.requested && !self.remote && self.draw_framebuffer == 0 && !self.deferral.drawn;
        if defer && (self.deferral.pending.len() >= MAX_DEFERRED_COMMANDS || self.deferral.bytes >= MAX_DEFERRED_BYTES) {
            // Too much held: this frame is rasterised after all.
            self.flush_deferred();
            defer = false;
        }
        self.deferral.active = defer;
        self.deferral.stopped = false;
        let result = run(self);
        self.deferral.active = false;
        if std::mem::take(&mut self.deferral.stopped) && result.is_ok() {
            self.record(call);
        }
        result
    }
    /// Called by a command once validated: true when it is to be recorded and
    /// must do nothing else.
    pub(crate) fn stop_to_defer(&mut self) -> bool {
        let stop = self.deferral.active && self.draw_framebuffer == 0 && !self.drawing_to_texture;
        self.deferral.stopped |= stop;
        stop
    }
    /// Called before writing the current draw framebuffer: on the default one
    /// whatever was deferred comes first.
    pub(crate) fn before_default_write(&mut self) {
        if self.draw_framebuffer == 0 && !self.drawing_to_texture {
            self.flush_deferred();
            self.deferral.drawn = true;
            RASTERS.with(|c| c.set(c.get() + 1));
        }
    }
    fn record(&mut self, call: Call) {
        let state = self.snapshot();
        let d = &mut self.deferral;
        let mut cost = std::mem::size_of::<Deferred>();
        for (&id, p) in &state.programs {
            cost += d.version_cost((0, id), Arc::as_ptr(&p.memory) as usize, p.memory.bytes());
            if let Some(e) = &p.executable {
                // A program may be deleted as soon as its draw is recorded.
                // Include even the first version retained by this frame.
                let at = Arc::as_ptr(e) as usize;
                if d.versions.insert((3, id), at) != Some(at) {
                    cost += p.executable_bytes;
                }
            }
        }
        for (&id, b) in &state.buffers {
            cost += d.version_cost((1, id), Arc::as_ptr(b) as usize, b.bytes.len());
        }
        for (&id, t) in &state.textures {
            cost += d.version_cost((2, id), Arc::as_ptr(t) as usize, t.bytes());
        }
        d.bytes = d.bytes.saturating_add(cost);
        d.pending.push(Deferred { state, call });
    }
    /// The state a draw or clear reads: everything but the planes of the
    /// default framebuffer, and only the resources that are bound.
    fn snapshot(&self) -> Context {
        let buffers = self
            .attributes
            .iter()
            .filter(|a| a.enabled)
            .map(|a| a.buffer)
            .chain(self.uniform_bindings.iter().map(|b| b.0))
            .chain([self.element_buffer])
            .filter_map(|id| Some((id, self.buffers.get(&id)?.clone())))
            .collect();
        let textures = self
            .bound_textures
            .iter()
            .chain(self.bound_other.iter().flatten())
            .filter_map(|&id| Some((id, self.textures.get(&id)?.clone())))
            .collect();
        Context {
            complete_cache: Vec::new(),
            vertex_runs: 0,
            #[cfg(test)]
            serial_vertices: self.serial_vertices,
            width: self.width,
            height: self.height,
            rgba: Vec::new(),
            depth: Vec::new(),
            stencil: Vec::new(),
            extra_colors: vec![None, None, None],
            wide_colors: Default::default(),
            depth_bits: self.depth_bits,
            stencil_channel: self.stencil_channel,
            stencil_test: self.stencil_test,
            stencil_ops: self.stencil_ops,
            clear_stencil: self.clear_stencil,
            viewport: self.viewport,
            scissor: self.scissor,
            scissor_enabled: self.scissor_enabled,
            clear_color: self.clear_color,
            clear_depth: self.clear_depth,
            color_mask: self.color_mask,
            alpha_channel: self.alpha_channel,
            default_depth_channel: self.default_depth_channel,
            default_read_color: self.default_read_color,
            default_draw_color: self.default_draw_color,
            blend: self.blend.clone(),
            depth_mask: self.depth_mask,
            depth_test: self.depth_test,
            depth_func: self.depth_func,
            front_face: self.front_face,
            cull: self.cull,
            cull_mode: self.cull_mode,
            polygon_offset: self.polygon_offset,
            polygon_offset_values: self.polygon_offset_values,
            depth_range: self.depth_range,
            context_version: self.context_version,
            feedbacks: BTreeMap::from([(self.current_feedback, self.feedbacks[&self.current_feedback].clone())]),
            current_feedback: self.current_feedback,
            rasterizer_discard: self.rasterizer_discard,
            samples_passed: 0,
            deferral: Deferral::default(),
            extensions: self.extensions.clone(),
            max_glsl_version: self.max_glsl_version,
            current_vertex_array: 0,
            vertex_arrays: BTreeMap::new(),
            float_blend: self.float_blend,
            attribute_constants: self.attribute_constants,
            attribute_int_constants: self.attribute_int_constants,
            next_id: 0,
            next_location: 0,
            shaders: BTreeMap::new(),
            programs: self.programs.get(&self.current_program).map(|p| {
                let used = Program {
                    executable: p.executable.clone(),
                    executable_bytes: p.executable_bytes,
                    memory: p.memory.clone(),
                    ..Program::default()
                };
                (self.current_program, used)
            }).into_iter().collect(),
            buffers,
            array_buffer: self.array_buffer,
            other_buffers: BTreeMap::new(),
            uniform_bindings: self.uniform_bindings.clone(),
            element_buffer: self.element_buffer,
            current_program: self.current_program,
            attributes: self.attributes,
            buffer_bytes: 0,
            textures,
            bound_textures: self.bound_textures,
            bound_other: self.bound_other,
            samplers: self.samplers.clone(),
            bound_samplers: self.bound_samplers,
            active_texture_unit: self.active_texture_unit,
            texture_bytes: 0,
            framebuffers: BTreeMap::new(),
            renderbuffers: BTreeMap::new(),
            draw_framebuffer: 0,
            read_framebuffer: 0,
            renderbuffer_binding: 0,
            renderbuffer_bytes: 0,
            drawing_to_texture: false,
            remote: false,
            translate_shaders: false,
            shader_bytes: 0,
            emitted_bytes: 0,
            device: Default::default(),
            lost: Default::default(),
            gpu_written: Default::default(),
            index_ranges: BTreeMap::new(),
            buffer_version: 0,
        }
    }
}
