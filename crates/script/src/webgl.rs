//! Experimental WebGL bridge to our own software GL implementation.
//!
//! JavaScript owns WebIDL conversion, object brands and the GL error flags.
//! The host owns the real contexts and copies their drawing buffers into the
//! same RGBA surfaces that Canvas2D presents to the engine.
//!
//! A context made through a connector ([`crate::webgl_gpu`]) is drawn by a GPU
//! process instead: the page's [`Context`] checks every command and answers
//! queries, and holds no pixels. Its surface is filled from the service when
//! the frame is presented to somebody or the page reads it, never in between.

use crate::canvas2d::{self, Surface};
use crate::host::{arg, arg_str, object_from};
use crate::webgl_trace::Traces;
use rabbithole_dom::NodeId;
use rabbithole_js::{JsResult, ObjectId, Realm, Value};
use rabbithole_webgl::client::{Patience, Remote};
use rabbithole_webgl::command::{Command, Reply};
use rabbithole_webgl::trace::Create;
use rabbithole_webgl::Context;
use std::cell::Cell;
use std::collections::HashMap;

const INVALID_OPERATION: u32 = 0x0502;
const OUT_OF_MEMORY: u32 = 0x0505;
const CONTEXT_LOST: u32 = rabbithole_webgl::gl::CONTEXT_LOST_WEBGL;
// Limit a single upload before copying JS-owned bytes. The backend also
// enforces its own aggregate resource budget across all buffer objects.
const MAX_UPLOAD_BYTES: usize = 64 * 1024 * 1024;

rabbithole_tls::thread_local! {
    /// A context of this thread was found lost by the GPU process. Until then
    /// reads of a canvas look for no loss.
    static LOSS_SEEN: Cell<bool> = const { Cell::new(false) };
}

#[derive(Default)]
pub(crate) struct WebGlStore {
    pub(crate) contexts: HashMap<u32, DrawingContext>,
    /// Recorders of those contexts, when tracing is on.
    traces: Traces,
}

impl WebGlStore {
    /// Bytes of drawing buffers the contexts hold in this process.
    #[cfg(test)]
    pub(crate) fn drawing_buffer_bytes(&self) -> usize {
        self.contexts.values().map(|record| record.ctx.framebuffer_rgba().len()).sum()
    }

    pub(crate) fn remove(&mut self, id: u32) {
        self.contexts.remove(&id);
        self.traces.end(id);
    }

    /// Copies the drawing buffer of every context that was drawn to since its last copy.
    pub(crate) fn sync_dirty(&mut self, surfaces: &mut HashMap<u32, Surface>) {
        for (id, record) in &mut self.contexts {
            // (A GPU drawing buffer is fetched by who needs it, see `materialize`.)
            if record.dirty && record.remote.is_none() {
                // A surface lent out for the duration of a canvas call stays dirty.
                if let Some(surface) = surfaces.get_mut(id) {
                    record.dirty = false;
                    record.sync(surface);
                    // The surface holds a newer picture than a deferred one.
                    record.ctx.drop_deferred_presentation();
                }
            }
        }
    }

    /// Rasterises what was deferred for context `id` into its surface, for
    /// whoever is about to read that surface. Deferred work is left alone by
    /// every other access to the store. `page_read`: the page asks, so this
    /// canvas is not deferred again (it would pay for its frames twice).
    pub(crate) fn materialize(&mut self, id: u32, surfaces: &mut HashMap<u32, Surface>, page_read: bool) {
        let Some(record) = self.contexts.get_mut(&id) else { return };
        if record.remote.is_some() {
            if record.dirty {
                if let Some(surface) = surfaces.get_mut(&id) {
                    record.pull(surface);
                }
            }
            record.note_loss();
            return;
        }
        if !record.has_deferred() {
            return;
        }
        let Some(surface) = surfaces.get_mut(&id) else { return };
        if record.ctx.deferred_commands() > 0 {
            record.ctx.flush_deferred();
            record.dirty = true;
        }
        if record.dirty {
            record.dirty = false;
            record.sync(surface);
            record.ctx.drop_deferred_presentation();
        } else {
            let taken = if canvas2d::may_allocate() {
                record.ctx.take_deferred_presentation()
            } else {
                record.ctx.drop_deferred_presentation();
                blank(surface);
                None
            };
            match taken {
                Some(Ok(rgba)) => {
                    record.copy_pixels(&rgba, surface);
                }
                Some(Err(_)) => blank(surface),
                None => {}
            }
        }
        record.visibility.read |= page_read;
    }
}

/// What a surface is left with when its picture could not be allocated.
fn blank(surface: &mut Surface) {
    (surface.width, surface.height) = (0, 0);
    surface.rgba = Vec::new();
    surface.recharge();
}

pub(crate) struct DrawingContext {
    ctx: Context,
    /// The line to the GPU process, for a context it draws. `ctx` then holds no
    /// pixels, and `dirty` says the surface lacks what the service has.
    remote: Option<Remote>,
    alpha: bool,
    premultiplied: bool,
    /// preserveDrawingBuffer: the buffer is never deferred.
    preserve: bool,
    /// The default framebuffer changed after the surface was last copied from it.
    dirty: bool,
    /// Rasterising only when someone can see it (see [`Visibility`]).
    visibility: Visibility,
    /// The size of the `<canvas>` at the last command. None: not known here (an
    /// OffscreenCanvas, or one adopted into the document of another realm).
    seen_size: Option<(u32, u32)>,
    /// The last animation frame that presented, and how many in a row did.
    streak: (u64, u32),
    /// A frame was presented whose picture the engine has not been given (who
    /// reads the canvas can have fetched it into the surface already).
    unshown: bool,
    /// A frame was presented without asking for its picture, because the one
    /// before is still on its way.
    held: bool,
    /// Something was drawn since the last frame was presented (what
    /// [`Context::default_framebuffer_drawn`] does not say of a buffer that is
    /// preserved).
    newer: bool,
}

/// What presenting left for the engine.
pub(crate) enum Presented {
    /// The surface has the picture.
    Shown,
    /// The picture is fetched or rasterised when somebody takes the surface.
    Pending,
    /// The picture is on its way. `news`: the surface got the one before.
    Late { news: bool },
}

/// A canvas seen to present this many animation frames in a row is shown one
/// frame late, and the page does not wait for its pictures.
const LATE_AFTER_FRAMES: u32 = 3;

#[cfg(test)]
rabbithole_tls::thread_local! {
    /// (Long: what is shown must not depend on the machine's load.)
    pub(crate) static SOON: std::cell::Cell<std::time::Duration> = const { std::cell::Cell::new(std::time::Duration::from_secs(20)) };
}

/// Decides whether the draws of a canvas animated by animation frames are
/// deferred because nobody sees the canvas.
///
/// A draw or clear is deferred (validated and recorded, rasterised only when
/// the canvas pixels are needed) when all of this holds: the target is the
/// default framebuffer, `preserveDrawingBuffer` is false, the canvas drew in at
/// least three consecutive animation frames before, the engine says the canvas
/// is out of sight, and the page never made a read that had deferred work to
/// wait for. Deferring is exact, so a wrong guess costs time, never pixels.
#[derive(Default)]
struct Visibility {
    /// The canvas element (known after its first presentation).
    owner: Option<NodeId>,
    /// Animation frame (host serial) of the last draw and how many frames in
    /// a row, before that one, had a draw.
    last_frame: u64,
    run: u32,
    /// Cached answer of the engine for `checked_frame`.
    checked_frame: u64,
    visible: bool,
    /// The page read the canvas: defer no more.
    read: bool,
}

/// Frames in a row a canvas must have drawn before its draws can be deferred.
const DEFER_AFTER_FRAMES: u32 = 3;

fn deferring_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RH_WEBGL_SKIP").is_none_or(|v| v != "0"))
}

/// `unpremultiply[a * 256 + c]`: color channel `c` of a pixel with alpha `a`, divided by it
/// and rounded to nearest, the same value the per-pixel division gives.
fn unpremultiply_table() -> &'static [u8] {
    static TABLE: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t = vec![0u8; 256 * 256];
        for a in 1..256u32 {
            for c in 0..256u32 {
                t[(a * 256 + c) as usize] = ((c * 255 + a / 2) / a).min(255) as u8;
            }
        }
        t
    })
}

#[cfg(test)]
rabbithole_tls::thread_local! {
    /// Number of drawing-buffer copies made on this thread.
    pub(crate) static SYNCS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl DrawingContext {
    fn has_deferred(&self) -> bool {
        self.ctx.deferred_commands() > 0 || self.ctx.has_deferred_presentation()
    }

    /// False when the surface's copy of the buffer could not be allocated.
    fn sync(&self, surface: &mut Surface) -> bool {
        if self.remote.is_none() {
            return self.copy_pixels(self.ctx.framebuffer_rgba(), surface);
        }
        // Used when the buffer is new or resized: blank, nothing to ask for.
        let (w, h) = self.ctx.dimensions();
        let len = w as usize * h as usize * 4;
        let mut blank_buffer = Vec::new();
        if blank_buffer.try_reserve_exact(len).is_err() {
            blank(surface);
            return false;
        }
        blank_buffer.resize(len, 0);
        self.copy_pixels(&blank_buffer, surface)
    }

    fn lost(&self) -> bool {
        self.remote.as_ref().is_some_and(|remote| remote.lost().is_some() || self.ctx.is_lost())
    }

    fn note_loss(&self) {
        if self.lost() {
            LOSS_SEEN.set(true);
        }
    }

    /// Fetches the GPU drawing buffer into the surface, which keeps what it
    /// has if the context is lost.
    fn pull(&mut self, surface: &mut Surface) {
        // The one on its way is what is asked for, unless there is newer drawing.
        let late = self.remote.as_ref().filter(|r| r.in_flight()).map(|r| r.collect(Patience::Full));
        if let Some(Ok(Some(rgba))) = late {
            if !self.newer && !self.held {
                self.dirty = false;
                self.copy_pixels(&rgba, surface);
                return;
            }
        }
        self.held = false;
        if let Ok(rgba) = self.ctx.picture() {
            self.dirty = false;
            self.copy_pixels(&rgba, surface);
        }
        self.note_loss();
    }

    /// [`Command::execute`] for a context the GPU process draws. `surface` is
    /// None while it is lent out.
    fn execute_remote(&mut self, surface: Option<&mut Surface>, command: Command) -> GlResult {
        // A presented frame nobody fetched: this read clears it in the service.
        if self.dirty && !self.ctx.default_framebuffer_drawn() && command.reads() && self.ctx.reads_default_framebuffer() {
            if let Some(surface) = surface {
                self.pull(surface);
            }
        }
        let to_default = command.draws() && self.ctx.framebuffer_binding(rabbithole_webgl::gl::FRAMEBUFFER).unwrap_or(0) == 0;
        let Some(remote) = &self.remote else { return Err(INVALID_OPERATION) };
        let result = remote.execute(&mut self.ctx, command);
        if to_default && result.is_ok() && self.ctx.default_framebuffer_drawn() {
            (self.dirty, self.newer) = (true, true);
        }
        self.note_loss();
        if self.lost() {
            return Err(CONTEXT_LOST);
        }
        result
    }

    /// Converts `rgba` (the drawing buffer's layout) into the surface.
    fn copy_pixels(&self, rgba: &[u8], surface: &mut Surface) -> bool {
        #[cfg(test)]
        SYNCS.with(|n| n.set(n.get() + 1));
        let (w, h) = self.ctx.dimensions();
        surface.width = w;
        surface.height = h;
        surface.rgba.clear();
        if !canvas2d::may_allocate() || surface.rgba.try_reserve_exact(rgba.len()).is_err() {
            blank(surface);
            return false;
        }
        surface.rgba.extend_from_slice(rgba);
        surface.recharge();
        if !self.alpha {
            for pixel in surface.rgba.chunks_exact_mut(4) {
                pixel[3] = 255;
            }
        } else if self.premultiplied {
            // The GL buffer is interpreted as premultiplied by the page
            // compositor; Canvas2D's source surfaces use straight RGBA.
            let table = unpremultiply_table();
            for pixel in surface.rgba.chunks_exact_mut(4) {
                match pixel[3] {
                    255 => {}
                    0 => pixel[..3].fill(0),
                    a => {
                        let row = &table[a as usize * 256..a as usize * 256 + 256];
                        for channel in &mut pixel[..3] {
                            *channel = row[*channel as usize];
                        }
                    }
                }
            }
        }
        true
    }
}

type GlResult = Result<Reply, u32>;

fn response(realm: &mut Realm, result: GlResult) -> Value {
    let (error, value) = match result {
        Ok(Reply::Void) => (0, Value::Undefined),
        Ok(Reply::Number(n)) => (0, Value::Number(n)),
        Ok(Reply::Bool(b)) => (0, Value::Bool(b)),
        Ok(Reply::Text(s)) => (0, Value::str(&s)),
        Ok(Reply::Bytes(b)) => (0, crate::fetch::make_array_buffer(realm, b)),
        Ok(Reply::Doubles(values)) => (
            0,
            crate::fetch::make_array_buffer(realm, values.iter().flat_map(|v| v.to_le_bytes()).collect()),
        ),
        Ok(Reply::Values(values)) => (
            0,
            crate::fetch::make_array_buffer(
                realm,
                values.iter().flat_map(|v| v.to_le_bytes()).collect(),
            ),
        ),
        Ok(Reply::Infos(infos)) => {
            let values = infos
                .into_iter()
                .map(|info| {
                    object_from(
                        realm,
                        vec![
                            ("name", Value::str(&info.name)),
                            ("size", Value::Number(info.size as f64)),
                            ("type", Value::Number(info.kind as f64)),
                        ],
                    )
                })
                .collect();
            (0, realm.new_array_value(values))
        }
        Err(e) => (e, Value::Null),
    };
    object_from(
        realm,
        vec![("error", Value::Number(error as f64)), ("value", value)],
    )
}

fn number(realm: &mut Realm, args: &[Value], i: usize) -> JsResult<f64> {
    realm.to_number(arg(args, i))
}

fn byte_source(realm: &mut Realm, value: &Value) -> JsResult<Vec<u8>> {
    let Some(id) = value.as_object() else {
        return Err(realm.throw_type_error("WebGL: expected an ArrayBuffer or ArrayBufferView"));
    };
    let length = match &realm.obj(id).kind {
        rabbithole_js::ObjectKind::ArrayBuffer(buffer) => buffer.bytes.borrow().len(),
        rabbithole_js::ObjectKind::TypedArray(view) => {
            rabbithole_js::builtins::typed_array::typed_array_length(realm, view)
                .saturating_mul(view.kind.element_size())
        }
        _ => return Err(realm.throw_type_error("WebGL: expected an ArrayBuffer or typed array")),
    };
    if length > MAX_UPLOAD_BYTES {
        return Err(realm.throw_range_error("WebGL upload exceeds the renderer's memory limit"));
    }
    canvas2d::pixel_bytes(realm, value)
}

fn limits(realm: &mut Realm, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(object_from(
        realm,
        vec![
            ("maxUploadBytes", Value::Number(MAX_UPLOAD_BYTES as f64)),
            (
                "maxDimension",
                Value::Number(rabbithole_webgl::MAX_DIMENSION as f64),
            ),
            (
                "maxPixels",
                Value::Number(rabbithole_webgl::MAX_PIXELS as f64),
            ),
            (
                "maxVertexAttribs",
                Value::Number(rabbithole_webgl::MAX_VERTEX_ATTRIBS as f64),
            ),
            (
                "maxTextureUnits",
                Value::Number(rabbithole_webgl::MAX_TEXTURE_UNITS as f64),
            ),
        ],
    ))
}

fn create(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let id = canvas2d::surface_id(realm, &arg(args, 0))?;
    let w = (number(realm, args, 1)? as u32).max(1);
    let h = (number(realm, args, 2)? as u32).max(1);
    let alpha = realm.to_boolean(&arg(args, 3));
    let premultiplied = realm.to_boolean(&arg(args, 4));
    let version = number(realm, args, 5)? as u32;
    let depth = realm.to_boolean(&arg(args, 6));
    let stencil = realm.to_boolean(&arg(args, 7));
    let preserve = realm.to_boolean(&arg(args, 8));
    // What takes the place of a lost GPU context is drawn here.
    let software = realm.to_boolean(&arg(args, 9));
    let _room = canvas2d::make_room(realm, u64::from(w) * u64::from(h) * 4, Some(id), args);
    let before = canvas2d::charged();
    let attributes = Create { width: w, height: h, version: version as u8, alpha, depth, stencil, premultiplied, preserve };
    // A service that cannot take it, or is gone, is not the page's business.
    let connected = if software || !matches!(version, 1 | 2) {
        None
    } else {
        crate::webgl_gpu::connect().and_then(|client| client.create(&attributes).ok())
    };
    let made = match connected {
        Some((ctx, remote)) => Ok((ctx, Some(remote))),
        None => match version {
            1 => Context::new(w, h),
            2 => Context::new_webgl2(w, h),
            _ => Err(rabbithole_webgl::Error::InvalidValue),
        }
        .map_err(|e| e.code())
        .map(|mut ctx| {
            ctx.set_alpha_channel(alpha);
            ctx.set_depth_channel(depth);
            ctx.set_stencil_channel(stencil);
            (ctx, None)
        }),
    };
    let result = made.and_then(|(ctx, remote)| {
        canvas2d::store(|store| {
            if !store.surfaces.contains_key(&id) || store.webgl.contexts.contains_key(&id) {
                return Err(INVALID_OPERATION);
            }
            if !store.has_room(id, w, h) {
                return Err(OUT_OF_MEMORY);
            }
            // What webgl.js is told of a context of the GPU process: 1, plus 2
            // when its device cannot filter 32-bit float textures and 4 when it
            // cannot blend into them.
            let kind = match &remote {
                Some(_) => Reply::Number((1 + 2 * u8::from(!float_linear(&ctx)) + 4 * u8::from(!ctx.float_blend())).into()),
                None => Reply::Void,
            };
            let context = DrawingContext {
                ctx,
                remote,
                alpha,
                premultiplied,
                preserve,
                dirty: false,
                visibility: Visibility::default(),
                // (No canvas has it: the first command looks.)
                seen_size: Some((u32::MAX, u32::MAX)),
                streak: (0, 0),
                unshown: false,
                held: false,
                newer: false,
            };
            if !context.sync(store.surfaces.get_mut(&id).expect("checked canvas")) {
                return Err(OUT_OF_MEMORY);
            }
            store.webgl.contexts.insert(id, context);
            store.webgl.traces.start(id, &attributes);
            Ok(kind)
        })
    });
    canvas2d::account(realm, before);
    Ok(response(realm, result))
}

#[cfg(test)]
rabbithole_tls::thread_local! {
    /// Takes the GPU device of this thread's contexts for one that cannot
    /// filter float textures: the software service of the tests can.
    pub(crate) static NO_FLOAT_LINEAR: Cell<bool> = const { Cell::new(false) };
}

fn float_linear(ctx: &Context) -> bool {
    #[cfg(test)]
    if NO_FLOAT_LINEAR.get() {
        return false;
    }
    ctx.float_linear()
}

pub(crate) fn resize_surface(id: u32, w: u32, h: u32) -> Result<(), u32> {
    canvas2d::store(|store| {
        if !store.has_room(id, w.max(1), h.max(1)) {
            return Err(OUT_OF_MEMORY);
        }
        let record = store.webgl.contexts.get_mut(&id).ok_or(INVALID_OPERATION)?;
        // (A picture of the old size is nobody's any more.)
        if let Some(remote) = &record.remote {
            drop(remote.collect(Patience::Full));
            record.held = false;
        }
        let resized = match &record.remote {
            Some(remote) => remote.resize(&mut record.ctx, w.max(1), h.max(1)),
            None => record.ctx.resize(w.max(1), h.max(1)).map_err(|e| e.code()),
        };
        record.note_loss();
        if record.lost() {
            // The last picture stays; the canvas still has its new size.
            if let Some(surface) = store.surfaces.get_mut(&id) {
                surface.attr = (w, h);
            }
            return Err(CONTEXT_LOST);
        }
        resized?;
        record.dirty = false;
        if let Some(trace) = store.webgl.traces.get(id) {
            trace.resize(w.max(1), h.max(1));
        }
        if let Some(surface) = store.surfaces.get_mut(&id) {
            surface.attr = (w, h);
            record.sync(surface);
        }
        Ok(())
    })
}

fn resize(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let id = canvas2d::surface_id(realm, &arg(args, 0))?;
    let w = number(realm, args, 1)? as u32;
    let h = number(realm, args, 2)? as u32;
    let _room = canvas2d::make_room(realm, u64::from(w) * u64::from(h) * 4, Some(id), args);
    let before = canvas2d::charged();
    let result = resize_surface(id, w, h).map(|_| Reply::Void);
    canvas2d::account(realm, before);
    Ok(response(realm, result))
}

fn lose(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let id = canvas2d::surface_id(realm, &arg(args, 0))?;
    canvas2d::store(|store| {
        store.webgl.remove(id);
        if let Some(surface) = store.surfaces.get_mut(&id) {
            surface.width = 0;
            surface.height = 0;
            surface.rgba.clear();
        }
    });
    Ok(Value::Undefined)
}

/// The context of a canvas the GPU process lost. Unlike `webglLose`, the
/// surface keeps its last picture.
fn drop_lost(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let id = canvas2d::surface_id(realm, &arg(args, 0))?;
    canvas2d::store_unsynced(|store| store.webgl.remove(id));
    Ok(Value::Undefined)
}

/// The page is about to have the pixels of canvas `owner`: if fetching them
/// showed its context lost, webgl.js is told.
pub(crate) fn notice_loss(realm: &mut Realm, owner: &Value) {
    if !LOSS_SEEN.get() {
        return;
    }
    let Ok(id) = canvas2d::surface_id(realm, owner) else { return };
    if !canvas2d::store_unsynced(|store| store.webgl.contexts.get(&id).is_some_and(DrawingContext::lost)) {
        return;
    }
    let told = crate::host::state().borrow().protos.get("__webgl_lost").copied();
    if let Some(f) = told {
        let _ = realm.call(Value::Object(f), Value::Undefined, std::slice::from_ref(owner));
    }
}

/// `webglWatch(canvas)`: whether the context the GPU process draws for it is lost.
fn watch(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let id = canvas2d::surface_id(realm, &arg(args, 0))?;
    let lost = canvas2d::store_unsynced(|store| {
        store.webgl.contexts.get(&id).and_then(|record| record.remote.as_ref()).is_some_and(|remote| remote.check().is_some())
    });
    Ok(Value::Bool(lost))
}

fn discard(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let id = canvas2d::surface_id(realm, &arg(args, 0))?;
    let result = canvas2d::store(|store| {
        let record = store.webgl.contexts.get_mut(&id).ok_or(INVALID_OPERATION)?;
        // Discard the GL drawing buffer after presentation. The Surface is
        // deliberately retained: it is the image already handed to the page
        // (the store was brought up to date on entry). The buffers are cleared in
        // place rather than reallocated. A deferred frame becomes the deferred
        // picture.
        record.ctx.present_drawing_buffer();
        Ok(Reply::Void)
    });
    Ok(response(realm, result))
}

// Parse every argument before borrowing host state: ToNumber/ToString may
// execute arbitrary page JavaScript, including more canvas commands.
fn parse(realm: &mut Realm, op: &str, args: &[Value]) -> JsResult<Option<Command>> {
    macro_rules! n {
        ($i:expr) => {
            number(realm, args, $i)?
        };
    }
    macro_rules! u {
        ($i:expr) => {
            n!($i) as u32
        };
    }
    macro_rules! b {
        ($i:expr) => {
            realm.to_boolean(&arg(args, $i))
        };
    }
    let floats = |realm: &mut Realm, i| -> JsResult<Vec<f32>> {
        let bytes = byte_source(realm, &arg(args, i))?;
        Ok(bytes
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
            .collect())
    };
    Ok(Some(match op {
        "createShader" => Command::CreateShader(u!(2)),
        "shaderSource" => Command::ShaderSource(u!(2), arg_str(realm, args, 3)?),
        "compileShader" => Command::CompileShader(u!(2)),
        "shaderStatus" => Command::ShaderStatus(u!(2)),
        "shaderLog" => Command::ShaderLog(u!(2)),
        "isShader" => Command::IsShader(u!(2)),
        "getShaderSource" => Command::GetShaderSource(u!(2)),
        "deleteShader" => Command::DeleteShader(u!(2)),
        "createProgram" => Command::CreateProgram,
        "attachShader" => Command::AttachShader(u!(2), u!(3)),
        "detachShader" => Command::DetachShader(u!(2), u!(3)),
        "linkProgram" => Command::LinkProgram(u!(2)),
        "validateProgram" => Command::ValidateProgram(u!(2)),
        "programValidationStatus" => Command::ProgramValidationStatus(u!(2)),
        "programStatus" => Command::ProgramStatus(u!(2)),
        "programLog" => Command::ProgramLog(u!(2)),
        "isProgram" => Command::IsProgram(u!(2)),
        "useProgram" => Command::UseProgram(u!(2)),
        "deleteProgram" => Command::DeleteProgram(u!(2)),
        "attribLocation" => Command::AttribLocation(u!(2), arg_str(realm, args, 3)?),
        "bindAttrib" => Command::BindAttrib(u!(2), u!(3), arg_str(realm, args, 4)?),
        "uniformLocation" => Command::UniformLocation(u!(2), arg_str(realm, args, 3)?),
        "uniform" => Command::Uniform(n!(2) as i32, u!(3), floats(realm, 4)?),
        "uniformv" => Command::UniformV(
            n!(2) as i32,
            u!(3),
            u!(4),
            byte_source(realm, &arg(args, 5))?.chunks_exact(8).map(|v| f64::from_le_bytes(v.try_into().unwrap())).collect(),
        ),
        "matrixv" => Command::MatrixV(n!(2) as i32, u!(3) as u8, u!(4) as u8, b!(5), floats(realm, 6)?),
        "matrix2" => Command::Matrix(n!(2) as i32, 2, b!(3), floats(realm, 4)?),
        "matrix3" => Command::Matrix(n!(2) as i32, 3, b!(3), floats(realm, 4)?),
        "matrix4" => Command::Matrix(n!(2) as i32, 4, b!(3), floats(realm, 4)?),
        "createVertexArray" => Command::CreateVertexArray,
        "bindVertexArray" => Command::BindVertexArray(u!(2)),
        "deleteVertexArray" => Command::DeleteVertexArray(u!(2)),
        "isVertexArray" => Command::IsVertexArray(u!(2)),
        "createBuffer" => Command::CreateBuffer,
        "bindBuffer" => Command::BindBuffer(u!(2), u!(3)),
        "bufferData" => Command::BufferData(u!(2), byte_source(realm, &arg(args, 3))?),
        "bufferSize" => Command::BufferSize(u!(2), n!(3) as usize),
        "bufferSubData" => {
            Command::BufferSubData(u!(2), n!(3) as usize, byte_source(realm, &arg(args, 4))?)
        }
        "deleteBuffer" => Command::DeleteBuffer(u!(2)),
        "attribPointer" => {
            Command::AttribPointer(u!(2), u!(3), u!(4), b!(5), u!(6), n!(7) as usize)
        }
        "enableAttrib" => Command::EnableAttrib(u!(2), b!(3)),
        "attribIPointer" => Command::AttribIPointer(u!(2), u!(3), u!(4), u!(5), n!(6) as usize),
        "attribI" => Command::AttribI(u!(2), [n!(3) as i64 as u32, n!(4) as i64 as u32, n!(5) as i64 as u32, n!(6) as i64 as u32], b!(7)),
        "attrib" => Command::Attrib(
            u!(2),
            [n!(3) as f32, n!(4) as f32, n!(5) as f32, n!(6) as f32],
        ),
        "viewport" => Command::Viewport(n!(2) as i32, n!(3) as i32, u!(4), u!(5)),
        "scissor" => Command::Scissor(n!(2) as i32, n!(3) as i32, u!(4), u!(5)),
        "enableScissor" => Command::EnableScissor(b!(2)),
        "enableDepth" => Command::EnableDepth(b!(2)),
        "enableBlend" => Command::EnableBlend(b!(2)),
        "blendFunc" => Command::BlendFunc(u!(2), u!(3), u!(4), u!(5)),
        "blendEquation" => Command::BlendEquation(u!(2), u!(3)),
        "blendColor" => {
            Command::BlendColor([n!(2) as f32, n!(3) as f32, n!(4) as f32, n!(5) as f32])
        }
        "depthMask" => Command::DepthMask(b!(2)),
        "depthFunc" => Command::DepthFunc(u!(2)),
        "frontFace" => Command::FrontFace(u!(2)),
        "colorMask" => Command::ColorMask([b!(2), b!(3), b!(4), b!(5)]),
        "clearColor" => {
            Command::ClearColor([n!(2) as f32, n!(3) as f32, n!(4) as f32, n!(5) as f32])
        }
        "clearDepth" => Command::ClearDepth(n!(2) as f32),
        "clear" => Command::Clear(u!(2)),
        "attribDivisor" => Command::AttribDivisor(u!(2), u!(3)),
        "drawArraysInstanced" => Command::DrawArraysInstanced(u!(2), u!(3), u!(4), u!(5)),
        "drawElementsInstanced" => {
            Command::DrawElementsInstanced(u!(2), u!(3), u!(4), n!(5) as usize, u!(6))
        }
        "drawArrays" => Command::DrawArrays(u!(2), u!(3), u!(4)),
        "drawElements" => Command::DrawElements(u!(2), u!(3), u!(4), n!(5) as usize),
        "readPixels" => Command::ReadPixels(n!(2) as i32, n!(3) as i32, u!(4), u!(5)),
        "readPixelsWide" => Command::ReadPixelsWide(n!(2) as i32, n!(3) as i32, u!(4), u!(5)),
        "readKind" => Command::ReadKind,
        "blitFramebuffer" => Command::BlitFramebuffer(
            [n!(2) as i32, n!(3) as i32, n!(4) as i32, n!(5) as i32],
            [n!(6) as i32, n!(7) as i32, n!(8) as i32, n!(9) as i32], u!(10), u!(11)),
        "readBuffer" => Command::ReadBuffer(u!(2)),
        "drawBuffers" => Command::DrawBuffers(u!(2), [u!(3), u!(4), u!(5), u!(6)]),
        "drawBufferAt" => Command::DrawBufferAt(u!(2)),
        "framebufferTextureLayer" => Command::FramebufferTextureLayer(u!(2), u!(3), u!(4), n!(5) as i32, n!(6) as i32),
        "renderbufferMultisample" => Command::RenderbufferMultisample(u!(2), u!(3), u!(4), u!(5), u!(6)),
        "bufferSelection" => Command::BufferSelection(b!(2)),
        "width" => Command::Width,
        "height" => Command::Height,
        "readWidth" => Command::ReadWidth,
        "readHeight" => Command::ReadHeight,
        "createFramebuffer" => Command::CreateFramebuffer,
        "bindFramebuffer" => Command::BindFramebuffer(u!(2), u!(3)),
        "deleteFramebuffer" => Command::DeleteFramebuffer(u!(2)),
        "checkFramebuffer" => Command::CheckFramebuffer(u!(2)),
        "framebufferTexture" => {
            Command::FramebufferTexture(u!(2), u!(3), u!(4), u!(5), n!(6) as i32)
        }
        "framebufferRenderbuffer" => Command::FramebufferRenderbuffer(u!(2), u!(3), u!(4), u!(5)),
        "framebufferAttachment" => Command::FramebufferAttachment(u!(2), u!(3), u!(4)),
        "framebufferBits" => Command::FramebufferBits(u!(2)),
        "createRenderbuffer" => Command::CreateRenderbuffer,
        "bindRenderbuffer" => Command::BindRenderbuffer(u!(2), u!(3)),
        "deleteRenderbuffer" => Command::DeleteRenderbuffer(u!(2)),
        "renderbufferStorage" => Command::RenderbufferStorage(u!(2), u!(3), u!(4), u!(5)),
        "renderbufferParameter" => Command::RenderbufferParameter(u!(2), u!(3)),
        "activeAttribs" => Command::ActiveAttribs(u!(2)),
        "activeUniforms" => Command::ActiveUniforms(u!(2)),
        "getUniform" => Command::GetUniform(u!(2), n!(3) as i32),
        "uniformI" => Command::UniformI(
            n!(2) as i32,
            byte_source(realm, &arg(args, 3))?
                .chunks_exact(4)
                .map(|v| i32::from_le_bytes(v.try_into().unwrap()))
                .collect(),
        ),
        "createTexture" => Command::CreateTexture,
        "activeTexture" => Command::ActiveTexture(u!(2)),
        "bindTexture" => Command::BindTexture(u!(2), u!(3)),
        "deleteTexture" => Command::DeleteTexture(u!(2)),
        "texParameter" => Command::TexParameter(u!(2), u!(3), n!(4) as i32),
        "texParameterF" => Command::TexParameterF(u!(2), u!(3), n!(4)),
        "generateMipmap" => Command::GenerateMipmap(u!(2)),
        "enableCull" => Command::EnableCull(b!(2)),
        "cullFace" => Command::CullFace(u!(2)),
        "enablePolygonOffset" => Command::EnablePolygonOffset(b!(2)),
        "polygonOffset" => Command::PolygonOffset(n!(2), n!(3)),
        "depthRange" => Command::DepthRange(n!(2), n!(3)),
        "enableStencil" => Command::EnableStencil(b!(2)),
        "stencilState" => Command::StencilState([u!(2), n!(3) as i32 as u32, u!(4), u!(5), u!(6), u!(7), u!(8), u!(9), n!(10) as i32 as u32, u!(11), u!(12), u!(13), u!(14), u!(15)]),
        "clearStencil" => Command::ClearStencil(n!(2) as i32),
        "feedbackVaryings" => Command::FeedbackVaryings(u!(2), arg_str(realm, args, 3)?, u!(4)),
        "feedbackVarying" => Command::FeedbackVarying(u!(2), u!(3)),
        "feedbackVaryingCount" => Command::FeedbackVaryingCount(u!(2)),
        "createFeedback" => Command::CreateFeedback,
        "deleteFeedback" => Command::DeleteFeedback(u!(2)),
        "bindFeedback" => Command::BindFeedback(u!(2)),
        "beginFeedback" => Command::BeginFeedback(u!(2)),
        "endFeedback" => Command::EndFeedback,
        "pauseFeedback" => Command::PauseFeedback(b!(2)),
        "feedbackPrimitives" => Command::FeedbackPrimitives,
        "rasterizerDiscard" => Command::RasterizerDiscard(b!(2)),
        "bindBufferRange" => Command::BindBufferRange(u!(2), u!(3), u!(4), n!(5), n!(6)),
        "indexedParameter" => Command::IndexedParameter(u!(2), u!(3)),
        "uniformBlockCount" => Command::UniformBlockCount(u!(2)),
        "uniformBlockIndex" => Command::UniformBlockIndex(u!(2), arg_str(realm, args, 3)?),
        "uniformBlockName" => Command::UniformBlockName(u!(2), u!(3)),
        "uniformBlockParameter" => Command::UniformBlockParameter(u!(2), u!(3), u!(4)),
        "uniformBlockBinding" => Command::UniformBlockBinding(u!(2), u!(3), u!(4)),
        "uniformIndices" => Command::UniformIndices(u!(2), arg_str(realm, args, 3)?),
        "activeUniformsParameter" => Command::ActiveUniformsParameter(u!(2), byte_source(realm, &arg(args, 3))?.chunks_exact(8).map(|v| f64::from_le_bytes(v.try_into().unwrap())).collect(), u!(4)),
        "samplesPassed" => Command::SamplesPassed,
        "createSampler" => Command::CreateSampler,
        "deleteSampler" => Command::DeleteSampler(u!(2)),
        "bindSampler" => Command::BindSampler(u!(2), u!(3)),
        "samplerParameter" => Command::SamplerParameter(u!(2), u!(3), n!(4)),
        "getSamplerParameter" => Command::GetSamplerParameter(u!(2), u!(3)),
        "enableExtension" => Command::EnableExtension(arg_str(realm, args, 2)?),
        "fragDataLocation" => Command::FragDataLocation(u!(2), arg_str(realm, args, 3)?),
        "clearBuffer" => Command::ClearBuffer(u!(2), n!(3) as i32, n!(4), [n!(5), n!(6), n!(7), n!(8)], n!(9) as u8),
        "copyBufferSubData" => Command::CopyBufferSubData(u!(2), u!(3), n!(4), n!(5), n!(6)),
        "getBufferSubData" => Command::GetBufferSubData(u!(2), n!(3), n!(4)),
        "texStorage" => Command::TexStorage(u!(2), n!(3) as i32, u!(4), n!(5) as i32, n!(6) as i32, n!(7) as i32),
        "copyTexImage" => Command::CopyTexImage(u!(2), n!(3) as i32, u!(4), n!(5) as i32, n!(6) as i32, n!(7) as i32, n!(8) as i32, n!(9) as i32),
        "copyTexSubImage" => Command::CopyTexSubImage(u!(2), n!(3) as i32, n!(4) as i32, n!(5) as i32, n!(6) as i32, n!(7) as i32, n!(8) as i32, n!(9) as i32, n!(10) as i32),
        "texImageX" => {
            let unpack = unpack_args(realm, args, 12)?;
            Command::TexImageX(u!(2), n!(3) as i32, u!(4), n!(5) as i32, n!(6) as i32, n!(7) as i32, n!(8) as i32, u!(9), u!(10),
                if arg(args, 11).is_nullish() { None } else { Some(byte_source(realm, &arg(args, 11))?) }, unpack)
        }
        "texSubImageX" | "texSubImage3" => {
            let unpack = unpack_args(realm, args, 13)?;
            Command::TexSubImageX(u!(2), n!(3) as i32, n!(4) as i32, n!(5) as i32, n!(6) as i32, n!(7) as i32, n!(8) as i32, n!(9) as i32, u!(10), u!(11), byte_source(realm, &arg(args, 12))?, unpack)
        }
        "texImageDom" => Command::TexImageDom(u!(2), n!(3) as i32, u!(4), u!(5), u!(6), u!(7), u!(8), u!(9), byte_source(realm, &arg(args, 10))?, b!(11), b!(12)),
        "texSubImageDom" => Command::TexSubImageDom(u!(2), n!(3) as i32, n!(4) as i32, n!(5) as i32, n!(6) as i32, u!(7), u!(8), u!(9), u!(10), u!(11), byte_source(realm, &arg(args, 12))?, b!(13), b!(14)),
        "getTexParameter" => Command::GetTexParameter(u!(2), u!(3)),
        "texImage" => Command::TexImage(
            u!(2),
            n!(3) as i32,
            u!(4),
            u!(5),
            u!(6),
            n!(7) as i32,
            u!(8),
            u!(9),
            if arg(args, 10).is_nullish() {
                None
            } else {
                Some(byte_source(realm, &arg(args, 10))?)
            },
        ),
        "texSubImage" => Command::TexSubImage(
            u!(2),
            n!(3) as i32,
            n!(4) as i32,
            n!(5) as i32,
            u!(6),
            u!(7),
            u!(8),
            u!(9),
            byte_source(realm, &arg(args, 10))?,
        ),
        _ => return Ok(None),
    }))
}

/// `webglCall(canvas, command, ...)`: undefined or `{ error, value }`. Or
/// nothing was run, because webgl.js has to look at the canvas first: true, its
/// size changed; false, its size is not known here from now on.
fn command(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let id = canvas2d::surface_id(realm, &arg(args, 0))?;
    let size = canvas2d::canvas_size(realm, &arg(args, 0));
    let changed = canvas2d::store_unsynced(|store| {
        store.webgl.contexts.get_mut(&id).is_some_and(|record| std::mem::replace(&mut record.seen_size, size) != size)
    });
    if changed {
        return Ok(Value::Bool(size.is_some()));
    }
    let op = arg_str(realm, args, 1)?;
    let Some(command) = parse(realm, &op, args)? else {
        return Ok(response(realm, Err(INVALID_OPERATION)));
    };
    let draws = command.draws();
    // Decided before the canvas store is borrowed: the engine is asked.
    let defer = command.deferrable() && may_defer(id);
    let reads = command.reads();
    let queries = matches!(command, Command::SamplesPassed);
    // The surface is copied when something reads it, not after every draw.
    let result = canvas2d::store_unsynced(|store| {
        let record = store.webgl.contexts.get_mut(&id).ok_or(INVALID_OPERATION)?;
        if let Some(trace) = store.webgl.traces.get(id) {
            trace.command(&command);
        }
        if record.remote.is_some() {
            return record.execute_remote(store.surfaces.get_mut(&id), command);
        }
        let waiting = record.ctx.deferred_commands() > 0;
        // Occlusion queries need the rasteriser's counts: with them, and after
        // a read that had to wait, nothing is deferred any more.
        if queries {
            record.visibility.read = true;
        }
        if queries || reads && record.ctx.reads_default_framebuffer() {
            record.visibility.read |= waiting;
            record.ctx.flush_deferred();
        }
        let to_default = draws
            && record
                .ctx
                .framebuffer_binding(rabbithole_webgl::gl::FRAMEBUFFER)
                .unwrap_or(0)
                == 0;
        record.ctx.set_defer_draws(defer && to_default && !record.preserve && !record.visibility.read);
        let result = command.execute(&mut record.ctx, record.alpha);
        record.ctx.set_defer_draws(false);
        // The planes changed, by this command or by what it had to run first.
        let flushed = waiting && record.ctx.deferred_commands() == 0;
        if record.ctx.default_framebuffer_drawn() && (to_default && result.is_ok() || flushed) {
            record.dirty = true;
        }
        result
    });
    if draws {
        rabbithole_js::obey_stop_soon();
    }
    // (Most calls: no object is made to say that nothing went wrong.)
    if matches!(result, Ok(Reply::Void)) {
        return Ok(Value::Undefined);
    }
    Ok(response(realm, result))
}

/// Counts this draw as one of the canvas's animation-frame draws and says
/// whether it may be deferred: the canvas has drawn in enough consecutive
/// animation frames and the engine says nobody can see it.
fn may_defer(id: u32) -> bool {
    if !deferring_enabled() {
        return false;
    }
    let (frame, hidden) = {
        let state = crate::host::state();
        let st = state.borrow();
        (st.frame_serial, st.hidden)
    };
    let (owner, cached) = canvas2d::store_unsynced(|store| {
        let Some(record) = store.webgl.contexts.get_mut(&id) else { return (None, None) };
        let v = &mut record.visibility;
        if frame != v.last_frame {
            v.run = if v.last_frame != 0 && frame == v.last_frame + 1 { v.run + 1 } else { 0 };
            v.last_frame = frame;
        }
        if v.read || record.preserve || record.remote.is_some() || v.run < DEFER_AFTER_FRAMES {
            return (None, None);
        }
        (v.owner, (v.checked_frame == frame).then_some(v.visible))
    });
    let Some(owner) = owner else { return false };
    let visible = match cached {
        Some(visible) => visible,
        None => {
            let visible = !hidden && crate::env::with_env(|env| env.canvas_near_viewport(owner));
            canvas2d::store_unsynced(|store| {
                if let Some(record) = store.webgl.contexts.get_mut(&id) {
                    record.visibility.checked_frame = frame;
                    record.visibility.visible = visible;
                }
            });
            visible
        }
    };
    !visible
}

/// The canvas element of WebGL surface `id` is known (first presentation).
pub(crate) fn present_info(id: u32, node: NodeId) -> Presented {
    if canvas2d::store_unsynced(|store| store.webgl.contexts.get(&id).is_some_and(|record| record.remote.is_some())) {
        return present_remote(id, node);
    }
    let deferred = canvas2d::store_unsynced(|store| {
        // The frame ends here: a buffer that is not preserved is discarded
        // right after, with no page code in between.
        if let Some(trace) = store.webgl.traces.get(id) {
            trace.present();
        }
        store.webgl.contexts.get_mut(&id).is_some_and(|record| {
            record.visibility.owner = Some(node);
            record.has_deferred()
        })
    });
    if deferred { Presented::Pending } else { Presented::Shown }
}

/// The end of a GPU context's frame: the picture comes with it if somebody
/// sees the canvas, or after it when the canvas is an animation.
fn present_remote(id: u32, node: NodeId) -> Presented {
    // Decided before the canvas store is borrowed: the engine is asked.
    let (hidden, frame) = {
        let state = crate::host::state();
        let st = state.borrow();
        (st.hidden, st.frame_serial)
    };
    let visible = !hidden && crate::env::with_env(|env| env.canvas_near_viewport(node));
    canvas2d::store_unsynced(|store| {
        if let Some(trace) = store.webgl.traces.get(id) {
            trace.present();
        }
        let Some(record) = store.webgl.contexts.get_mut(&id) else { return Presented::Shown };
        record.visibility.owner = Some(node);
        // Nothing drawn since the last one.
        if !record.ctx.default_framebuffer_drawn() {
            if record.remote.as_ref().is_some_and(Remote::in_flight) {
                return Presented::Late { news: false };
            }
            if !record.dirty {
                record.unshown = false;
                return Presented::Shown;
            }
        }
        let surface = store.surfaces.get_mut(&id);
        let want = visible && record.dirty && surface.is_some();
        // (Frames nobody sees do not count: the first in view is shown at once.)
        if !want {
            record.streak = (0, 0);
        } else if record.streak.0 != frame {
            record.streak = (frame, if record.streak.0 + 1 == frame { record.streak.1.saturating_add(1) } else { 0 });
        }
        let Some(remote) = &record.remote else { return Presented::Shown };
        // One is on its way at most, and one frame waits behind it at most.
        // (Collected also when it is not used.)
        let patience = if want && !record.held { soon() } else { Patience::Full };
        let before = remote.collect(patience).ok().flatten();
        // (Collected already by who read the canvas: then the surface has it.)
        let news = before.is_some() || record.unshown;
        (record.held, record.newer) = (false, false);
        record.unshown = want;
        if want {
            // The driver is compiling shaders, say. The page goes on without
            // animation frames, see `frames_held`.
            if remote.in_flight() {
                record.held = remote.present(&mut record.ctx, false).is_ok();
                record.note_loss();
                return Presented::Late { news: false };
            }
            let animation = record.streak.1 >= LATE_AFTER_FRAMES;
            let asked = remote.present_late(&mut record.ctx);
            if !animation && asked.is_ok() {
                if let (Ok(Some(rgba)), Some(surface)) = (remote.collect(soon()), surface) {
                    (record.dirty, record.unshown) = (false, false);
                    record.copy_pixels(&rgba, surface);
                    record.note_loss();
                    return Presented::Shown;
                }
            } else if let (Some(rgba), Some(surface)) = (before, surface) {
                record.copy_pixels(&rgba, surface);
            }
            record.note_loss();
            return if asked.is_ok() && !record.lost() { Presented::Late { news: animation && news } } else { Presented::Shown };
        }
        let asked = remote.present(&mut record.ctx, false);
        record.note_loss();
        if asked.is_ok() && record.dirty && !record.lost() { Presented::Pending } else { Presented::Shown }
    })
}

/// How long a frame waits for a picture before it is shown late.
fn soon() -> Patience {
    #[cfg(not(test))]
    let wait = std::time::Duration::from_millis(50);
    #[cfg(test)]
    let wait = SOON.get();
    Patience::Until(std::time::Instant::now() + wait)
}

/// Whether the page's animation frames wait: a canvas has a frame behind one
/// whose picture is not here yet. Its timers, events and layout go on.
pub(crate) fn frames_held() -> bool {
    canvas2d::store_unsynced(|store| store.webgl.contexts.values().any(|r| r.held && !r.lost() && r.remote.as_ref().is_some_and(Remote::in_flight)))
}

/// Looks for the picture that is on its way for surface `id`: whether the
/// surface got it, and whether it is still to come.
pub(crate) fn collect_late(id: u32) -> (bool, bool) {
    canvas2d::store_unsynced(|store| {
        let Some(record) = store.webgl.contexts.get_mut(&id) else { return (false, false) };
        let Some(remote) = &record.remote else { return (false, false) };
        let arrived = match remote.collect(Patience::Until(std::time::Instant::now())) {
            Ok(Some(rgba)) => {
                let newer = record.newer;
                let behind = std::mem::take(&mut record.held) && !newer && remote.picture_late(&record.ctx).is_ok();
                record.dirty = newer || behind;
                store.surfaces.get_mut(&id).is_some_and(|surface| record.copy_pixels(&rgba, surface))
            }
            Ok(None) => record.unshown && !remote.in_flight(),
            Err(_) => false,
        };
        record.unshown = record.unshown && (!arrived || remote.in_flight());
        record.note_loss();
        (arrived, !record.lost() && record.remote.as_ref().is_some_and(Remote::in_flight))
    })
}

pub(crate) fn install(realm: &mut Realm, target: ObjectId) {
    realm.define_method(target, "webglLimits", 0, limits);
    realm.define_method(target, "webglNew", 10, create);
    realm.define_method(target, "webglResize", 3, resize);
    realm.define_method(target, "webglCall", 2, command);
    realm.define_method(target, "webglLose", 1, lose);
    realm.define_method(target, "webglDiscard", 1, discard);
    realm.define_method(target, "webglDrop", 1, drop_lost);
    realm.define_method(target, "webglWatch", 1, watch);
}

/// Pixel-store arguments: alignment, row length, image height, skip pixels,
/// skip rows, skip images, flip-y, premultiply alpha.
fn unpack_args(realm: &mut Realm, args: &[Value], at: usize) -> JsResult<rabbithole_webgl::Unpack> {
    let n = |realm: &mut Realm, i: usize| -> JsResult<f64> { realm.to_number(arg(args, at + i)) };
    Ok(rabbithole_webgl::Unpack {
        alignment: n(realm, 0)? as u32,
        row_length: n(realm, 1)? as u32,
        image_height: n(realm, 2)? as u32,
        skip_pixels: n(realm, 3)? as u32,
        skip_rows: n(realm, 4)? as u32,
        skip_images: n(realm, 5)? as u32,
        flip_y: realm.to_boolean(&arg(args, at + 6)),
        premultiply: realm.to_boolean(&arg(args, at + 7)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lent_out_surface_stays_dirty() {
        let mut ctx = Context::new(1, 1).unwrap();
        ctx.clear_color([1.0, 0.0, 0.0, 1.0]);
        ctx.clear(rabbithole_webgl::gl::COLOR_BUFFER_BIT).unwrap();
        let mut store = WebGlStore::default();
        store.contexts.insert(1, DrawingContext { ctx, remote: None, alpha: true, premultiplied: false, preserve: false, dirty: true, visibility: Visibility::default(), seen_size: None, streak: (0, 0), unshown: false, held: false, newer: false });
        let mut surfaces = HashMap::new();
        store.sync_dirty(&mut surfaces);
        assert!(store.contexts[&1].dirty, "the pending copy was dropped while the surface was lent out");
        surfaces.insert(1, Surface::new(1, 1));
        store.sync_dirty(&mut surfaces);
        assert!(!store.contexts[&1].dirty);
        assert_eq!(surfaces[&1].rgba, [255, 0, 0, 255]);
    }

    #[test]
    fn unpremultiply_table_matches_the_division() {
        let t = unpremultiply_table();
        for a in 1..256u32 {
            for c in 0..256u32 {
                assert_eq!(t[(a * 256 + c) as usize] as u32, ((c * 255 + a / 2) / a).min(255), "a={a} c={c}");
            }
        }
    }
}
