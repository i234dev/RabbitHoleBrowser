use super::*;
use crate::command::Reply;
use crate::gl;
use crate::wire::tests::Rng;
use crate::wire::EXTERNAL_BYTES;

/// A context driven command by command while it is recorded.
struct Live<'a> {
    context: Context,
    recorder: Recorder<&'a mut Vec<u8>>,
    create: Create,
    pictures: Vec<Vec<u8>>,
}

impl<'a> Live<'a> {
    fn new(file: &'a mut Vec<u8>, version: u8, preserve: bool) -> Self {
        let create = Create { width: 32, height: 24, version, alpha: true, depth: true, stencil: true, premultiplied: true, preserve };
        Self { context: create.context().unwrap(), recorder: Recorder::new(file, &create), create, pictures: Vec::new() }
    }
    fn run(&mut self, command: Command) -> std::result::Result<Reply, u32> {
        self.recorder.command(&command);
        command.execute(&mut self.context, self.create.alpha)
    }
    fn id(&mut self, command: Command) -> u32 {
        match self.run(command) {
            Ok(Reply::Number(n)) => n as u32,
            other => panic!("{other:?}"),
        }
    }
    fn ok(&mut self, command: Command) {
        let text = format!("{:.120}", format!("{command:?}"));
        assert!(self.run(command).is_ok(), "{text}");
    }
    fn present(&mut self) {
        self.recorder.present();
        self.pictures.push(self.context.framebuffer_rgba().to_vec());
        if !self.create.preserve {
            self.context.present_drawing_buffer();
        }
    }
    fn resize(&mut self, width: u32, height: u32) {
        self.recorder.resize(width, height);
        self.context.resize(width, height).unwrap();
    }
    fn program(&mut self, vertex: &str, fragment: &str) -> u32 {
        let program = self.id(Command::CreateProgram);
        for (kind, source) in [(gl::VERTEX_SHADER, vertex), (gl::FRAGMENT_SHADER, fragment)] {
            let shader = self.id(Command::CreateShader(kind));
            self.ok(Command::ShaderSource(shader, source.into()));
            self.ok(Command::CompileShader(shader));
            self.ok(Command::AttachShader(program, shader));
        }
        self.ok(Command::LinkProgram(program));
        assert!(matches!(self.run(Command::ProgramStatus(program)), Ok(Reply::Bool(true))));
        self.ok(Command::UseProgram(program));
        program
    }
    fn quad(&mut self) {
        let buffer = self.id(Command::CreateBuffer);
        self.ok(Command::BindBuffer(gl::ARRAY_BUFFER, buffer));
        let corners = [-1f32, -1., 1., -1., -1., 1., -1., 1., 1., -1., 1., 1.];
        self.ok(Command::BufferData(gl::ARRAY_BUFFER, corners.iter().flat_map(|v| v.to_le_bytes()).collect()));
        self.ok(Command::AttribPointer(0, 2, gl::FLOAT, false, 0, 0));
        self.ok(Command::EnableAttrib(0, true));
    }
    /// A texture of `side` squared random texels, sampled without filtering.
    fn texture(&mut self, side: u32, rng: &mut Rng) -> u32 {
        let texture = self.id(Command::CreateTexture);
        self.ok(Command::BindTexture(gl::TEXTURE_2D, texture));
        let data = (0..side * side * 4).map(|_| rng.next() as u8).collect();
        self.ok(Command::TexImage(gl::TEXTURE_2D, 0, gl::RGBA, side, side, 0, gl::RGBA, gl::UNSIGNED_BYTE, Some(data)));
        for name in [gl::TEXTURE_MIN_FILTER, gl::TEXTURE_MAG_FILTER] {
            self.ok(Command::TexParameter(gl::TEXTURE_2D, name, gl::NEAREST as i32));
        }
        texture
    }
    /// Noise between the steps: nothing here may change what follows.
    fn disturb(&mut self, program: u32) {
        assert!(self.run(Command::BindTexture(0, 0)).is_err());
        assert!(self.run(Command::UseProgram(9999)).is_err());
        let failed = self.id(Command::CreateProgram);
        let _ = self.run(Command::LinkProgram(failed));
        let _ = self.run(Command::UniformLocation(program, "nothing".into()));
        let _ = self.run(Command::ProgramLog(failed));
        let _ = self.run(Command::ReadPixels(0, 0, 2, 2));
    }
    fn location(&mut self, program: u32, name: &str) -> i32 {
        match self.run(Command::UniformLocation(program, name.into())) {
            Ok(Reply::Number(n)) if n >= 0.0 => n as i32,
            other => panic!("{name}: {other:?}"),
        }
    }
}

const UNIFORM_BUFFER: u32 = 0x8A11;
const VERTEX: &str = "attribute vec2 p;uniform float size;varying vec2 uv;void main(){uv=p*0.5+0.5;gl_Position=vec4(p*size,0.0,1.0);}";
const TEXTURED: &str = "precision mediump float;uniform sampler2D image;uniform vec4 tint;varying vec2 uv;void main(){gl_FragColor=texture2D(image,uv)*tint;}";

fn textured(live: &mut Live, rng: &mut Rng) {
    // Large enough for its texels to travel in the payload area.
    let side = 160;
    assert!(side * side * 4 >= EXTERNAL_BYTES as u32);
    let program = live.program(VERTEX, TEXTURED);
    live.quad();
    live.texture(side, rng);
    let (size, tint) = (live.location(program, "size"), live.location(program, "tint"));
    for frame in 0..3 {
        live.ok(Command::ClearColor([0.1 * frame as f32, 0.2, 0.3, 1.0]));
        live.ok(Command::Clear(gl::COLOR_BUFFER_BIT));
        live.ok(Command::Uniform(size, 1, vec![0.5 + 0.2 * frame as f32]));
        live.ok(Command::Uniform(tint, 4, vec![1.0, 0.8, 0.6, 1.0]));
        live.disturb(program);
        live.ok(Command::DrawArrays(gl::TRIANGLES, 0, 6));
        live.present();
    }
}

fn framebuffer(live: &mut Live, rng: &mut Rng) {
    let program = live.program(VERTEX, TEXTURED);
    live.quad();
    let image = live.texture(4, rng);
    let target = live.texture(16, rng);
    let fbo = live.id(Command::CreateFramebuffer);
    let (size, tint) = (live.location(program, "size"), live.location(program, "tint"));
    live.ok(Command::Uniform(tint, 4, vec![1.0; 4]));
    for frame in 0..2 {
        live.ok(Command::BindFramebuffer(gl::FRAMEBUFFER, fbo));
        live.ok(Command::FramebufferTexture(gl::FRAMEBUFFER, gl::COLOR_ATTACHMENT0, gl::TEXTURE_2D, target, 0));
        live.ok(Command::Viewport(0, 0, 16, 16));
        live.ok(Command::BindTexture(gl::TEXTURE_2D, image));
        live.ok(Command::Uniform(size, 1, vec![0.5 + 0.25 * frame as f32]));
        live.ok(Command::DrawArrays(gl::TRIANGLES, 0, 6));
        live.ok(Command::BindFramebuffer(gl::FRAMEBUFFER, 0));
        live.ok(Command::Viewport(0, 0, 32, 24));
        live.ok(Command::BindTexture(gl::TEXTURE_2D, target));
        live.ok(Command::EnableBlend(true));
        live.ok(Command::BlendFunc(gl::SRC_ALPHA, gl::ONE_MINUS_SRC_ALPHA, gl::ONE, gl::ZERO));
        live.ok(Command::DrawArrays(gl::TRIANGLES, 0, 6));
        live.disturb(program);
        live.present();
        live.resize(24, 32);
    }
}

/// WebGL 2: a vertex array, a uniform block, instances, depth and scissor.
fn instanced(live: &mut Live, _: &mut Rng) {
    let vertex = "#version 300 es\nin vec2 p;layout(std140) uniform B{vec4 shift;};out vec3 c;void main(){float i=float(gl_InstanceID);c=vec3(i/3.0,0.5,1.0-i/3.0);gl_Position=vec4(p*0.3+shift.xy+vec2(i*0.4-0.6,i*0.2-0.3),0.5-i*0.1,1.0);}";
    let fragment = "#version 300 es\nprecision mediump float;in vec3 c;out vec4 o;void main(){o=vec4(c,1.0);}";
    let program = live.program(vertex, fragment);
    let array = live.id(Command::CreateVertexArray);
    live.ok(Command::BindVertexArray(array));
    live.quad();
    let block = live.id(Command::CreateBuffer);
    live.ok(Command::BindBuffer(UNIFORM_BUFFER, block));
    live.ok(Command::BufferData(UNIFORM_BUFFER, [0.1f32, 0.1, 0.0, 0.0].iter().flat_map(|v| v.to_le_bytes()).collect()));
    live.ok(Command::BindBufferRange(UNIFORM_BUFFER, 0, block, 0.0, 16.0));
    live.ok(Command::UniformBlockBinding(program, 0, 0));
    live.ok(Command::EnableDepth(true));
    live.ok(Command::EnableScissor(true));
    live.ok(Command::Scissor(2, 2, 26, 18));
    live.ok(Command::Clear(gl::COLOR_BUFFER_BIT | gl::DEPTH_BUFFER_BIT));
    live.ok(Command::DrawArraysInstanced(gl::TRIANGLES, 0, 6, 4));
    live.disturb(program);
    live.present();
    // Without a clear: a preserved buffer keeps the frame above.
    live.ok(Command::BufferSubData(UNIFORM_BUFFER, 0, (-0.2f32).to_le_bytes().to_vec()));
    live.ok(Command::DrawArraysInstanced(gl::TRIANGLES, 0, 6, 2));
    live.present();
}

type Sequence = fn(&mut Live, &mut Rng);
const SEQUENCES: [(Sequence, u8); 3] = [(textured, 1), (framebuffer, 1), (instanced, 2)];

fn replayed(file: &[u8]) -> (Vec<Vec<u8>>, std::result::Result<(), TraceError>) {
    let trace = Trace::parse(file).unwrap();
    let mut context = trace.create.context().unwrap();
    let mut pictures = Vec::new();
    let result = trace.replay(&mut context, |c| pictures.push(c.framebuffer_rgba().to_vec()));
    (pictures, result)
}

#[test]
fn replay_equals_direct_execution() {
    for (number, (sequence, version)) in SEQUENCES.into_iter().enumerate() {
        for preserve in [false, true] {
            let mut file = Vec::new();
            let mut live = Live::new(&mut file, version, preserve);
            sequence(&mut live, &mut Rng(77));
            let pictures = std::mem::take(&mut live.pictures);
            drop(live);
            let (again, result) = replayed(&file);
            assert_eq!(result, Ok(()));
            assert_eq!(again.len(), pictures.len());
            assert!(again == pictures, "sequence {number}, preserve {preserve}");
            assert!(pictures.windows(2).any(|w| w[0] != w[1]), "sequence {number} draws nothing that changes");
        }
    }
}

#[test]
fn a_full_trace_stays_a_prefix() {
    let create = Create { width: 4, height: 4, version: 1, alpha: true, depth: true, stencil: false, premultiplied: true, preserve: true };
    let mut file = Vec::new();
    let limit = 1000;
    let mut recorder = Recorder::with_limit(&mut file, &create, limit);
    for i in 0..100 {
        recorder.command(&Command::ClearColor([i as f32 / 100.0, 0.0, 0.0, 1.0]));
        recorder.command(&Command::Clear(gl::COLOR_BUFFER_BIT));
        // Not recorded.
        recorder.command(&Command::Width);
        recorder.present();
    }
    drop(recorder);
    assert!(file.len() as u64 <= limit);
    let (pictures, result) = replayed(&file);
    assert_eq!(result, Ok(()));
    assert!(pictures.len() > 3 && pictures.len() < 100);
    for (i, picture) in pictures.iter().enumerate() {
        assert_eq!(picture[0], (i as f32 / 100.0 * 255.0).round() as u8);
    }
}

#[test]
fn damaged_traces_are_errors_not_panics() {
    let mut file = Vec::new();
    let mut live = Live::new(&mut file, 2, false);
    instanced(&mut live, &mut Rng(1));
    drop(live);
    let run = |bytes: &[u8]| {
        let Ok(trace) = Trace::parse(bytes) else { return };
        // A damaged size must not decide how long this takes.
        if u64::from(trace.create.width) * u64::from(trace.create.height) > 1 << 12 {
            return;
        }
        let Ok(mut context) = trace.create.context() else { return };
        let _ = trace.replay(&mut context, |_| {});
    };
    for end in 0..file.len() {
        run(&file[..end]);
    }
    let start = file.iter().position(|&b| b == b'\n').unwrap() + 1;
    let mut rng = Rng(0x7ace);
    for _ in 0..1500 {
        let mut bad = file.clone();
        let at = start + rng.below(bad.len() - start);
        bad[at] ^= 1 << rng.below(8);
        run(&bad);
    }
}
