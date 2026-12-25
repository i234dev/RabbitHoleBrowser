//! Experimental WebGL bridge to our own software GL implementation.
//!
//! JavaScript owns WebIDL conversion, object brands and the GL error flags.
//! The host owns the real contexts and copies their drawing buffers into the
//! same RGBA surfaces that Canvas2D presents to the engine.

use crate::canvas2d::{self, Surface};
use crate::host::{arg, arg_str, object_from};
use rabbithole_dom::NodeId;
use rabbithole_js::{JsResult, ObjectId, Realm, Value};
use rabbithole_webgl::Context;
use std::collections::HashMap;

const INVALID_OPERATION: u32 = 0x0502;
const OUT_OF_MEMORY: u32 = 0x0505;
// Limit a single upload before copying JS-owned bytes. The backend also
// enforces its own aggregate resource budget across all buffer objects.
const MAX_UPLOAD_BYTES: usize = 64 * 1024 * 1024;

#[derive(Default)]
pub(crate) struct WebGlStore {
    pub(crate) contexts: HashMap<u32, DrawingContext>,
}

impl WebGlStore {
    /// Copies the drawing buffer of every context that was drawn to since its last copy.
    pub(crate) fn sync_dirty(&mut self, surfaces: &mut HashMap<u32, Surface>) {
        for (id, record) in &mut self.contexts {
            if record.dirty {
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
    alpha: bool,
    premultiplied: bool,
    /// preserveDrawingBuffer: the buffer is never deferred.
    preserve: bool,
    /// The default framebuffer changed after the surface was last copied from it.
    dirty: bool,
    /// Rasterising only when someone can see it (see [`Visibility`]).
    visibility: Visibility,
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
        self.copy_pixels(self.ctx.framebuffer_rgba(), surface)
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

enum Reply {
    Void,
    Number(f64),
    Bool(bool),
    Text(String),
    Bytes(Vec<u8>),
    Infos(Vec<rabbithole_webgl::ActiveInfo>),
    Values(Vec<f32>),
    Doubles(Vec<f64>),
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
    let _room = canvas2d::make_room(realm, u64::from(w) * u64::from(h) * 4, Some(id), args);
    let before = canvas2d::charged();
    let result = match version {
        1 => Context::new(w, h),
        2 => Context::new_webgl2(w, h),
        _ => Err(rabbithole_webgl::Error::InvalidValue),
    }
    .map_err(|e| e.code())
    .and_then(|mut ctx| {
        ctx.set_alpha_channel(alpha);
        ctx.set_depth_channel(depth);
        ctx.set_stencil_channel(stencil);
        canvas2d::store(|store| {
            if !store.surfaces.contains_key(&id) || store.webgl.contexts.contains_key(&id) {
                return Err(INVALID_OPERATION);
            }
            if !store.has_room(id, w, h) {
                return Err(OUT_OF_MEMORY);
            }
            let context = DrawingContext {
                ctx,
                alpha,
                premultiplied,
                preserve,
                dirty: false,
                visibility: Visibility::default(),
            };
            if !context.sync(store.surfaces.get_mut(&id).expect("checked canvas")) {
                return Err(OUT_OF_MEMORY);
            }
            store.webgl.contexts.insert(id, context);
            Ok(Reply::Void)
        })
    });
    canvas2d::account(realm, before);
    Ok(response(realm, result))
}

pub(crate) fn resize_surface(id: u32, w: u32, h: u32) -> Result<(), u32> {
    canvas2d::store(|store| {
        if !store.has_room(id, w.max(1), h.max(1)) {
            return Err(OUT_OF_MEMORY);
        }
        let record = store.webgl.contexts.get_mut(&id).ok_or(INVALID_OPERATION)?;
        record
            .ctx
            .resize(w.max(1), h.max(1))
            .map_err(|e| e.code())?;
        record.dirty = false;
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
        store.webgl.contexts.remove(&id);
        if let Some(surface) = store.surfaces.get_mut(&id) {
            surface.width = 0;
            surface.height = 0;
            surface.rgba.clear();
        }
    });
    Ok(Value::Undefined)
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
enum Command {
    CreateShader(u32),
    ShaderSource(u32, String),
    CompileShader(u32),
    ShaderStatus(u32),
    ShaderLog(u32),
    IsShader(u32),
    GetShaderSource(u32),
    DeleteShader(u32),
    CreateProgram,
    AttachShader(u32, u32),
    DetachShader(u32, u32),
    LinkProgram(u32),
    ValidateProgram(u32),
    ProgramValidationStatus(u32),
    ProgramStatus(u32),
    ProgramLog(u32),
    IsProgram(u32),
    UseProgram(u32),
    DeleteProgram(u32),
    AttribLocation(u32, String),
    BindAttrib(u32, u32, String),
    UniformLocation(u32, String),
    Uniform(i32, u32, Vec<f32>),
    Matrix(i32, u32, bool, Vec<f32>),
    UniformV(i32, u32, u32, Vec<f64>),
    MatrixV(i32, u8, u8, bool, Vec<f32>),
    CreateVertexArray,
    BindVertexArray(u32),
    DeleteVertexArray(u32),
    IsVertexArray(u32),
    CreateBuffer,
    BindBuffer(u32, u32),
    BufferData(u32, Vec<u8>),
    BufferSize(u32, usize),
    BufferSubData(u32, usize, Vec<u8>),
    DeleteBuffer(u32),
    AttribPointer(u32, u32, u32, bool, u32, usize),
    EnableAttrib(u32, bool),
    Attrib(u32, [f32; 4]),
    Viewport(i32, i32, u32, u32),
    Scissor(i32, i32, u32, u32),
    EnableScissor(bool),
    EnableDepth(bool),
    EnableBlend(bool),
    BlendFunc(u32, u32, u32, u32),
    BlendEquation(u32, u32),
    BlendColor([f32; 4]),
    DepthMask(bool),
    DepthFunc(u32),
    FrontFace(u32),
    ColorMask([bool; 4]),
    ClearColor([f32; 4]),
    ClearDepth(f32),
    Clear(u32),
    AttribDivisor(u32, u32),
    DrawArraysInstanced(u32, u32, u32, u32),
    DrawElementsInstanced(u32, u32, u32, usize, u32),
    DrawArrays(u32, u32, u32),
    DrawElements(u32, u32, u32, usize),
    ReadPixels(i32, i32, u32, u32),
    ReadPixelsWide(i32, i32, u32, u32),
    ReadKind,
    BlitFramebuffer([i32; 4], [i32; 4], u32, u32),
    ReadBuffer(u32),
    DrawBuffers(u32, [u32; 4]),
    DrawBufferAt(u32),
    FramebufferTextureLayer(u32, u32, u32, i32, i32),
    RenderbufferMultisample(u32, u32, u32, u32, u32),
    BufferSelection(bool),
    Width,
    Height,
    ReadWidth,
    ReadHeight,
    CreateFramebuffer,
    BindFramebuffer(u32, u32),
    DeleteFramebuffer(u32),
    CheckFramebuffer(u32),
    FramebufferTexture(u32, u32, u32, u32, i32),
    FramebufferRenderbuffer(u32, u32, u32, u32),
    FramebufferAttachment(u32, u32, u32),
    FramebufferBits(u32),
    CreateRenderbuffer,
    BindRenderbuffer(u32, u32),
    DeleteRenderbuffer(u32),
    RenderbufferStorage(u32, u32, u32, u32),
    RenderbufferParameter(u32, u32),
    ActiveAttribs(u32),
    ActiveUniforms(u32),
    GetUniform(u32, i32),
    UniformI(i32, Vec<i32>),
    CreateTexture,
    ActiveTexture(u32),
    BindTexture(u32, u32),
    DeleteTexture(u32),
    TexParameter(u32, u32, i32),
    GetTexParameter(u32, u32),
    TexImage(u32, i32, u32, u32, u32, i32, u32, u32, Option<Vec<u8>>),
    TexSubImage(u32, i32, i32, i32, u32, u32, u32, u32, Vec<u8>),
    /// target, level, internal, w, h, d, border, format, type, data, unpack
    TexImageX(u32, i32, u32, i32, i32, i32, i32, u32, u32, Option<Vec<u8>>, rabbithole_webgl::Unpack),
    /// target, level, x, y, z, w, h, d, format, type, data, unpack
    TexSubImageX(u32, i32, i32, i32, i32, i32, i32, i32, u32, u32, Vec<u8>, rabbithole_webgl::Unpack),
    /// target, level, internal, format, type, w, h, d, rgba, flip, premultiply
    TexImageDom(u32, i32, u32, u32, u32, u32, u32, u32, Vec<u8>, bool, bool),
    /// target, level, x, y, z, w, h, format, type, rgba, flip, premultiply
    TexSubImageDom(u32, i32, i32, i32, i32, u32, u32, u32, u32, u32, Vec<u8>, bool, bool),
    TexStorage(u32, i32, u32, i32, i32, i32),
    CopyTexImage(u32, i32, u32, i32, i32, i32, i32, i32),
    CopyTexSubImage(u32, i32, i32, i32, i32, i32, i32, i32, i32),
    GenerateMipmap(u32),
    EnableCull(bool),
    CullFace(u32),
    EnablePolygonOffset(bool),
    PolygonOffset(f64, f64),
    DepthRange(f64, f64),
    EnableStencil(bool),
    StencilState([u32; 14]),
    ClearStencil(i32),
    FeedbackVaryings(u32, String, u32),
    FeedbackVarying(u32, u32),
    FeedbackVaryingCount(u32),
    CreateFeedback,
    DeleteFeedback(u32),
    BindFeedback(u32),
    BeginFeedback(u32),
    EndFeedback,
    PauseFeedback(bool),
    FeedbackPrimitives,
    RasterizerDiscard(bool),
    BindBufferRange(u32, u32, u32, f64, f64),
    IndexedParameter(u32, u32),
    UniformBlockCount(u32),
    UniformBlockIndex(u32, String),
    UniformBlockName(u32, u32),
    UniformBlockParameter(u32, u32, u32),
    UniformBlockBinding(u32, u32, u32),
    UniformIndices(u32, String),
    ActiveUniformsParameter(u32, Vec<f64>, u32),
    SamplesPassed,
    CreateSampler,
    DeleteSampler(u32),
    BindSampler(u32, u32),
    SamplerParameter(u32, u32, f64),
    GetSamplerParameter(u32, u32),
    EnableExtension(String),
    AttribIPointer(u32, u32, u32, u32, usize),
    AttribI(u32, [u32; 4], bool),
    FragDataLocation(u32, String),
    ClearBuffer(u32, i32, f64, [f64; 4], u8),
    CopyBufferSubData(u32, u32, f64, f64, f64),
    GetBufferSubData(u32, f64, f64),
    TexParameterF(u32, u32, f64),
}

impl Command {
    fn parse(realm: &mut Realm, op: &str, args: &[Value]) -> JsResult<Option<Self>> {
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
            "createShader" => Self::CreateShader(u!(2)),
            "shaderSource" => Self::ShaderSource(u!(2), arg_str(realm, args, 3)?),
            "compileShader" => Self::CompileShader(u!(2)),
            "shaderStatus" => Self::ShaderStatus(u!(2)),
            "shaderLog" => Self::ShaderLog(u!(2)),
            "isShader" => Self::IsShader(u!(2)),
            "getShaderSource" => Self::GetShaderSource(u!(2)),
            "deleteShader" => Self::DeleteShader(u!(2)),
            "createProgram" => Self::CreateProgram,
            "attachShader" => Self::AttachShader(u!(2), u!(3)),
            "detachShader" => Self::DetachShader(u!(2), u!(3)),
            "linkProgram" => Self::LinkProgram(u!(2)),
            "validateProgram" => Self::ValidateProgram(u!(2)),
            "programValidationStatus" => Self::ProgramValidationStatus(u!(2)),
            "programStatus" => Self::ProgramStatus(u!(2)),
            "programLog" => Self::ProgramLog(u!(2)),
            "isProgram" => Self::IsProgram(u!(2)),
            "useProgram" => Self::UseProgram(u!(2)),
            "deleteProgram" => Self::DeleteProgram(u!(2)),
            "attribLocation" => Self::AttribLocation(u!(2), arg_str(realm, args, 3)?),
            "bindAttrib" => Self::BindAttrib(u!(2), u!(3), arg_str(realm, args, 4)?),
            "uniformLocation" => Self::UniformLocation(u!(2), arg_str(realm, args, 3)?),
            "uniform" => Self::Uniform(n!(2) as i32, u!(3), floats(realm, 4)?),
            "uniformv" => Self::UniformV(
                n!(2) as i32,
                u!(3),
                u!(4),
                byte_source(realm, &arg(args, 5))?.chunks_exact(8).map(|v| f64::from_le_bytes(v.try_into().unwrap())).collect(),
            ),
            "matrixv" => Self::MatrixV(n!(2) as i32, u!(3) as u8, u!(4) as u8, b!(5), floats(realm, 6)?),
            "matrix2" => Self::Matrix(n!(2) as i32, 2, b!(3), floats(realm, 4)?),
            "matrix3" => Self::Matrix(n!(2) as i32, 3, b!(3), floats(realm, 4)?),
            "matrix4" => Self::Matrix(n!(2) as i32, 4, b!(3), floats(realm, 4)?),
            "createVertexArray" => Self::CreateVertexArray,
            "bindVertexArray" => Self::BindVertexArray(u!(2)),
            "deleteVertexArray" => Self::DeleteVertexArray(u!(2)),
            "isVertexArray" => Self::IsVertexArray(u!(2)),
            "createBuffer" => Self::CreateBuffer,
            "bindBuffer" => Self::BindBuffer(u!(2), u!(3)),
            "bufferData" => Self::BufferData(u!(2), byte_source(realm, &arg(args, 3))?),
            "bufferSize" => Self::BufferSize(u!(2), n!(3) as usize),
            "bufferSubData" => {
                Self::BufferSubData(u!(2), n!(3) as usize, byte_source(realm, &arg(args, 4))?)
            }
            "deleteBuffer" => Self::DeleteBuffer(u!(2)),
            "attribPointer" => {
                Self::AttribPointer(u!(2), u!(3), u!(4), b!(5), u!(6), n!(7) as usize)
            }
            "enableAttrib" => Self::EnableAttrib(u!(2), b!(3)),
            "attribIPointer" => Self::AttribIPointer(u!(2), u!(3), u!(4), u!(5), n!(6) as usize),
            "attribI" => Self::AttribI(u!(2), [n!(3) as i64 as u32, n!(4) as i64 as u32, n!(5) as i64 as u32, n!(6) as i64 as u32], b!(7)),
            "attrib" => Self::Attrib(
                u!(2),
                [n!(3) as f32, n!(4) as f32, n!(5) as f32, n!(6) as f32],
            ),
            "viewport" => Self::Viewport(n!(2) as i32, n!(3) as i32, u!(4), u!(5)),
            "scissor" => Self::Scissor(n!(2) as i32, n!(3) as i32, u!(4), u!(5)),
            "enableScissor" => Self::EnableScissor(b!(2)),
            "enableDepth" => Self::EnableDepth(b!(2)),
            "enableBlend" => Self::EnableBlend(b!(2)),
            "blendFunc" => Self::BlendFunc(u!(2), u!(3), u!(4), u!(5)),
            "blendEquation" => Self::BlendEquation(u!(2), u!(3)),
            "blendColor" => {
                Self::BlendColor([n!(2) as f32, n!(3) as f32, n!(4) as f32, n!(5) as f32])
            }
            "depthMask" => Self::DepthMask(b!(2)),
            "depthFunc" => Self::DepthFunc(u!(2)),
            "frontFace" => Self::FrontFace(u!(2)),
            "colorMask" => Self::ColorMask([b!(2), b!(3), b!(4), b!(5)]),
            "clearColor" => {
                Self::ClearColor([n!(2) as f32, n!(3) as f32, n!(4) as f32, n!(5) as f32])
            }
            "clearDepth" => Self::ClearDepth(n!(2) as f32),
            "clear" => Self::Clear(u!(2)),
            "attribDivisor" => Self::AttribDivisor(u!(2), u!(3)),
            "drawArraysInstanced" => Self::DrawArraysInstanced(u!(2), u!(3), u!(4), u!(5)),
            "drawElementsInstanced" => {
                Self::DrawElementsInstanced(u!(2), u!(3), u!(4), n!(5) as usize, u!(6))
            }
            "drawArrays" => Self::DrawArrays(u!(2), u!(3), u!(4)),
            "drawElements" => Self::DrawElements(u!(2), u!(3), u!(4), n!(5) as usize),
            "readPixels" => Self::ReadPixels(n!(2) as i32, n!(3) as i32, u!(4), u!(5)),
            "readPixelsWide" => Self::ReadPixelsWide(n!(2) as i32, n!(3) as i32, u!(4), u!(5)),
            "readKind" => Self::ReadKind,
            "blitFramebuffer" => Self::BlitFramebuffer(
                [n!(2) as i32, n!(3) as i32, n!(4) as i32, n!(5) as i32],
                [n!(6) as i32, n!(7) as i32, n!(8) as i32, n!(9) as i32], u!(10), u!(11)),
            "readBuffer" => Self::ReadBuffer(u!(2)),
            "drawBuffers" => Self::DrawBuffers(u!(2), [u!(3), u!(4), u!(5), u!(6)]),
            "drawBufferAt" => Self::DrawBufferAt(u!(2)),
            "framebufferTextureLayer" => Self::FramebufferTextureLayer(u!(2), u!(3), u!(4), n!(5) as i32, n!(6) as i32),
            "renderbufferMultisample" => Self::RenderbufferMultisample(u!(2), u!(3), u!(4), u!(5), u!(6)),
            "bufferSelection" => Self::BufferSelection(b!(2)),
            "width" => Self::Width,
            "height" => Self::Height,
            "readWidth" => Self::ReadWidth,
            "readHeight" => Self::ReadHeight,
            "createFramebuffer" => Self::CreateFramebuffer,
            "bindFramebuffer" => Self::BindFramebuffer(u!(2), u!(3)),
            "deleteFramebuffer" => Self::DeleteFramebuffer(u!(2)),
            "checkFramebuffer" => Self::CheckFramebuffer(u!(2)),
            "framebufferTexture" => {
                Self::FramebufferTexture(u!(2), u!(3), u!(4), u!(5), n!(6) as i32)
            }
            "framebufferRenderbuffer" => Self::FramebufferRenderbuffer(u!(2), u!(3), u!(4), u!(5)),
            "framebufferAttachment" => Self::FramebufferAttachment(u!(2), u!(3), u!(4)),
            "framebufferBits" => Self::FramebufferBits(u!(2)),
            "createRenderbuffer" => Self::CreateRenderbuffer,
            "bindRenderbuffer" => Self::BindRenderbuffer(u!(2), u!(3)),
            "deleteRenderbuffer" => Self::DeleteRenderbuffer(u!(2)),
            "renderbufferStorage" => Self::RenderbufferStorage(u!(2), u!(3), u!(4), u!(5)),
            "renderbufferParameter" => Self::RenderbufferParameter(u!(2), u!(3)),
            "activeAttribs" => Self::ActiveAttribs(u!(2)),
            "activeUniforms" => Self::ActiveUniforms(u!(2)),
            "getUniform" => Self::GetUniform(u!(2), n!(3) as i32),
            "uniformI" => Self::UniformI(
                n!(2) as i32,
                byte_source(realm, &arg(args, 3))?
                    .chunks_exact(4)
                    .map(|v| i32::from_le_bytes(v.try_into().unwrap()))
                    .collect(),
            ),
            "createTexture" => Self::CreateTexture,
            "activeTexture" => Self::ActiveTexture(u!(2)),
            "bindTexture" => Self::BindTexture(u!(2), u!(3)),
            "deleteTexture" => Self::DeleteTexture(u!(2)),
            "texParameter" => Self::TexParameter(u!(2), u!(3), n!(4) as i32),
            "texParameterF" => Self::TexParameterF(u!(2), u!(3), n!(4)),
            "generateMipmap" => Self::GenerateMipmap(u!(2)),
            "enableCull" => Self::EnableCull(b!(2)),
            "cullFace" => Self::CullFace(u!(2)),
            "enablePolygonOffset" => Self::EnablePolygonOffset(b!(2)),
            "polygonOffset" => Self::PolygonOffset(n!(2), n!(3)),
            "depthRange" => Self::DepthRange(n!(2), n!(3)),
            "enableStencil" => Self::EnableStencil(b!(2)),
            "stencilState" => Self::StencilState([u!(2), n!(3) as i32 as u32, u!(4), u!(5), u!(6), u!(7), u!(8), u!(9), n!(10) as i32 as u32, u!(11), u!(12), u!(13), u!(14), u!(15)]),
            "clearStencil" => Self::ClearStencil(n!(2) as i32),
            "feedbackVaryings" => Self::FeedbackVaryings(u!(2), arg_str(realm, args, 3)?, u!(4)),
            "feedbackVarying" => Self::FeedbackVarying(u!(2), u!(3)),
            "feedbackVaryingCount" => Self::FeedbackVaryingCount(u!(2)),
            "createFeedback" => Self::CreateFeedback,
            "deleteFeedback" => Self::DeleteFeedback(u!(2)),
            "bindFeedback" => Self::BindFeedback(u!(2)),
            "beginFeedback" => Self::BeginFeedback(u!(2)),
            "endFeedback" => Self::EndFeedback,
            "pauseFeedback" => Self::PauseFeedback(b!(2)),
            "feedbackPrimitives" => Self::FeedbackPrimitives,
            "rasterizerDiscard" => Self::RasterizerDiscard(b!(2)),
            "bindBufferRange" => Self::BindBufferRange(u!(2), u!(3), u!(4), n!(5), n!(6)),
            "indexedParameter" => Self::IndexedParameter(u!(2), u!(3)),
            "uniformBlockCount" => Self::UniformBlockCount(u!(2)),
            "uniformBlockIndex" => Self::UniformBlockIndex(u!(2), arg_str(realm, args, 3)?),
            "uniformBlockName" => Self::UniformBlockName(u!(2), u!(3)),
            "uniformBlockParameter" => Self::UniformBlockParameter(u!(2), u!(3), u!(4)),
            "uniformBlockBinding" => Self::UniformBlockBinding(u!(2), u!(3), u!(4)),
            "uniformIndices" => Self::UniformIndices(u!(2), arg_str(realm, args, 3)?),
            "activeUniformsParameter" => Self::ActiveUniformsParameter(u!(2), byte_source(realm, &arg(args, 3))?.chunks_exact(8).map(|v| f64::from_le_bytes(v.try_into().unwrap())).collect(), u!(4)),
            "samplesPassed" => Self::SamplesPassed,
            "createSampler" => Self::CreateSampler,
            "deleteSampler" => Self::DeleteSampler(u!(2)),
            "bindSampler" => Self::BindSampler(u!(2), u!(3)),
            "samplerParameter" => Self::SamplerParameter(u!(2), u!(3), n!(4)),
            "getSamplerParameter" => Self::GetSamplerParameter(u!(2), u!(3)),
            "enableExtension" => Self::EnableExtension(arg_str(realm, args, 2)?),
            "fragDataLocation" => Self::FragDataLocation(u!(2), arg_str(realm, args, 3)?),
            "clearBuffer" => Self::ClearBuffer(u!(2), n!(3) as i32, n!(4), [n!(5), n!(6), n!(7), n!(8)], n!(9) as u8),
            "copyBufferSubData" => Self::CopyBufferSubData(u!(2), u!(3), n!(4), n!(5), n!(6)),
            "getBufferSubData" => Self::GetBufferSubData(u!(2), n!(3), n!(4)),
            "texStorage" => Self::TexStorage(u!(2), n!(3) as i32, u!(4), n!(5) as i32, n!(6) as i32, n!(7) as i32),
            "copyTexImage" => Self::CopyTexImage(u!(2), n!(3) as i32, u!(4), n!(5) as i32, n!(6) as i32, n!(7) as i32, n!(8) as i32, n!(9) as i32),
            "copyTexSubImage" => Self::CopyTexSubImage(u!(2), n!(3) as i32, n!(4) as i32, n!(5) as i32, n!(6) as i32, n!(7) as i32, n!(8) as i32, n!(9) as i32, n!(10) as i32),
            "texImageX" => {
                let unpack = unpack_args(realm, args, 12)?;
                Self::TexImageX(u!(2), n!(3) as i32, u!(4), n!(5) as i32, n!(6) as i32, n!(7) as i32, n!(8) as i32, u!(9), u!(10),
                    if arg(args, 11).is_nullish() { None } else { Some(byte_source(realm, &arg(args, 11))?) }, unpack)
            }
            "texSubImageX" | "texSubImage3" => {
                let unpack = unpack_args(realm, args, 13)?;
                Self::TexSubImageX(u!(2), n!(3) as i32, n!(4) as i32, n!(5) as i32, n!(6) as i32, n!(7) as i32, n!(8) as i32, n!(9) as i32, u!(10), u!(11), byte_source(realm, &arg(args, 12))?, unpack)
            }
            "texImageDom" => Self::TexImageDom(u!(2), n!(3) as i32, u!(4), u!(5), u!(6), u!(7), u!(8), u!(9), byte_source(realm, &arg(args, 10))?, b!(11), b!(12)),
            "texSubImageDom" => Self::TexSubImageDom(u!(2), n!(3) as i32, n!(4) as i32, n!(5) as i32, n!(6) as i32, u!(7), u!(8), u!(9), u!(10), u!(11), byte_source(realm, &arg(args, 12))?, b!(13), b!(14)),
            "getTexParameter" => Self::GetTexParameter(u!(2), u!(3)),
            "texImage" => Self::TexImage(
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
            "texSubImage" => Self::TexSubImage(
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

    fn draws(&self) -> bool {
        matches!(
            self,
            Self::Clear(_)
                | Self::ClearBuffer(..)
                | Self::BlitFramebuffer(..)
                | Self::DrawArrays(..)
                | Self::DrawElements(..)
                | Self::DrawArraysInstanced(..)
                | Self::DrawElementsInstanced(..)
        )
    }

    /// Commands that can be deferred for a canvas nobody sees.
    fn deferrable(&self) -> bool {
        matches!(
            self,
            Self::Clear(_) | Self::DrawArrays(..) | Self::DrawElements(..) | Self::DrawArraysInstanced(..) | Self::DrawElementsInstanced(..)
        )
    }

    /// Commands that look at the read framebuffer.
    fn reads(&self) -> bool {
        matches!(
            self,
            Self::ReadPixels(..)
                | Self::ReadPixelsWide(..)
                | Self::BlitFramebuffer(..)
                | Self::CopyTexImage(..)
                | Self::CopyTexSubImage(..)
        )
    }

    fn execute(self, record: &mut DrawingContext) -> GlResult {
        let ctx = &mut record.ctx;
        let result: Result<Reply, rabbithole_webgl::Error> = (|| {
            Ok(match self {
                Self::CreateShader(kind) => Reply::Number(ctx.create_shader(kind)? as f64),
                Self::ShaderSource(id, source) => {
                    ctx.shader_source(id, &source)?;
                    Reply::Void
                }
                Self::CompileShader(id) => {
                    ctx.compile_shader(id)?;
                    Reply::Void
                }
                Self::ShaderStatus(id) => Reply::Bool(ctx.shader_compile_status(id)?),
                Self::ShaderLog(id) => Reply::Text(ctx.shader_info_log(id)?.to_string()),
                Self::IsShader(id) => Reply::Bool(ctx.shader_compile_status(id).is_ok()),
                Self::GetShaderSource(id) => Reply::Text(ctx.shader_source_text(id)?.to_string()),
                Self::DeleteShader(id) => {
                    ctx.delete_shader(id)?;
                    Reply::Void
                }
                Self::CreateProgram => Reply::Number(ctx.create_program() as f64),
                Self::DetachShader(p, s) => {
                    ctx.detach_shader(p, s)?;
                    Reply::Void
                }
                Self::AttachShader(p, s) => {
                    ctx.attach_shader(p, s)?;
                    Reply::Void
                }
                Self::LinkProgram(p) => {
                    ctx.link_program(p)?;
                    Reply::Void
                }
                Self::ProgramStatus(p) => Reply::Bool(ctx.program_link_status(p)?),
                Self::ValidateProgram(p) => {
                    ctx.validate_program(p)?;
                    Reply::Void
                }
                Self::ProgramValidationStatus(p) => Reply::Bool(ctx.program_validation_status(p)?),
                Self::ProgramLog(p) => Reply::Text(ctx.program_info_log(p)?.to_string()),
                Self::IsProgram(p) => Reply::Bool(ctx.program_link_status(p).is_ok()),
                Self::UseProgram(p) => {
                    ctx.use_program(p)?;
                    Reply::Void
                }
                Self::DeleteProgram(p) => {
                    ctx.delete_program(p)?;
                    Reply::Void
                }
                Self::AttribLocation(p, name) => {
                    Reply::Number(ctx.get_attrib_location(p, &name)? as f64)
                }
                Self::BindAttrib(p, index, name) => {
                    ctx.bind_attrib_location(p, index, &name)?;
                    Reply::Void
                }
                Self::UniformLocation(p, name) => {
                    Reply::Number(ctx.get_uniform_location(p, &name)?.unwrap_or(-1) as f64)
                }
                Self::Uniform(location, components, values) => {
                    ctx.uniform_f32_components(location, components, &values)?;
                    Reply::Void
                }
                Self::UniformV(location, components, kind, values) => {
                    ctx.uniform_values(location, components, kind, &values)?;
                    Reply::Void
                }
                Self::MatrixV(location, cols, rows, transpose, values) => {
                    ctx.uniform_matrix(location, cols, rows, transpose, &values)?;
                    Reply::Void
                }
                Self::Matrix(location, dimension, transpose, values) => {
                    match dimension {
                        2 => ctx.uniform_matrix2fv(location, transpose, &values)?,
                        3 => ctx.uniform_matrix3fv(location, transpose, &values)?,
                        4 => ctx.uniform_matrix4fv(location, transpose, &values)?,
                        _ => return Err(rabbithole_webgl::Error::InvalidValue),
                    }
                    Reply::Void
                }
                Self::CreateVertexArray => Reply::Number(ctx.create_vertex_array()? as f64),
                Self::BindVertexArray(id) => {
                    ctx.bind_vertex_array(id)?;
                    Reply::Void
                }
                Self::DeleteVertexArray(id) => {
                    ctx.delete_vertex_array(id)?;
                    Reply::Void
                }
                Self::IsVertexArray(id) => Reply::Bool(ctx.is_vertex_array(id)),
                Self::CreateBuffer => Reply::Number(ctx.create_buffer() as f64),
                Self::BindBuffer(target, buffer) => {
                    ctx.bind_buffer(target, buffer)?;
                    Reply::Void
                }
                Self::BufferData(target, bytes) => {
                    ctx.buffer_data(target, &bytes)?;
                    Reply::Void
                }
                Self::BufferSize(target, size) => {
                    ctx.buffer_data_size(target, size)?;
                    Reply::Void
                }
                Self::BufferSubData(target, offset, bytes) => {
                    ctx.buffer_sub_data(target, offset, &bytes)?;
                    Reply::Void
                }
                Self::DeleteBuffer(id) => {
                    ctx.delete_buffer(id)?;
                    Reply::Void
                }
                Self::AttribPointer(index, size, ty, normalize, stride, offset) => {
                    ctx.vertex_attrib_pointer(index, size, ty, normalize, stride, offset)?;
                    Reply::Void
                }
                Self::AttribIPointer(index, size, ty, stride, offset) => {
                    ctx.vertex_attrib_i_pointer(index, size, ty, stride, offset)?;
                    Reply::Void
                }
                Self::AttribI(index, value, signed) => {
                    ctx.vertex_attrib_int(index, value, signed)?;
                    Reply::Void
                }
                Self::EnableAttrib(index, enabled) => {
                    ctx.enable_vertex_attrib_array(index, enabled)?;
                    Reply::Void
                }
                Self::Attrib(index, value) => {
                    ctx.vertex_attrib(index, value)?;
                    Reply::Void
                }
                Self::Viewport(x, y, w, h) => {
                    ctx.viewport(x, y, w, h)?;
                    Reply::Void
                }
                Self::Scissor(x, y, w, h) => {
                    ctx.scissor(x, y, w, h)?;
                    Reply::Void
                }
                Self::EnableScissor(enabled) => {
                    ctx.enable_scissor(enabled);
                    Reply::Void
                }
                Self::EnableDepth(enabled) => {
                    ctx.enable_depth_test(enabled);
                    Reply::Void
                }
                Self::EnableBlend(enabled) => {
                    ctx.enable_blend(enabled);
                    Reply::Void
                }
                Self::BlendFunc(sr, dr, sa, da) => {
                    ctx.blend_func_separate(sr, dr, sa, da)?;
                    Reply::Void
                }
                Self::BlendEquation(rgb, alpha) => {
                    ctx.blend_equation_separate(rgb, alpha)?;
                    Reply::Void
                }
                Self::BlendColor(color) => {
                    ctx.blend_color(color);
                    Reply::Void
                }
                Self::DepthMask(enabled) => {
                    ctx.depth_mask(enabled);
                    Reply::Void
                }
                Self::DepthFunc(func) => {
                    ctx.depth_func(func)?;
                    Reply::Void
                }
                Self::FrontFace(winding) => {
                    ctx.front_face(winding)?;
                    Reply::Void
                }
                Self::ColorMask(mask) => {
                    ctx.color_mask(mask);
                    Reply::Void
                }
                Self::ClearColor(color) => {
                    ctx.clear_color(color);
                    Reply::Void
                }
                Self::ClearDepth(value) => {
                    ctx.clear_depth(value);
                    Reply::Void
                }
                Self::Clear(mask) => {
                    ctx.clear(mask)?;
                    Reply::Void
                }
                Self::AttribDivisor(index, divisor) => {
                    ctx.vertex_attrib_divisor(index, divisor)?;
                    Reply::Void
                }
                Self::DrawArraysInstanced(mode, first, count, instances) => {
                    ctx.draw_arrays_instanced(mode, first, count, instances)?;
                    Reply::Void
                }
                Self::DrawElementsInstanced(mode, count, kind, offset, instances) => {
                    ctx.draw_elements_instanced(mode, count, kind, offset, instances)?;
                    Reply::Void
                }
                Self::DrawArrays(mode, first, count) => {
                    ctx.draw_arrays(mode, first, count)?;
                    Reply::Void
                }
                Self::DrawElements(mode, count, ty, offset) => {
                    ctx.draw_elements(mode, count, ty, offset)?;
                    Reply::Void
                }
                Self::ReadPixelsWide(x, y, w, h) => Reply::Bytes(ctx.read_pixels_wide(x, y, w, h)?),
                Self::ReadKind => Reply::Number(ctx.read_buffer_kind_code() as f64),
                Self::ReadPixels(x, y, w, h) => {
                    let mut bytes = ctx.read_pixels(x, y, w, h)?;
                    if !record.alpha && ctx.reads_default_framebuffer() {
                        let (bw, bh) = ctx.dimensions();
                        for (i, pixel) in bytes.chunks_exact_mut(4).enumerate() {
                            let px = x as i64 + (i % w.max(1) as usize) as i64;
                            let py = y as i64 + (i / w.max(1) as usize) as i64;
                            if px >= 0 && py >= 0 && px < bw as i64 && py < bh as i64 {
                                pixel[3] = 255;
                            }
                        }
                    }
                    Reply::Bytes(bytes)
                }
                Self::BlitFramebuffer(source, destination, mask, filter) => {
                    ctx.blit_framebuffer(source, destination, mask, filter)?;
                    Reply::Void
                }
                Self::ReadBuffer(selection) => {
                    ctx.read_buffer_select(selection)?;
                    Reply::Void
                }
                Self::DrawBuffers(count, list) => {
                    if count > 4 {
                        return Err(rabbithole_webgl::Error::InvalidValue);
                    }
                    ctx.draw_buffers(&list[..count as usize])?;
                    Reply::Void
                }
                Self::DrawBufferAt(i) => Reply::Number(ctx.draw_buffer_selection_at(i as usize)? as f64),
                Self::FramebufferTextureLayer(target, attachment, texture, level, layer) => {
                    ctx.framebuffer_texture_layer(target, attachment, texture, level, layer)?;
                    Reply::Void
                }
                Self::RenderbufferMultisample(target, samples, format, w, h) => {
                    ctx.renderbuffer_storage_multisample(target, samples, format, w, h)?;
                    Reply::Void
                }
                Self::BufferSelection(read) => Reply::Number(if read {
                    ctx.read_buffer_selection()?
                } else { ctx.draw_buffer_selection()? } as f64),
                Self::Width => Reply::Number(ctx.dimensions().0 as f64),
                Self::Height => Reply::Number(ctx.dimensions().1 as f64),
                Self::ReadWidth => Reply::Number(ctx.read_dimensions()?.0 as f64),
                Self::ReadHeight => Reply::Number(ctx.read_dimensions()?.1 as f64),
                Self::CreateFramebuffer => Reply::Number(ctx.create_framebuffer() as f64),
                Self::BindFramebuffer(target, id) => {
                    ctx.bind_framebuffer(target, id)?;
                    Reply::Void
                }
                Self::DeleteFramebuffer(id) => {
                    ctx.delete_framebuffer(id)?;
                    Reply::Void
                }
                Self::CheckFramebuffer(target) => {
                    Reply::Number(ctx.check_framebuffer_status(target)? as f64)
                }
                Self::FramebufferTexture(target, attachment, textarget, id, level) => {
                    ctx.framebuffer_texture_2d(target, attachment, textarget, id, level)?;
                    Reply::Void
                }
                Self::FramebufferRenderbuffer(target, attachment, rbtarget, id) => {
                    ctx.framebuffer_renderbuffer(target, attachment, rbtarget, id)?;
                    Reply::Void
                }
                Self::FramebufferAttachment(target, attachment, pname) => Reply::Number(
                    ctx.framebuffer_attachment_parameter(target, attachment, pname)? as f64,
                ),
                Self::FramebufferBits(pname) => Reply::Number(ctx.framebuffer_bits(pname)? as f64),
                Self::CreateRenderbuffer => Reply::Number(ctx.create_renderbuffer() as f64),
                Self::BindRenderbuffer(target, id) => {
                    ctx.bind_renderbuffer(target, id)?;
                    Reply::Void
                }
                Self::DeleteRenderbuffer(id) => {
                    ctx.delete_renderbuffer(id)?;
                    Reply::Void
                }
                Self::RenderbufferStorage(target, format, width, height) => {
                    ctx.renderbuffer_storage(target, format, width, height)?;
                    Reply::Void
                }
                Self::RenderbufferParameter(target, pname) => {
                    Reply::Number(ctx.renderbuffer_parameter(target, pname)? as f64)
                }
                Self::ActiveAttribs(p) => Reply::Infos(ctx.active_attributes(p)?),
                Self::ActiveUniforms(p) => Reply::Infos(ctx.active_uniforms(p)?),
                Self::GetUniform(p, location) => {
                    let mut values = ctx.get_uniform_numbers(p, location)?;
                    values.insert(0, ctx.get_uniform_kind(p, location)? as f64);
                    Reply::Doubles(values)
                }
                Self::UniformI(location, values) => {
                    ctx.uniform_i32(location, &values)?;
                    Reply::Void
                }
                Self::CreateTexture => Reply::Number(ctx.create_texture() as f64),
                Self::ActiveTexture(unit) => {
                    ctx.active_texture(unit)?;
                    Reply::Void
                }
                Self::BindTexture(target, id) => {
                    ctx.bind_texture(target, id)?;
                    Reply::Void
                }
                Self::DeleteTexture(id) => {
                    ctx.delete_texture(id)?;
                    Reply::Void
                }
                Self::TexParameterF(target, name, value) => {
                    ctx.tex_parameter(target, name, value as f32, value as i32)?;
                    Reply::Void
                }
                Self::FragDataLocation(p, name) => Reply::Number(ctx.frag_data_location(p, &name)? as f64),
                Self::ClearBuffer(buffer, drawbuffer, depth, values, kind) => {
                    ctx.clear_buffer(buffer, drawbuffer, &values, depth as f32, kind)?;
                    Reply::Void
                }
                Self::CopyBufferSubData(read, write, from, to, size) => {
                    ctx.copy_buffer_sub_data(read, write, from as i64, to as i64, size as i64)?;
                    Reply::Void
                }
                Self::GetBufferSubData(target, offset, len) => Reply::Bytes(ctx.get_buffer_sub_data(target, offset as i64, len as usize)?),
                Self::EnableExtension(name) => {
                    ctx.enable_extension(&name);
                    Reply::Void
                }
                Self::CreateSampler => Reply::Number(ctx.create_sampler() as f64),
                Self::DeleteSampler(id) => {
                    ctx.delete_sampler(id);
                    Reply::Void
                }
                Self::BindSampler(unit, id) => {
                    ctx.bind_sampler(unit, id)?;
                    Reply::Void
                }
                Self::SamplerParameter(id, pname, value) => {
                    ctx.sampler_parameter(id, pname, value as f32, value as i32)?;
                    Reply::Void
                }
                Self::GetSamplerParameter(id, pname) => Reply::Number(ctx.sampler_parameter_value(id, pname)?),
                Self::SamplesPassed => Reply::Number(ctx.samples_passed() as f64),
                Self::BindBufferRange(target, index, id, offset, size) => {
                    ctx.bind_buffer_range(target, index, id, offset as i64, size as i64)?;
                    Reply::Void
                }
                Self::IndexedParameter(pname, index) => Reply::Number(ctx.indexed_parameter(pname, index)?),
                Self::UniformBlockCount(p) => Reply::Number(ctx.active_uniform_block_count(p)? as f64),
                Self::UniformBlockIndex(p, name) => Reply::Number(ctx.uniform_block_index(p, &name)? as f64),
                Self::UniformBlockName(p, index) => Reply::Text(ctx.active_uniform_block_name(p, index)?),
                Self::UniformBlockParameter(p, index, pname) => Reply::Doubles(ctx.active_uniform_block_parameter(p, index, pname)?),
                Self::UniformBlockBinding(p, index, binding) => {
                    ctx.uniform_block_binding(p, index, binding)?;
                    Reply::Void
                }
                Self::UniformIndices(p, names) => {
                    let names: Vec<String> = names.split('\u{0}').map(str::to_string).collect();
                    Reply::Doubles(ctx.uniform_indices(p, &names)?.into_iter().map(|i| i as f64).collect())
                }
                Self::ActiveUniformsParameter(p, indices, pname) => {
                    let indices: Vec<u32> = indices.into_iter().map(|i| i as u32).collect();
                    Reply::Doubles(ctx.active_uniforms_parameter(p, &indices, pname)?)
                }
                Self::FeedbackVaryings(p, names, mode) => {
                    let names: Vec<String> = if names.is_empty() { Vec::new() } else { names.split('\u{0}').map(str::to_string).collect() };
                    ctx.transform_feedback_varyings(p, names, mode)?;
                    Reply::Void
                }
                Self::FeedbackVarying(p, index) => Reply::Infos(vec![ctx.transform_feedback_varying(p, index)?]),
                Self::FeedbackVaryingCount(p) => {
                    let (n, mode) = ctx.transform_feedback_varying_count(p)?;
                    Reply::Doubles(vec![n as f64, mode as f64])
                }
                Self::CreateFeedback => Reply::Number(ctx.create_transform_feedback() as f64),
                Self::DeleteFeedback(id) => {
                    ctx.delete_transform_feedback(id)?;
                    Reply::Void
                }
                Self::BindFeedback(id) => {
                    ctx.bind_transform_feedback(id)?;
                    Reply::Void
                }
                Self::BeginFeedback(mode) => {
                    ctx.begin_transform_feedback(mode)?;
                    Reply::Void
                }
                Self::EndFeedback => {
                    ctx.end_transform_feedback()?;
                    Reply::Void
                }
                Self::PauseFeedback(pause) => {
                    ctx.pause_transform_feedback(pause)?;
                    Reply::Void
                }
                Self::FeedbackPrimitives => Reply::Number(ctx.feedback_primitives() as f64),
                Self::RasterizerDiscard(on) => {
                    ctx.enable_rasterizer_discard(on);
                    Reply::Void
                }
                Self::EnableCull(on) => {
                    ctx.enable_cull_face(on);
                    Reply::Void
                }
                Self::CullFace(mode) => {
                    ctx.cull_face(mode)?;
                    Reply::Void
                }
                Self::EnablePolygonOffset(on) => {
                    ctx.enable_polygon_offset(on);
                    Reply::Void
                }
                Self::PolygonOffset(f, u) => {
                    ctx.polygon_offset_values(f as f32, u as f32);
                    Reply::Void
                }
                Self::DepthRange(n, f) => {
                    ctx.depth_range(n as f32, f as f32)?;
                    Reply::Void
                }
                Self::EnableStencil(on) => {
                    ctx.enable_stencil(on);
                    Reply::Void
                }
                Self::StencilState(v) => {
                    ctx.stencil_state([[v[0], v[1], v[2], v[3], v[4], v[5], v[6]], [v[7], v[8], v[9], v[10], v[11], v[12], v[13]]]);
                    Reply::Void
                }
                Self::ClearStencil(v) => {
                    ctx.clear_stencil_value(v);
                    Reply::Void
                }
                Self::GenerateMipmap(target) => {
                    ctx.generate_mipmap(target)?;
                    Reply::Void
                }
                Self::TexStorage(target, levels, internal, w, h, d) => {
                    ctx.tex_storage(target, levels, internal, w, h, d)?;
                    Reply::Void
                }
                Self::CopyTexImage(target, level, internal, x, y, w, h, border) => {
                    ctx.copy_tex_image_2d(target, level, internal, x, y, w, h, border)?;
                    Reply::Void
                }
                Self::CopyTexSubImage(target, level, xo, yo, zo, x, y, w, h) => {
                    ctx.copy_tex_sub_image(target, level, xo, yo, zo, x, y, w, h)?;
                    Reply::Void
                }
                Self::TexImageX(target, level, internal, w, h, d, border, format, ty, data, unpack) => {
                    ctx.tex_image(target, level, internal, w, h, d, border, format, ty, data.as_deref(), &unpack)?;
                    Reply::Void
                }
                Self::TexSubImageX(target, level, x, y, z, w, h, d, format, ty, data, unpack) => {
                    ctx.tex_sub_image(target, level, x, y, z, w, h, d, format, ty, &data, &unpack)?;
                    Reply::Void
                }
                Self::TexImageDom(target, level, internal, format, ty, w, h, d, rgba, flip, premultiply) => {
                    ctx.tex_image_rgba8(target, level, internal, format, ty, w, h, d, &rgba, flip, premultiply)?;
                    Reply::Void
                }
                Self::TexSubImageDom(target, level, x, y, z, w, h, d, format, ty, rgba, flip, premultiply) => {
                    ctx.tex_sub_image_rgba8(target, level, x, y, z, w, h, d, format, ty, &rgba, flip, premultiply)?;
                    Reply::Void
                }
                Self::TexParameter(target, name, value) => {
                    ctx.tex_parameter_i(target, name, value)?;
                    Reply::Void
                }
                Self::GetTexParameter(target, name) => {
                    Reply::Number(ctx.texture_parameter_value(target, name)?)
                }
                Self::TexImage(target, level, internal, w, h, border, format, ty, data) => {
                    ctx.tex_image_2d(
                        target,
                        level,
                        internal,
                        w,
                        h,
                        border,
                        format,
                        ty,
                        data.as_deref(),
                    )?;
                    Reply::Void
                }
                Self::TexSubImage(target, level, x, y, w, h, format, ty, data) => {
                    ctx.tex_sub_image_2d(target, level, x, y, w, h, format, ty, &data)?;
                    Reply::Void
                }
            })
        })();
        result.map_err(|e| e.code())
    }
}

fn command(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let id = canvas2d::surface_id(realm, &arg(args, 0))?;
    let op = arg_str(realm, args, 1)?;
    let Some(command) = Command::parse(realm, &op, args)? else {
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
        let result = command.execute(record);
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
        if v.read || record.preserve || v.run < DEFER_AFTER_FRAMES {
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
/// Returns whether its picture is still deferred.
pub(crate) fn present_info(id: u32, node: NodeId) -> bool {
    canvas2d::store_unsynced(|store| {
        store.webgl.contexts.get_mut(&id).is_some_and(|record| {
            record.visibility.owner = Some(node);
            record.has_deferred()
        })
    })
}

pub(crate) fn install(realm: &mut Realm, target: ObjectId) {
    realm.define_method(target, "webglLimits", 0, limits);
    realm.define_method(target, "webglNew", 9, create);
    realm.define_method(target, "webglResize", 3, resize);
    realm.define_method(target, "webglCall", 2, command);
    realm.define_method(target, "webglLose", 1, lose);
    realm.define_method(target, "webglDiscard", 1, discard);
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
        store.contexts.insert(1, DrawingContext { ctx, alpha: true, premultiplied: false, preserve: false, dirty: true, visibility: Visibility::default() });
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
