//! The GL commands of a context as plain data, and their execution.
//!
//! The bindings turn script values into a [`Command`] before any state is
//! touched. The same value can then be run here, recorded, or sent to another
//! process and run there.
use crate::{ActiveInfo, Context, Error, Unpack};

/// What a command answers when it succeeds.
#[derive(Debug)]
pub enum Reply {
    Void,
    Number(f64),
    Bool(bool),
    Text(String),
    Bytes(Vec<u8>),
    Infos(Vec<ActiveInfo>),
    Values(Vec<f32>),
    Doubles(Vec<f64>),
}

/// One call on a context. Object ids and uniform locations are the numbers
/// the context handed out.
#[derive(Clone, Debug)]
pub enum Command {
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
    TexImageX(u32, i32, u32, i32, i32, i32, i32, u32, u32, Option<Vec<u8>>, Unpack),
    /// target, level, x, y, z, w, h, d, format, type, data, unpack
    TexSubImageX(u32, i32, i32, i32, i32, i32, i32, i32, u32, u32, Vec<u8>, Unpack),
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

/// Where a command has to go when the pixels are kept elsewhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Answered from the context's own state.
    Query,
    /// Answered from what drawing produced.
    Pixels,
    /// Changes state.
    State,
}

impl Command {
    /// No `_` arm: a new command has to be placed.
    pub fn kind(&self) -> Kind {
        use Command::*;
        match self {
            ShaderStatus(..) | ShaderLog(..) | IsShader(..) | GetShaderSource(..) | ProgramValidationStatus(..)
            | ProgramStatus(..) | ProgramLog(..) | IsProgram(..) | AttribLocation(..) | UniformLocation(..)
            | IsVertexArray(..) | ReadKind | BufferSelection(..) | DrawBufferAt(..) | Width | Height | ReadWidth
            | ReadHeight | CheckFramebuffer(..) | FramebufferAttachment(..) | FramebufferBits(..)
            | RenderbufferParameter(..) | ActiveAttribs(..) | ActiveUniforms(..) | GetUniform(..)
            | GetTexParameter(..) | FeedbackVarying(..) | FeedbackVaryingCount(..) | FeedbackPrimitives
            | IndexedParameter(..) | UniformBlockCount(..) | UniformBlockIndex(..) | UniformBlockName(..)
            | UniformBlockParameter(..) | UniformIndices(..) | ActiveUniformsParameter(..)
            | GetSamplerParameter(..) | FragDataLocation(..) => Kind::Query,

            ReadPixels(..) | ReadPixelsWide(..) | GetBufferSubData(..) | SamplesPassed => Kind::Pixels,

            CreateShader(..) | ShaderSource(..) | CompileShader(..) | DeleteShader(..) | CreateProgram
            | AttachShader(..) | DetachShader(..) | LinkProgram(..) | ValidateProgram(..) | UseProgram(..)
            | DeleteProgram(..) | BindAttrib(..) | Uniform(..) | Matrix(..) | UniformV(..) | MatrixV(..)
            | CreateVertexArray | BindVertexArray(..) | DeleteVertexArray(..) | CreateBuffer | BindBuffer(..)
            | BufferData(..) | BufferSize(..) | BufferSubData(..) | DeleteBuffer(..) | AttribPointer(..)
            | EnableAttrib(..) | Attrib(..) | Viewport(..) | Scissor(..) | EnableScissor(..) | EnableDepth(..)
            | EnableBlend(..) | BlendFunc(..) | BlendEquation(..) | BlendColor(..) | DepthMask(..) | DepthFunc(..)
            | FrontFace(..) | ColorMask(..) | ClearColor(..) | ClearDepth(..) | Clear(..) | AttribDivisor(..)
            | DrawArraysInstanced(..) | DrawElementsInstanced(..) | DrawArrays(..) | DrawElements(..)
            | BlitFramebuffer(..) | ReadBuffer(..) | DrawBuffers(..) | FramebufferTextureLayer(..)
            | RenderbufferMultisample(..) | CreateFramebuffer | BindFramebuffer(..) | DeleteFramebuffer(..)
            | FramebufferTexture(..) | FramebufferRenderbuffer(..) | CreateRenderbuffer | BindRenderbuffer(..)
            | DeleteRenderbuffer(..) | RenderbufferStorage(..) | UniformI(..) | CreateTexture | ActiveTexture(..)
            | BindTexture(..) | DeleteTexture(..) | TexParameter(..) | TexImage(..) | TexSubImage(..) | TexImageX(..)
            | TexSubImageX(..) | TexImageDom(..) | TexSubImageDom(..) | TexStorage(..) | CopyTexImage(..)
            | CopyTexSubImage(..) | GenerateMipmap(..) | EnableCull(..) | CullFace(..) | EnablePolygonOffset(..)
            | PolygonOffset(..) | DepthRange(..) | EnableStencil(..) | StencilState(..) | ClearStencil(..)
            | FeedbackVaryings(..) | CreateFeedback | DeleteFeedback(..) | BindFeedback(..) | BeginFeedback(..)
            | EndFeedback | PauseFeedback(..) | RasterizerDiscard(..) | BindBufferRange(..)
            | UniformBlockBinding(..) | CreateSampler | DeleteSampler(..) | BindSampler(..) | SamplerParameter(..)
            | EnableExtension(..) | AttribI(..) | AttribIPointer(..) | ClearBuffer(..) | CopyBufferSubData(..)
            | TexParameterF(..) => Kind::State,
        }
    }

    /// Answered from state alone: it never has to leave the process.
    pub fn is_query(&self) -> bool {
        self.kind() == Kind::Query
    }

    /// Its answer comes from whoever keeps the pixels and buffers.
    pub fn needs_pixels(&self) -> bool {
        self.kind() == Kind::Pixels
    }

    /// Has to reach every copy of the context, in order.
    pub fn changes_state(&self) -> bool {
        self.kind() == Kind::State
    }

    /// Commands that draw into the draw framebuffer.
    pub fn draws(&self) -> bool {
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
    pub fn deferrable(&self) -> bool {
        matches!(
            self,
            Self::Clear(_) | Self::DrawArrays(..) | Self::DrawElements(..) | Self::DrawArraysInstanced(..) | Self::DrawElementsInstanced(..)
        )
    }

    /// Commands that look at the read framebuffer.
    pub fn reads(&self) -> bool {
        matches!(
            self,
            Self::ReadPixels(..)
                | Self::ReadPixelsWide(..)
                | Self::BlitFramebuffer(..)
                | Self::CopyTexImage(..)
                | Self::CopyTexSubImage(..)
        )
    }

    /// Runs the command; `Err` is the GL error code. `alpha` is the context's
    /// `alpha` attribute: without the channel, pixels read from the drawing
    /// buffer are opaque.
    pub fn execute(self, ctx: &mut Context, alpha: bool) -> Result<Reply, u32> {
        let result: Result<Reply, Error> = (|| {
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
                        _ => return Err(Error::InvalidValue),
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
                    if !alpha && ctx.reads_default_framebuffer() {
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
                        return Err(Error::InvalidValue);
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

#[cfg(test)]
#[path = "command_tests.rs"]
mod tests;
