//! Turns a WebGL trace into a page any browser can open, which makes the same
//! calls through the WebGL API: `trace_page TRACE DIR` writes DIR/index.html,
//! calls.json and data.bin. Serve the directory over HTTP.
//!
//! The page draws one recorded frame per animation frame and at the end sends
//! `{frames, ms, interval}` to `result` (POST). `?stop=N` stops after frame N
//! and sends that picture as a PNG data URL too; `?loop=N` repeats the frames
//! from N on. `?check` asks for errors after every call and sends them too.
//!
//! A trace holds what a page drew with: keep what this writes private.
use rabbithole_webgl::command::{Command, Reply};
use rabbithole_webgl::trace::{Record, Trace};
use rabbithole_webgl::wire::Batch;
use rabbithole_webgl::Context;
use std::collections::HashMap;
use std::fmt::Write as _;

const PAGE: &str = include_str!("trace_page.html");

struct Out {
    json: String,
    data: Vec<u8>,
    /// (program, location) to the uniform's name.
    names: HashMap<(u32, i32), String>,
    program: u32,
}

fn created(command: &Command) -> Option<&'static str> {
    Some(match command {
        Command::CreateShader(_) => "Shader",
        Command::CreateProgram => "Program",
        Command::CreateVertexArray => "VertexArray",
        Command::CreateBuffer => "Buffer",
        Command::CreateFramebuffer => "Framebuffer",
        Command::CreateRenderbuffer => "Renderbuffer",
        Command::CreateTexture => "Texture",
        Command::CreateSampler => "Sampler",
        _ => return None,
    })
}

fn text(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            c if (c as u32) < 32 => write!(out, "\\u{:04x}", c as u32).unwrap(),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

impl Out {
    fn call(&mut self, name: &str, args: &[String]) {
        if !self.json.ends_with('[') {
            self.json.push(',');
        }
        write!(self.json, "[\"{name}\"").unwrap();
        for a in args {
            write!(self.json, ",{a}").unwrap();
        }
        self.json.push(']');
    }
    fn blob(&mut self, bytes: &[u8]) -> String {
        let at = self.data.len();
        self.data.extend_from_slice(bytes);
        format!("{{\"b\":[{at},{}]}}", bytes.len())
    }
    fn uniform(&self, location: i32) -> String {
        self.names.get(&(self.program, location)).map_or("null".into(), |n| format!("{{\"u\":{}}}", text(n)))
    }

    /// Says what a program's names mean here: another browser gives others.
    fn link(&mut self, context: &mut Context, program: u32) {
        if let Ok(attributes) = context.active_attributes(program) {
            for a in attributes {
                if let Ok(at @ 0..) = context.get_attrib_location(program, &a.name) {
                    self.call("bindAttribLocation", &[program.to_string(), at.to_string(), text(&a.name)]);
                }
            }
        }
        self.call("linkProgram", &[program.to_string()]);
        for u in context.active_uniforms(program).unwrap_or_default() {
            let base = u.name.trim_end_matches("[0]").to_string();
            for i in 0..u.size.max(1) {
                let name = if u.size > 1 || u.name.ends_with("[0]") { format!("{base}[{i}]") } else { u.name.clone() };
                if let Ok(Some(at)) = context.get_uniform_location(program, &name) {
                    self.names.insert((program, at), name);
                }
            }
        }
    }

    fn command(&mut self, context: &mut Context, command: &Command) -> Result<(), String> {
        use Command::*;
        macro_rules! call {
            ($name:expr $(, $arg:expr)*) => { self.call($name, &[$(format!("{:?}", $arg)),*]) };
        }
        let enable = |on: bool| if on { "enable" } else { "disable" };
        match command {
            ShaderSource(id, source) => self.call("shaderSource", &[id.to_string(), text(source)]),
            CompileShader(id) => call!("compileShader", id),
            DeleteShader(id) => call!("deleteShader", id),
            AttachShader(p, s) => call!("attachShader", p, s),
            DetachShader(p, s) => call!("detachShader", p, s),
            BindAttrib(p, i, name) => self.call("bindAttribLocation", &[p.to_string(), i.to_string(), text(name)]),
            LinkProgram(p) => self.link(context, *p),
            ValidateProgram(_) => {}
            UseProgram(p) => {
                self.program = *p;
                call!("useProgram", p);
            }
            DeleteProgram(p) => call!("deleteProgram", p),
            Uniform(at, n, v) => self.call(&format!("uniform{n}fv"), &[self.uniform(*at), format!("{v:?}")]),
            UniformI(at, v) => self.call("uniform1iv", &[self.uniform(*at), format!("{v:?}")]),
            UniformV(at, n, kind, v) => {
                let kind = match kind { 0x1404 => "iv", 0x1405 => "uiv", _ => "fv" };
                self.call(&format!("uniform{n}{kind}"), &[self.uniform(*at), format!("{v:?}")]);
            }
            Matrix(at, n, transpose, v) => self.call(&format!("uniformMatrix{n}fv"), &[self.uniform(*at), transpose.to_string(), format!("{v:?}")]),
            MatrixV(at, c, r, transpose, v) => {
                let size = if c == r { c.to_string() } else { format!("{c}x{r}") };
                self.call(&format!("uniformMatrix{size}fv"), &[self.uniform(*at), transpose.to_string(), format!("{v:?}")]);
            }
            BindVertexArray(id) => call!("bindVertexArray", id),
            DeleteVertexArray(id) => call!("deleteVertexArray", id),
            BindBuffer(target, id) => call!("bindBuffer", target, id),
            BufferData(target, bytes) => {
                let blob = self.blob(bytes);
                self.call("bufferData", &[target.to_string(), blob, 0x88E8.to_string()]);
            }
            BufferSize(target, len) => call!("bufferData", target, len, 0x88E8),
            BufferSubData(target, at, bytes) => {
                let blob = self.blob(bytes);
                self.call("bufferSubData", &[target.to_string(), at.to_string(), blob]);
            }
            DeleteBuffer(id) => call!("deleteBuffer", id),
            AttribPointer(i, size, ty, normalize, stride, at) => call!("vertexAttribPointer", i, size, ty, normalize, stride, at),
            EnableAttrib(i, true) => call!("enableVertexAttribArray", i),
            EnableAttrib(i, false) => call!("disableVertexAttribArray", i),
            Attrib(i, v) => call!("vertexAttrib4fv", i, v),
            AttribDivisor(i, n) => call!("vertexAttribDivisor", i, n),
            Viewport(x, y, w, h) => call!("viewport", x, y, w, h),
            Scissor(x, y, w, h) => call!("scissor", x, y, w, h),
            EnableScissor(on) => call!(enable(*on), 0x0C11),
            EnableDepth(on) => call!(enable(*on), 0x0B71),
            EnableBlend(on) => call!(enable(*on), 0x0BE2),
            EnableCull(on) => call!(enable(*on), 0x0B44),
            EnablePolygonOffset(on) => call!(enable(*on), 0x8037),
            EnableStencil(on) => call!(enable(*on), 0x0B90),
            BlendFunc(a, b, c, d) => call!("blendFuncSeparate", a, b, c, d),
            BlendEquation(a, b) => call!("blendEquationSeparate", a, b),
            BlendColor([r, g, b, a]) => call!("blendColor", r, g, b, a),
            DepthMask(on) => call!("depthMask", on),
            DepthFunc(f) => call!("depthFunc", f),
            DepthRange(a, b) => call!("depthRange", a, b),
            FrontFace(f) => call!("frontFace", f),
            CullFace(f) => call!("cullFace", f),
            PolygonOffset(a, b) => call!("polygonOffset", a, b),
            ColorMask([r, g, b, a]) => call!("colorMask", r, g, b, a),
            ClearColor([r, g, b, a]) => call!("clearColor", r, g, b, a),
            ClearDepth(d) => call!("clearDepth", d),
            ClearStencil(s) => call!("clearStencil", s),
            StencilState(v) => {
                for (face, s) in [0x0404, 0x0405].iter().zip(v.chunks(7)) {
                    call!("stencilFuncSeparate", face, s[0], s[1] as i32, s[2]);
                    call!("stencilOpSeparate", face, s[3], s[4], s[5]);
                    call!("stencilMaskSeparate", face, s[6]);
                }
            }
            Clear(mask) => call!("clear", mask),
            ClearBuffer(0x84F9, i, depth, v, _) => call!("clearBufferfi", 0x84F9, i, depth, v[0]),
            ClearBuffer(buffer, i, _, v, kind) => {
                call!(["clearBufferfv", "clearBufferiv", "clearBufferuiv"][usize::from(*kind).min(2)], buffer, i, v)
            }
            DrawArrays(mode, first, n) => call!("drawArrays", mode, first, n),
            DrawElements(mode, n, ty, at) => call!("drawElements", mode, n, ty, at),
            DrawArraysInstanced(mode, first, n, times) => call!("drawArraysInstanced", mode, first, n, times),
            DrawElementsInstanced(mode, n, ty, at, times) => call!("drawElementsInstanced", mode, n, ty, at, times),
            BlitFramebuffer(a, b, mask, filter) => {
                call!("blitFramebuffer", a[0], a[1], a[2], a[3], b[0], b[1], b[2], b[3], mask, filter)
            }
            ReadBuffer(b) => call!("readBuffer", b),
            DrawBuffers(n, list) => call!("drawBuffers", &list[..*n as usize]),
            BindFramebuffer(target, id) => call!("bindFramebuffer", target, id),
            DeleteFramebuffer(id) => call!("deleteFramebuffer", id),
            FramebufferTexture(target, at, kind, id, level) => call!("framebufferTexture2D", target, at, kind, id, level),
            FramebufferTextureLayer(target, at, id, level, layer) => call!("framebufferTextureLayer", target, at, id, level, layer),
            FramebufferRenderbuffer(target, at, kind, id) => call!("framebufferRenderbuffer", target, at, kind, id),
            BindRenderbuffer(target, id) => call!("bindRenderbuffer", target, id),
            DeleteRenderbuffer(id) => call!("deleteRenderbuffer", id),
            RenderbufferStorage(target, format, w, h) => call!("renderbufferStorage", target, format, w, h),
            RenderbufferMultisample(target, n, format, w, h) => call!("renderbufferStorageMultisample", target, n, format, w, h),
            // (The unit's number, not its name.)
            ActiveTexture(unit) => call!("activeTexture", if *unit < 0x84C0 { unit + 0x84C0 } else { *unit }),
            BindTexture(target, id) => call!("bindTexture", target, id),
            DeleteTexture(id) => call!("deleteTexture", id),
            TexParameter(target, name, v) => call!("texParameteri", target, name, v),
            TexParameterF(target, name, v) => call!("texParameterf", target, name, v),
            GenerateMipmap(target) => call!("generateMipmap", target),
            TexStorage(target, levels, format, w, h, 1) if *target != 0x806F && *target != 0x8C1A => call!("texStorage2D", target, levels, format, w, h),
            TexStorage(target, levels, format, w, h, d) => call!("texStorage3D", target, levels, format, w, h, d),
            TexImage(target, level, internal, w, h, border, format, ty, data) => {
                let blob = data.as_ref().map_or("null".into(), |d| self.blob(d));
                call!("tight");
                let mut args: Vec<_> = [*target as i64, *level as i64, *internal as i64, *w as i64, *h as i64, *border as i64, *format as i64, *ty as i64].iter().map(i64::to_string).collect();
                args.push(blob);
                self.call("texImage2D", &args);
            }
            TexSubImage(target, level, x, y, w, h, format, ty, data) => {
                let blob = self.blob(data);
                call!("tight");
                let mut args: Vec<_> = [*target as i64, *level as i64, *x as i64, *y as i64, *w as i64, *h as i64, *format as i64, *ty as i64].iter().map(i64::to_string).collect();
                args.push(blob);
                self.call("texSubImage2D", &args);
            }
            TexImageX(target, level, internal, w, h, d, border, format, ty, data, u) => {
                let blob = data.as_ref().map_or("null".into(), |d| self.blob(d));
                call!("unpack", u.alignment, u.row_length, u.image_height, u.skip_pixels, u.skip_rows, u.skip_images, u.flip_y, u.premultiply);
                let three = *target == 0x806F || *target == 0x8C1A;
                let mut args: Vec<_> = [*target as i64, *level as i64, *internal as i64, *w as i64, *h as i64].iter().map(i64::to_string).collect();
                if three {
                    args.push(d.to_string());
                }
                args.extend([border.to_string(), format.to_string(), ty.to_string(), blob]);
                self.call(if three { "texImage3D" } else { "texImage2D" }, &args);
            }
            TexSubImageX(target, level, x, y, z, w, h, d, format, ty, data, u) => {
                let blob = self.blob(data);
                call!("unpack", u.alignment, u.row_length, u.image_height, u.skip_pixels, u.skip_rows, u.skip_images, u.flip_y, u.premultiply);
                let three = *target == 0x806F || *target == 0x8C1A;
                let numbers = if three { vec![*level, *x, *y, *z, *w, *h, *d] } else { vec![*level, *x, *y, *w, *h] };
                let mut args = vec![target.to_string()];
                args.extend(numbers.iter().map(i32::to_string));
                args.extend([format.to_string(), ty.to_string(), blob]);
                self.call(if three { "texSubImage3D" } else { "texSubImage2D" }, &args);
            }
            TexImageDom(target, level, internal, format, ty, w, h, 1, rgba, flip, premultiply) => {
                let blob = self.blob(rgba);
                call!("unpack", 4, 0, 0, 0, 0, 0, flip, premultiply);
                self.call("domImage", &[target.to_string(), level.to_string(), internal.to_string(), format.to_string(), ty.to_string(), w.to_string(), h.to_string(), blob]);
            }
            TexSubImageDom(target, level, x, y, 0, w, h, 1, format, ty, rgba, flip, premultiply) => {
                let blob = self.blob(rgba);
                call!("unpack", 4, 0, 0, 0, 0, 0, flip, premultiply);
                self.call("domSubImage", &[target.to_string(), level.to_string(), x.to_string(), y.to_string(), format.to_string(), ty.to_string(), w.to_string(), h.to_string(), blob]);
            }
            CopyTexImage(target, level, internal, x, y, w, h, border) => call!("copyTexImage2D", target, level, internal, x, y, w, h, border),
            BindSampler(unit, id) => call!("bindSampler", unit, id),
            SamplerParameter(id, name, v) => call!("samplerParameterf", id, name, v),
            BindBufferRange(target, i, id, at, len) if *len > 0.0 => call!("bindBufferRange", target, i, id, at, len),
            BindBufferRange(target, i, id, ..) => call!("bindBufferBase", target, i, id),
            UniformBlockBinding(p, i, binding) => {
                let name = context.active_uniform_block_name(*p, *i).map_err(|e| e.to_string())?;
                self.call("blockBinding", &[p.to_string(), text(&name), binding.to_string()]);
            }
            EnableExtension(name) => self.call("getExtension", &[text(name)]),
            other => return Err(format!("not known here: {}", format!("{other:?}").chars().take(60).collect::<String>())),
        }
        Ok(())
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).map(std::path::PathBuf::from).collect();
    let [trace, dir] = &args[..] else { return Err("trace_page TRACE DIR".into()) };
    let bytes = std::fs::read(trace)?;
    let mut trace = Trace::parse(&bytes)?;
    let c = trace.create;
    // Knows the names; draws nothing.
    let mut context = c.context()?;
    let mut out = Out {
        json: format!(
            "{{\"width\":{},\"height\":{},\"version\":{},\"attributes\":{{\"alpha\":{},\"depth\":{},\"stencil\":{},\"premultipliedAlpha\":{},\"preserveDrawingBuffer\":{},\"antialias\":false}},\"frames\":[[",
            c.width, c.height, c.version, c.alpha, c.depth, c.stencil, c.premultiplied, c.preserve
        ),
        data: Vec::new(),
        names: HashMap::new(),
        program: 0,
    };
    while let Some(record) = trace.next_record()? {
        match record {
            Record::Batch { commands, payload } => {
                for command in Batch::new(commands, Some(&payload))? {
                    let command = command?;
                    if command.deferrable() {
                        out.command(&mut context, &command)?;
                        continue;
                    }
                    // Linked here first: its names are asked for.
                    let link = matches!(command, Command::LinkProgram(_));
                    if !link && created(&command).is_none() {
                        out.command(&mut context, &command)?;
                    }
                    let reply = command.clone().execute(&mut context, c.alpha);
                    // Objects go by the numbers they had.
                    if let (Some(kind), Ok(Reply::Number(id))) = (created(&command), &reply) {
                        let shader = if let Command::CreateShader(kind) = command { kind } else { 0 };
                        out.call("make", &[text(kind), id.to_string(), shader.to_string()]);
                    }
                    if link {
                        out.command(&mut context, &command)?;
                    }
                }
            }
            Record::Resize { width, height } => {
                out.call("resize", &[width.to_string(), height.to_string()]);
                context.resize(width, height)?;
            }
            Record::Present => out.json.push_str("],["),
        }
    }
    out.json.push_str("]]}");
    std::fs::create_dir_all(dir)?;
    std::fs::write(dir.join("index.html"), PAGE)?;
    std::fs::write(dir.join("calls.json"), &out.json)?;
    std::fs::write(dir.join("data.bin"), &out.data)?;
    println!("{} bytes of calls, {} of data", out.json.len(), out.data.len());
    Ok(())
}
