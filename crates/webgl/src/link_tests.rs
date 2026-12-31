//! Client and service over a connection in one process, the service drawing
//! with a software context: the same pictures as direct execution, and nothing
//! a peer says or stops saying does more than lose contexts.
use crate::client::{Client, CreateError, Remote};
use crate::command::{Command, Reply};
use crate::device::Lost;
use crate::gl;
use crate::device::{Device, DeviceResult, DrawCall, Image, Pixels};
use crate::loopback::memory;
use crate::messages::{Block, Outcome, Received, ToClient, ToService, Transport, TransportError, MAX_UPLOAD_BYTES};
use crate::service::{run, run_with_clock, spawn, Budgets, End, TimerWatchdog, Watchdog};
use crate::trace::Create;
use crate::wire::tests::{any_of_each, Rng};
use crate::wire::BatchWriter;
use crate::Context;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

// ---------------------------------------------------------------- connections

type Message = (Vec<u8>, Option<Arc<dyn Block>>);

/// One end of a pair of bounded queues.
struct Queue {
    out: Option<SyncSender<Message>>,
    into: Option<Receiver<Message>>,
}

fn queues() -> (Queue, Queue) {
    let (a, from_a) = std::sync::mpsc::sync_channel(2);
    let (b, from_b) = std::sync::mpsc::sync_channel(2);
    (Queue { out: Some(a), into: Some(from_b) }, Queue { out: Some(b), into: Some(from_a) })
}

impl Transport for Queue {
    fn send(&mut self, message: &[u8], block: Option<&Arc<dyn Block>>, deadline: Instant) -> Result<(), TransportError> {
        let out = self.out.as_ref().ok_or(TransportError::Closed)?;
        let mut item = (message.to_vec(), block.cloned());
        loop {
            match out.try_send(item) {
                Ok(()) => return Ok(()),
                Err(TrySendError::Disconnected(_)) => return Err(TransportError::Closed),
                Err(TrySendError::Full(back)) => item = back,
            }
            if Instant::now() >= deadline {
                return Err(TransportError::Timeout);
            }
            std::thread::sleep(Duration::from_micros(50));
        }
    }
    fn receive(&mut self, limit: usize, deadline: Option<Instant>) -> Result<Received, TransportError> {
        let into = self.into.as_ref().ok_or(TransportError::Closed)?;
        let item = match deadline {
            None => into.recv().map_err(|_| TransportError::Closed)?,
            Some(at) => into.recv_timeout(at.saturating_duration_since(Instant::now())).map_err(|e| match e {
                RecvTimeoutError::Timeout => TransportError::Timeout,
                RecvTimeoutError::Disconnected => TransportError::Closed,
            })?,
        };
        if item.0.len() > limit {
            return Err(TransportError::Malformed);
        }
        Ok(Received { bytes: item.0, block: item.1 })
    }
    fn create_block(&mut self, len: usize) -> Option<Arc<dyn Block>> {
        memory(len)
    }
    fn shut_down(&mut self) {
        self.out = None;
        self.into = None;
    }
}

fn software(create: &Create) -> Option<Context> {
    create.context().ok()
}

fn serve(mut transport: impl Transport + 'static, budgets: Arc<Budgets>) -> JoinHandle<End> {
    std::thread::spawn(move || run(&mut transport, &mut software, &budgets, &()))
}

fn connect(budgets: &Arc<Budgets>) -> (Arc<Client>, JoinHandle<End>) {
    let (client, service) = queues();
    let thread = serve(service, budgets.clone());
    (Client::new(Box::new(client)), thread)
}

fn attributes(width: u32, height: u32, version: u8) -> Create {
    Create { width, height, version, alpha: true, depth: true, stencil: false, premultiplied: true, preserve: false }
}

// ------------------------------------------------------------- the same pictures

const VERTEX: &str = "attribute vec2 p;uniform vec2 o;varying vec2 t;void main(){t=p*0.5+0.5;gl_Position=vec4(p*0.7+o,0.0,1.0);}";
const FRAGMENT: &str =
    "precision mediump float;uniform vec4 c;uniform sampler2D s;varying vec2 t;void main(){gl_FragColor=mix(texture2D(s,t),c,0.5);}";

/// A context directly in software and the same through client and service.
struct Both {
    direct: Context,
    remote: Context,
    line: Remote,
    create: Create,
    frames: usize,
}

impl Both {
    fn new(client: &Arc<Client>, create: Create) -> Self {
        let direct = create.context().unwrap();
        let (remote, line) = client.create(&create).unwrap();
        Self { direct, remote, line, create, frames: 0 }
    }
    fn run(&mut self, command: Command) -> Result<Reply, u32> {
        let text: String = format!("{command:?}").chars().take(200).collect();
        let want = command.clone().execute(&mut self.direct, self.create.alpha);
        let got = self.line.execute(&mut self.remote, command);
        assert_eq!(format!("{got:?}"), format!("{want:?}"), "{text}");
        assert_eq!(self.line.lost(), None, "{text}");
        got
    }
    fn id(&mut self, command: Command) -> u32 {
        match self.run(command) {
            Ok(Reply::Number(n)) => n as u32,
            other => panic!("{other:?}"),
        }
    }
    /// Ends a frame and compares the pictures; `seen`: asked for with the present.
    fn frame(&mut self, seen: bool) -> Vec<u8> {
        let want = self.direct.picture().unwrap();
        let got = self.line.present(&mut self.remote, seen).unwrap();
        // A canvas nobody saw is asked for later, and still has its frame.
        let got = got.unwrap_or_else(|| self.remote.picture().unwrap());
        assert_eq!(got.len(), want.len());
        assert!(got == want, "frame {} differs", self.frames);
        if !self.create.preserve {
            self.direct.present_drawing_buffer();
        }
        self.frames += 1;
        want
    }
}

fn floats(values: &[f32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// A page that draws textured triangles; `random` adds arbitrary commands,
/// most of which fail on both sides alike.
fn scene(client: &Arc<Client>, seed: u64, frames: usize, random: bool, create: Create) -> u64 {
    let mut rng = Rng(seed | 1);
    let mut b = Both::new(client, create);
    let program = {
        let vs = b.id(Command::CreateShader(gl::VERTEX_SHADER));
        let fs = b.id(Command::CreateShader(gl::FRAGMENT_SHADER));
        let program = b.id(Command::CreateProgram);
        for (shader, source) in [(vs, VERTEX), (fs, FRAGMENT)] {
            b.run(Command::ShaderSource(shader, source.into())).unwrap();
            b.run(Command::CompileShader(shader)).unwrap();
            b.run(Command::AttachShader(program, shader)).unwrap();
        }
        b.run(Command::BindAttrib(program, 0, "p".into())).unwrap();
        b.run(Command::LinkProgram(program)).unwrap();
        b.run(Command::UseProgram(program)).unwrap();
        program
    };
    let location = |b: &mut Both, name: &str| b.id(Command::UniformLocation(program, name.into())) as i32;
    let (offset, color) = (location(&mut b, "o"), location(&mut b, "c"));
    let buffer = b.id(Command::CreateBuffer);
    b.run(Command::BindBuffer(gl::ARRAY_BUFFER, buffer)).unwrap();
    b.run(Command::BufferData(gl::ARRAY_BUFFER, floats(&[-1., -1., 1., -1., 0., 1., 1., 1.]))).unwrap();
    b.run(Command::EnableAttrib(0, true)).unwrap();
    b.run(Command::AttribPointer(0, 2, gl::FLOAT, false, 0, 0)).unwrap();
    let elements = b.id(Command::CreateBuffer);
    b.run(Command::BindBuffer(gl::ELEMENT_ARRAY_BUFFER, elements)).unwrap();
    b.run(Command::BufferData(gl::ELEMENT_ARRAY_BUFFER, vec![0, 1, 2, 1, 3, 2])).unwrap();
    let texture = b.id(Command::CreateTexture);
    b.run(Command::BindTexture(gl::TEXTURE_2D, texture)).unwrap();
    // Large enough to travel in the payload area.
    let texels: Vec<u8> = (0..128 * 128 * 4).map(|_| rng.next() as u8).collect();
    b.run(Command::TexImage(gl::TEXTURE_2D, 0, gl::RGBA, 128, 128, 0, gl::RGBA, gl::UNSIGNED_BYTE, Some(texels))).unwrap();
    for name in [gl::TEXTURE_MIN_FILTER, gl::TEXTURE_MAG_FILTER] {
        b.run(Command::TexParameter(gl::TEXTURE_2D, name, gl::NEAREST as i32)).unwrap();
    }
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for frame in 0..frames {
        let unit = |rng: &mut Rng| rng.below(256) as f32 / 255.;
        let (w, h) = (b.create.width as usize, b.create.height as usize);
        let _ = b.run(Command::ClearColor([unit(&mut rng), unit(&mut rng), unit(&mut rng), 1.]));
        // Some frames draw over what was there.
        if frame % 5 != 3 {
            let _ = b.run(Command::Clear(gl::COLOR_BUFFER_BIT | gl::DEPTH_BUFFER_BIT));
        }
        for _ in 0..1 + rng.below(4) {
            let _ = b.run(Command::Uniform(offset, 2, vec![unit(&mut rng) - 0.5, unit(&mut rng) - 0.5]));
            let _ = b.run(Command::Uniform(color, 4, vec![unit(&mut rng), unit(&mut rng), unit(&mut rng), unit(&mut rng)]));
            let _ = b.run(Command::EnableBlend(rng.below(2) == 0));
            let _ = b.run(Command::BlendFunc(gl::SRC_ALPHA, gl::ONE_MINUS_SRC_ALPHA, gl::ONE, gl::ZERO));
            let _ = b.run(Command::EnableScissor(rng.below(4) == 0));
            let _ = b.run(Command::Scissor(rng.below(w) as i32, rng.below(h) as i32, rng.below(w) as u32, rng.below(h) as u32));
            if rng.below(2) == 0 {
                let drawn = b.run(Command::DrawArrays(gl::TRIANGLE_STRIP, 0, 4));
                assert!(random || drawn.is_ok(), "{drawn:?}");
            } else {
                let _ = b.run(Command::DrawElements(gl::TRIANGLES, 6, gl::UNSIGNED_BYTE, 0));
            }
        }
        if rng.below(3) == 0 {
            let patch: Vec<u8> = (0..16 * 16 * 4).map(|_| rng.next() as u8).collect();
            let _ = b.run(Command::TexSubImage(gl::TEXTURE_2D, 0, 8, 8, 16, 16, gl::RGBA, gl::UNSIGNED_BYTE, patch));
        }
        if random {
            for command in any_of_each(&mut rng) {
                let _ = b.run(command);
            }
            // What the page's own commands need again.
            let _ = b.run(Command::BindFramebuffer(gl::FRAMEBUFFER, 0));
        }
        if frame % 4 == 1 {
            let _ = b.run(Command::ReadPixels(-2, -2, b.create.width + 4, 8));
        }
        let picture = b.frame(frame % 3 != 2);
        if frame % 7 == 6 {
            // After the present the page reads a cleared buffer on both sides.
            let _ = b.run(Command::ReadPixels(0, 0, 4, 4));
        }
        if frame % 9 == 8 {
            let (w, h) = (16 + rng.below(32) as u32, 16 + rng.below(32) as u32);
            b.direct.resize(w, h).unwrap();
            b.line.resize(&mut b.remote, w, h).unwrap();
            b.create.width = w;
            b.create.height = h;
        }
        for byte in picture {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
        }
    }
    hash
}

#[test]
fn the_same_pictures_through_the_service() {
    let budgets = Arc::new(Budgets::default());
    let (client, service) = connect(&budgets);
    for version in [1, 2] {
        for (alpha, preserve) in [(true, false), (false, true)] {
            let create = Create { alpha, preserve, ..attributes(48, 32, version) };
            scene(&client, 7 + u64::from(version), 40, false, create);
        }
    }
    client.shut_down();
    assert_eq!(service.join().unwrap(), End::Closed);
    assert_eq!(budgets.live(), 0);
}

#[test]
fn arbitrary_commands_fail_alike_on_both_sides() {
    let (client, _service) = connect(&Arc::new(Budgets::default()));
    for seed in 0..12u64 {
        scene(&client, seed * 0x9e37_79b9 + 1, 12, true, attributes(24, 24, 1 + (seed % 2) as u8));
    }
}

#[cfg(unix)]
#[test]
fn the_same_over_a_unix_socket() {
    let (client, service) = crate::loopback::pair().unwrap();
    let thread = serve(service, Arc::new(Budgets::default()));
    let client = Client::new(Box::new(client));
    scene(&client, 3, 24, false, attributes(64, 64, 2));
    client.shut_down();
    assert_eq!(thread.join().unwrap(), End::Closed);
}

#[test]
fn several_threads_share_one_connection() {
    let budgets = Arc::new(Budgets::default());
    let (client, _service) = connect(&budgets);
    let threads: Vec<_> = (0..4)
        .map(|i| {
            let client = client.clone();
            std::thread::spawn(move || scene(&client, 100 + i, 30, false, attributes(32, 32, 1 + (i % 2) as u8)))
        })
        .collect();
    let together: Vec<u64> = threads.into_iter().map(|t| t.join().unwrap()).collect();
    for (i, hash) in together.into_iter().enumerate() {
        let i = i as u64;
        assert_eq!(scene(&client, 100 + i, 30, false, attributes(32, 32, 1 + (i % 2) as u8)), hash);
    }
}

#[test]
fn budgets_refuse_and_lose() {
    let budgets = Arc::new(Budgets::new(4, 6, 1 << 20));
    let (first, _a) = connect(&budgets);
    let (second, _b) = connect(&budgets);
    let create = attributes(8, 8, 1);
    let mut held: Vec<_> = (0..4).map(|_| first.create(&create).unwrap()).collect();
    assert_eq!(first.create(&create).err(), Some(CreateError::Refused), "per connection");
    held.push(second.create(&create).unwrap());
    held.push(second.create(&create).unwrap());
    assert_eq!(second.create(&create).err(), Some(CreateError::Refused), "in all");
    // The close is on its way to the other connection's thread.
    held.remove(0);
    let waited = Instant::now();
    while budgets.live() == 6 && waited.elapsed() < Duration::from_secs(5) {
        std::thread::yield_now();
    }
    held.push(second.create(&create).unwrap());
    // Bytes: the upload that goes over loses that context only.
    let (context, line) = &mut held[0];
    let Ok(Reply::Number(buffer)) = line.execute(context, Command::CreateBuffer) else { panic!() };
    line.execute(context, Command::BindBuffer(gl::ARRAY_BUFFER, buffer as u32)).unwrap();
    line.execute(context, Command::BufferData(gl::ARRAY_BUFFER, vec![0; 2 << 20])).unwrap();
    assert_eq!(context.picture().err(), Some(crate::Error::ContextLost));
    assert!(line.lost().is_some());
    assert_eq!(line.execute(context, Command::Clear(gl::COLOR_BUFFER_BIT)).err(), Some(gl::CONTEXT_LOST_WEBGL));
    let (context, _) = &mut held[1];
    assert!(context.picture().is_ok());
    drop(held);
    // Objects the context does not limit are counted too.
    let (mut context, line) = first.create(&create).unwrap();
    for _ in 0..(1 << 16) + 8 {
        let _ = line.execute(&mut context, Command::CreateSampler);
    }
    assert_eq!(context.picture().err(), Some(crate::Error::ContextLost));
    drop((context, line));
    // Too large for this path: refused before anything is done.
    let (mut context, line) = first.create(&create).unwrap();
    let huge = Command::BufferData(gl::ARRAY_BUFFER, vec![0; MAX_UPLOAD_BYTES + 1]);
    assert_eq!(line.execute(&mut context, huge).err(), Some(gl::OUT_OF_MEMORY));
    assert!(context.picture().is_ok());
}

// ---------------------------------------------------------------- a dead service

/// The service's end, which dies or stops answering after `left` messages.
struct Mortal {
    inner: Queue,
    left: usize,
    hang: bool,
    release: Arc<AtomicBool>,
}

impl Transport for Mortal {
    fn send(&mut self, message: &[u8], block: Option<&Arc<dyn Block>>, deadline: Instant) -> Result<(), TransportError> {
        self.inner.send(message, block, deadline)
    }
    fn receive(&mut self, limit: usize, deadline: Option<Instant>) -> Result<Received, TransportError> {
        if self.left == 0 {
            while self.hang && !self.release.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(1));
            }
            return Err(TransportError::Closed);
        }
        self.left -= 1;
        self.inner.receive(limit, deadline)
    }
    fn create_block(&mut self, len: usize) -> Option<Arc<dyn Block>> {
        self.inner.create_block(len)
    }
    fn shut_down(&mut self) {
        self.inner.shut_down();
    }
}

/// Draws until the context is lost.
fn draw_until_lost(client: &Arc<Client>) {
    let create = attributes(16, 16, 1);
    let Ok((mut context, line)) = client.create(&create) else { return };
    for frame in 0..10_000 {
        let _ = line.execute(&mut context, Command::ClearColor([0.5; 4]));
        let _ = line.execute(&mut context, Command::Clear(gl::COLOR_BUFFER_BIT));
        let _ = line.present(&mut context, frame % 2 == 0);
        if line.lost().is_some() {
            return;
        }
    }
    panic!("never lost");
}

#[test]
fn a_service_that_dies_or_hangs_is_noticed_in_time() {
    let mut rng = Rng(0x51ab);
    for round in 0..60 {
        let (client, service) = queues();
        let release = Arc::new(AtomicBool::new(false));
        let hang = round % 3 == 0;
        let mortal = Mortal { inner: service, left: rng.below(40), hang, release: release.clone() };
        let thread = serve(mortal, Arc::new(Budgets::default()));
        let client = Client::with_deadline(Box::new(client), Duration::from_millis(150));
        let started = Instant::now();
        draw_until_lost(&client);
        assert!(started.elapsed() < Duration::from_secs(3), "round {round}: {:?}", started.elapsed());
        assert!(client.is_dead());
        assert_eq!(client.create(&attributes(4, 4, 1)).err().map(|e| matches!(e, CreateError::Lost(_))), Some(true));
        release.store(true, Ordering::SeqCst);
        thread.join().unwrap();
    }
}

// ------------------------------------------------------------------ hostile peers

/// What the client of `scene` says, message by message.
struct Tee {
    inner: Queue,
    said: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl Transport for Tee {
    fn send(&mut self, message: &[u8], block: Option<&Arc<dyn Block>>, deadline: Instant) -> Result<(), TransportError> {
        self.said.lock().unwrap().push(message.to_vec());
        self.inner.send(message, block, deadline)
    }
    fn receive(&mut self, limit: usize, deadline: Option<Instant>) -> Result<Received, TransportError> {
        self.inner.receive(limit, deadline)
    }
    fn create_block(&mut self, len: usize) -> Option<Arc<dyn Block>> {
        self.inner.create_block(len)
    }
    fn shut_down(&mut self) {
        self.inner.shut_down();
    }
}

/// A renderer that says `messages` and leaves.
struct Script {
    messages: VecDeque<Vec<u8>>,
    taken: usize,
}

impl Transport for Script {
    fn send(&mut self, _: &[u8], _: Option<&Arc<dyn Block>>, _: Instant) -> Result<(), TransportError> {
        Ok(())
    }
    fn receive(&mut self, _: usize, _: Option<Instant>) -> Result<Received, TransportError> {
        let bytes = self.messages.pop_front().ok_or(TransportError::Closed)?;
        self.taken += 1;
        Ok(Received { bytes, block: None })
    }
    fn create_block(&mut self, len: usize) -> Option<Arc<dyn Block>> {
        memory(len)
    }
    fn shut_down(&mut self) {}
}

fn mutate(rng: &mut Rng, message: &mut Vec<u8>) {
    for _ in 0..1 + rng.below(3) {
        if message.is_empty() {
            return;
        }
        let at = rng.below(message.len());
        match rng.below(6) {
            0 => message[at] ^= 1 << rng.below(8),
            1 => message[at] = rng.next() as u8,
            2 => message.truncate(at),
            3 => message.extend((0..1 + rng.below(8)).map(|_| rng.next() as u8)),
            // A number somewhere, often a small or an enormous one.
            _ => {
                let value = if rng.below(2) == 0 { rng.below(64) as u32 } else { u32::MAX - rng.below(64) as u32 };
                for (to, from) in message[at..].iter_mut().zip(value.to_le_bytes()) {
                    *to = from;
                }
            }
        }
    }
}

/// Seeded; `RH_GLGPU_FUZZ` sets the number of messages (default 40,000).
#[test]
fn the_service_survives_mutated_and_reordered_messages() {
    let total: usize = std::env::var("RH_GLGPU_FUZZ").ok().and_then(|v| v.parse().ok()).unwrap_or(40_000);
    let said = Arc::new(Mutex::new(Vec::new()));
    {
        let (client, service) = queues();
        let thread = serve(service, Arc::new(Budgets::default()));
        let client = Client::new(Box::new(Tee { inner: client, said: said.clone() }));
        scene(&client, 11, 6, true, attributes(8, 8, 2));
        scene(&client, 12, 10, false, attributes(8, 8, 1));
        client.shut_down();
        thread.join().unwrap();
    }
    let said = said.lock().unwrap().clone();
    assert!(said.len() > 40, "{}", said.len());
    let mut rng = Rng(0xf022);
    // Large pictures and costly draws are not what is under test.
    let mut small = |create: &Create| {
        let create = Create { width: create.width.min(8), height: create.height.min(8), ..*create };
        create.context().ok()
    };
    let budgets = Arc::new(Budgets::new(4, 8, 8 << 20));
    let (mut taken, mut violations, mut rounds) = (0, 0, 0);
    while taken < total {
        let mut messages = said.clone();
        // A few changes a round, so that most of it gets deep.
        for _ in 0..1 + rng.below(6) {
            let at = rng.below(messages.len());
            match rng.below(8) {
                0 => {
                    messages.remove(at);
                }
                1 => messages.insert(at, messages[at].clone()),
                2 => {
                    let other = rng.below(messages.len());
                    messages.swap(at, other);
                }
                _ => mutate(&mut rng, &mut messages[at]),
            }
        }
        let mut script = Script { messages: messages.into(), taken: 0 };
        let end = run(&mut script, &mut small, &budgets, &());
        violations += usize::from(matches!(end, End::Violation(_)));
        taken += script.taken;
        rounds += 1;
        assert_eq!(budgets.live(), 0);
    }
    println!("{taken} messages in {rounds} connections, {violations} ended for violations");
    assert!(violations > 0);
}

/// Names no extension has, too long or too many, change nothing on either side.
#[test]
fn unknown_extension_names_are_harmless() {
    let (client, _service) = connect(&Arc::new(Budgets::default()));
    let mut b = Both::new(&client, attributes(8, 8, 1));
    b.run(Command::EnableExtension("x".repeat(300))).unwrap();
    for i in 0..200 {
        b.run(Command::EnableExtension(format!("NOT_ONE_{i}"))).unwrap();
    }
    b.run(Command::Clear(gl::COLOR_BUFFER_BIT)).unwrap();
    b.frame(true);
}

/// A hijacked renderer can encode any command: after a real page's first
/// batches, batches of arbitrary ones.
#[test]
fn the_service_survives_arbitrary_commands() {
    let said = Arc::new(Mutex::new(Vec::new()));
    {
        let (client, service) = queues();
        let thread = serve(service, Arc::new(Budgets::default()));
        let client = Client::new(Box::new(Tee { inner: client, said: said.clone() }));
        scene(&client, 21, 3, false, attributes(8, 8, 2));
        client.shut_down();
        thread.join().unwrap();
    }
    let said = said.lock().unwrap().clone();
    let rounds: u64 = std::env::var("RH_GLGPU_FUZZ").ok().and_then(|v| v.parse::<u64>().ok()).map_or(300, |n| n / 100);
    for round in 0..rounds {
        let mut rng = Rng(round.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let mut messages: VecDeque<Vec<u8>> = said.iter().take(2 + rng.below(6)).cloned().collect();
        let mut batch = BatchWriter::new();
        for _ in 0..4 {
            for command in any_of_each(&mut rng) {
                if command.changes_state() {
                    batch.push(&command).unwrap();
                }
            }
        }
        let (commands, payload) = batch.finish();
        messages.push_back(ToService::Batch { ctx: 1, outcome: 0, commands: &commands, payload: &payload }.encode());
        let mut script = Script { messages, taken: 0 };
        let mut factory = |create: &Create| create.context().ok();
        run(&mut script, &mut factory, &Arc::new(Budgets::new(4, 8, 8 << 20)), &());
    }
}

#[test]
fn what_breaks_the_protocol_ends_the_connection() {
    let create = ToService::Create { seq: 1, ctx: 1, create: attributes(4, 4, 1) }.encode();
    let mut batch = BatchWriter::new();
    batch.push(&Command::Width).unwrap();
    let (commands, payload) = batch.finish();
    let question = ToService::Batch { ctx: 1, outcome: 0, commands: &commands, payload: &payload }.encode();
    for (messages, what) in [
        (vec![vec![]], "empty"),
        (vec![vec![99]], "kind"),
        (vec![ToService::Picture { ctx: 1, seq: 1 }.encode()], "never made"),
        (vec![create.clone(), create.clone()], "id used again"),
        (vec![create.clone(), question], "question in a batch"),
        (vec![create.clone(), ToService::Release { ctx: 1, slot: 0 }.encode()], "free slot"),
        (vec![ToService::Close { ctx: 1 }.encode()], "close"),
    ] {
        let mut script = Script { messages: messages.into(), taken: 0 };
        let end = run(&mut script, &mut software, &Arc::new(Budgets::default()), &());
        assert!(matches!(end, End::Violation(_)), "{what}: {end:?}");
    }
    // Holding both slots is the client breaking its own rules: the context goes.
    let picture = ToService::Picture { ctx: 1, seq: 2 }.encode();
    let mut script = Script { messages: vec![create, picture.clone(), picture.clone(), picture].into(), taken: 0 };
    assert_eq!(run(&mut script, &mut software, &Arc::new(Budgets::default()), &()), End::Closed);
}

/// The client's end, which hears a service that lies.
struct Liar {
    inner: Queue,
    rng: Rng,
    blocks: usize,
}

impl Transport for Liar {
    fn send(&mut self, message: &[u8], block: Option<&Arc<dyn Block>>, deadline: Instant) -> Result<(), TransportError> {
        self.inner.send(message, block, deadline)
    }
    fn receive(&mut self, limit: usize, deadline: Option<Instant>) -> Result<Received, TransportError> {
        let mut received = self.inner.receive(limit, deadline)?;
        if self.rng.below(6) == 0 {
            mutate(&mut self.rng, &mut received.bytes);
        }
        if received.block.is_some() && self.rng.below(4) == 0 {
            // No block, or one too small.
            received.block = if self.rng.below(2) == 0 { None } else { memory(self.rng.below(64)) };
            self.blocks += 1;
        }
        if self.rng.below(40) == 0 {
            let ctx = self.rng.below(5) as u32;
            received.bytes = ToClient::Lost { ctx, why: Lost::Reset }.encode();
        }
        Ok(received)
    }
    fn create_block(&mut self, len: usize) -> Option<Arc<dyn Block>> {
        self.inner.create_block(len)
    }
    fn shut_down(&mut self) {
        self.inner.shut_down();
    }
}

#[test]
fn the_client_survives_a_lying_service() {
    for seed in 0..400u64 {
        let (client, service) = queues();
        let thread = serve(service, Arc::new(Budgets::default()));
        let liar = Liar { inner: client, rng: Rng(seed * 0x9e37_79b9 + 1), blocks: 0 };
        let client = Client::with_deadline(Box::new(liar), Duration::from_millis(100));
        if let Ok((mut context, line)) = client.create(&attributes(8, 8, 1)) {
            for frame in 0..20 {
                let _ = line.execute(&mut context, Command::Clear(gl::COLOR_BUFFER_BIT));
                let _ = line.execute(&mut context, Command::ReadPixels(0, 0, 4, 4));
                let _ = line.execute(&mut context, Command::SamplesPassed);
                if let Ok(Some(picture)) = line.present(&mut context, frame % 2 == 0) {
                    assert_eq!(picture.len(), 8 * 8 * 4);
                }
            }
        }
        client.shut_down();
        thread.join().unwrap();
    }
}

#[derive(Default)]
struct Record {
    begun: AtomicUsize,
    moved: AtomicUsize,
    ended: AtomicUsize,
}
impl Watchdog for Record {
    fn begin(&self) {
        self.begun.fetch_add(1, Ordering::SeqCst);
    }
    fn progress(&self) {
        self.moved.fetch_add(1, Ordering::SeqCst);
    }
    fn end(&self) {
        self.ended.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn every_job_is_watched() {
    let (client, mut service) = queues();
    let record = Arc::new(Record::default());
    let watched = record.clone();
    let thread = std::thread::spawn(move || run(&mut service, &mut software, &Arc::new(Budgets::default()), &*watched));
    let client = Client::new(Box::new(client));
    scene(&client, 5, 4, false, attributes(8, 8, 1));
    client.shut_down();
    thread.join().unwrap();
    let begun = record.begun.load(Ordering::SeqCst);
    assert!(begun > 4);
    assert_eq!(begun, record.ended.load(Ordering::SeqCst));
    assert!(record.moved.load(Ordering::SeqCst) > 20);
}

#[test]
fn a_shared_watchdog_sees_the_one_that_hangs() {
    let fired = Arc::new(AtomicUsize::new(0));
    let count = fired.clone();
    let watchdog = TimerWatchdog::new(Duration::from_millis(200), move || {
        count.fetch_add(1, Ordering::SeqCst);
    });
    let watchdog = Arc::new(watchdog.unwrap());
    // One hangs while another begins, moves on and ends all the time.
    watchdog.begin();
    let other = watchdog.clone();
    std::thread::spawn(move || {
        for _ in 0..60 {
            other.begin();
            std::thread::sleep(Duration::from_millis(10));
            other.progress();
            other.end();
        }
    })
    .join()
    .unwrap();
    assert_eq!(fired.load(Ordering::SeqCst), 1);
}

#[test]
fn the_watchdog_fires_only_without_progress() {
    let fired = Arc::new(AtomicUsize::new(0));
    let count = fired.clone();
    let watchdog = TimerWatchdog::new(Duration::from_millis(200), move || {
        count.fetch_add(1, Ordering::SeqCst);
    })
    .unwrap();
    watchdog.begin();
    for _ in 0..30 {
        std::thread::sleep(Duration::from_millis(10));
        watchdog.progress();
    }
    watchdog.end();
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(fired.load(Ordering::SeqCst), 0);
    watchdog.begin();
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(fired.load(Ordering::SeqCst), 1);
}

// ------------------------------------------------------- what a review asked for

/// What a [`Counting`] device and its watchdog saw.
#[derive(Default)]
struct Calls {
    /// What each draw takes.
    slow: Duration,
    sweeps: AtomicUsize,
    pictures: AtomicUsize,
    finishes: AtomicUsize,
    flushes: AtomicUsize,
    /// Jobs open now.
    jobs: AtomicUsize,
    dropped: AtomicUsize,
    dropped_outside_a_job: AtomicUsize,
}

impl Watchdog for Calls {
    fn begin(&self) {
        self.jobs.fetch_add(1, Ordering::SeqCst);
    }
    fn progress(&self) {}
    fn end(&self) {
        self.jobs.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A device that does nothing, for what the service does around one.
struct Counting(Arc<Calls>);

impl std::fmt::Debug for Counting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Counting")
    }
}
impl Drop for Counting {
    fn drop(&mut self) {
        self.0.dropped.fetch_add(1, Ordering::SeqCst);
        if self.0.jobs.load(Ordering::SeqCst) == 0 {
            self.0.dropped_outside_a_job.fetch_add(1, Ordering::SeqCst);
        }
    }
}
impl Device for Counting {
    fn flush(&mut self) -> DeviceResult {
        self.0.flushes.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn drawing_buffer(&mut self, _: &Context) -> DeviceResult {
        Ok(())
    }
    fn tex_level(&mut self, _: &Context, _: Image, _: Option<Pixels>) -> DeviceResult {
        Ok(())
    }
    fn tex_storage(&mut self, _: &Context, _: u32) -> DeviceResult {
        Ok(())
    }
    fn tex_region(&mut self, _: &Context, _: Image, _: [u32; 3], _: [u32; 3], _: Pixels) -> DeviceResult {
        Ok(())
    }
    fn tex_copy(&mut self, _: &Context, _: Image, _: [u32; 3], _: [i32; 4]) -> DeviceResult {
        Ok(())
    }
    fn mipmap(&mut self, _: &Context, _: u32) -> DeviceResult {
        Ok(())
    }
    fn renderbuffer(&mut self, _: &Context, _: u32) -> DeviceResult {
        Ok(())
    }
    fn buffer(&mut self, _: &Context, _: u32, _: std::ops::Range<usize>, _: bool) -> DeviceResult {
        Ok(())
    }
    fn clear(&mut self, _: &Context, _: u32) -> DeviceResult {
        Ok(())
    }
    fn clear_color(&mut self, _: &Context, _: usize, _: [f64; 4], _: u8) -> DeviceResult {
        Ok(())
    }
    fn draw(&mut self, _: &Context, _: &DrawCall) -> DeviceResult {
        std::thread::sleep(self.0.slow);
        Ok(())
    }
    fn blit(&mut self, _: &Context, _: [i32; 4], _: [i32; 4], _: u32, _: u32) -> DeviceResult {
        Ok(())
    }
    fn read(&mut self, _: &Context, rect: [i32; 4], wide: bool) -> DeviceResult<Vec<u8>> {
        Ok(vec![0; rect[2] as usize * rect[3] as usize * if wide { 16 } else { 4 }])
    }
    fn picture(&mut self, context: &Context) -> DeviceResult<Vec<u8>> {
        self.0.pictures.fetch_add(1, Ordering::SeqCst);
        let (w, h) = context.dimensions();
        Ok(vec![0; w as usize * h as usize * 4])
    }
    fn feedback(&mut self, _: &Context, _: u32, range: std::ops::Range<usize>) -> DeviceResult<Vec<u8>> {
        Ok(vec![0; range.len()])
    }
    fn samples_passed(&mut self) -> DeviceResult<u64> {
        Ok(0)
    }
    fn release(&mut self, _: crate::device::Resource) -> DeviceResult {
        Ok(())
    }
    fn finish(&mut self) -> DeviceResult {
        self.0.finishes.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn sweep(&mut self, _: &Context) {
        self.0.sweeps.fetch_add(1, Ordering::SeqCst);
    }
}

/// A renderer's script whose answers are kept, and a clock it can move.
struct Recorded {
    script: Script,
    heard: Vec<Vec<u8>>,
}
impl Transport for Recorded {
    fn send(&mut self, message: &[u8], _: Option<&Arc<dyn Block>>, _: Instant) -> Result<(), TransportError> {
        self.heard.push(message.to_vec());
        Ok(())
    }
    fn receive(&mut self, limit: usize, deadline: Option<Instant>) -> Result<Received, TransportError> {
        self.script.receive(limit, deadline)
    }
    fn create_block(&mut self, len: usize) -> Option<Arc<dyn Block>> {
        memory(len)
    }
    fn shut_down(&mut self) {}
}

fn create_message(create: Create) -> Vec<u8> {
    ToService::Create { seq: 1, ctx: 1, create }.encode()
}

/// The batch an honest client of `model` would send.
fn batch_message(model: &mut Context, commands: &[Command]) -> Vec<u8> {
    let mut writer = BatchWriter::new();
    let mut outcome = Outcome::default();
    for command in commands {
        writer.push(command).unwrap();
        outcome.add(&command.clone().execute(model, true));
    }
    let (commands, payload) = writer.finish();
    ToService::Batch { ctx: 1, outcome: outcome.value(), commands: &commands, payload: &payload }.encode()
}

fn present_message() -> Vec<u8> {
    ToService::Present { ctx: 1, seq: 0, want_picture: false }.encode()
}

/// Serves `messages` with counting devices; what was said back.
fn counted(calls: &Arc<Calls>, budgets: &Arc<Budgets>, messages: Vec<Vec<u8>>, step: Duration) -> (End, Vec<Vec<u8>>) {
    let mut transport = Recorded { script: Script { messages: messages.into(), taken: 0 }, heard: Vec::new() };
    let device = calls.clone();
    let mut factory = move |c: &Create| Context::new_remote(c.width, c.height, c.version == 2, Box::new(Counting(device.clone()))).ok();
    // Each look at the clock finds it `step` later.
    let started = Instant::now();
    let looks = AtomicUsize::new(0);
    let clock = Arc::new(move || started + step * looks.fetch_add(1, Ordering::SeqCst) as u32);
    let end = run_with_clock(&mut transport, &mut factory, budgets, &**calls, clock);
    (end, transport.heard)
}

fn losses(heard: &[Vec<u8>]) -> Vec<Lost> {
    heard
        .iter()
        .filter_map(|m| match ToClient::decode(m) {
            Some(ToClient::Lost { why, .. }) => Some(why),
            _ => None,
        })
        .collect()
}

#[test]
fn every_context_is_freed_inside_a_job() {
    let create = attributes(4, 4, 1);
    let bad = {
        let (commands, payload) = BatchWriter::new().finish();
        ToService::Batch { ctx: 1, outcome: 0, commands: &commands, payload: &payload }.encode()
    };
    // Closed, lost, and left behind at the end.
    for messages in [
        vec![create_message(create), ToService::Close { ctx: 1 }.encode()],
        vec![create_message(create), bad],
        vec![create_message(create)],
    ] {
        let calls = Arc::new(Calls::default());
        let budgets = Arc::new(Budgets::default());
        counted(&calls, &budgets, messages, Duration::ZERO);
        assert_eq!(calls.dropped.load(Ordering::SeqCst), 1);
        assert_eq!(calls.dropped_outside_a_job.load(Ordering::SeqCst), 0);
        assert_eq!(budgets.live(), 0);
    }
}

#[test]
fn every_present_lets_the_device_drop_what_is_gone() {
    for preserve in [false, true] {
        let calls = Arc::new(Calls::default());
        let create = Create { preserve, ..attributes(4, 4, 1) };
        let messages = vec![create_message(create), present_message(), present_message(), present_message()];
        counted(&calls, &Arc::new(Budgets::default()), messages, Duration::ZERO);
        assert_eq!(calls.sweeps.load(Ordering::SeqCst), 3, "preserve {preserve}");
    }
}

#[test]
fn compiled_stages_are_in_the_service_byte_budget() {
    let budgets = Arc::new(Budgets::new(4, 8, 4096));
    let (client, _service) = connect(&budgets);
    let (mut context, line) = client.create(&attributes(1, 1, 1)).unwrap();
    let Ok(Reply::Number(id)) = line.execute(&mut context, Command::CreateShader(gl::VERTEX_SHADER)) else { panic!() };
    let source = "void main(){float a[2048]; gl_Position = vec4(a[0]);}";
    line.execute(&mut context, Command::ShaderSource(id as u32, source.into())).unwrap();
    assert!(context.picture().is_ok());
    line.execute(&mut context, Command::CompileShader(id as u32)).unwrap();
    assert_eq!(context.picture().err(), Some(crate::Error::ContextLost));
    assert_eq!(line.lost(), Some(Lost::Memory));
}

#[test]
fn renderbuffers_and_drawing_buffers_are_in_the_byte_budget() {
    let budgets = Arc::new(Budgets::new(4, 8, 1 << 20));
    let (client, _service) = connect(&budgets);
    // 512 by 512 is over a mebibyte by itself.
    assert_eq!(client.create(&attributes(512, 512, 1)).err(), Some(CreateError::Refused));
    let (mut context, line) = client.create(&attributes(8, 8, 1)).unwrap();
    let Ok(Reply::Number(id)) = line.execute(&mut context, Command::CreateRenderbuffer) else { panic!() };
    line.execute(&mut context, Command::BindRenderbuffer(gl::RENDERBUFFER, id as u32)).unwrap();
    line.execute(&mut context, Command::RenderbufferStorage(gl::RENDERBUFFER, gl::RGBA4, 1024, 1024)).unwrap();
    assert_eq!(context.picture().err(), Some(crate::Error::ContextLost));
    assert_eq!(line.lost(), Some(Lost::Memory));
    // A resize counts too.
    let (mut context, line) = client.create(&attributes(8, 8, 1)).unwrap();
    line.resize(&mut context, 1024, 1024).unwrap();
    assert!(context.picture().is_err());
}

#[test]
fn a_batch_and_a_frame_have_their_limits() {
    let create = attributes(4, 4, 2);
    let run = |batches: &[(Vec<Command>, bool)]| {
        // (A model with no pixels, as the service's contexts are: the draws
        // below are far too large to rasterise.)
        let model_calls = Arc::new(Calls::default());
        let mut model = Context::new_remote(4, 4, true, Box::new(Counting(model_calls))).unwrap();
        // A program that reads no attribute draws any number of vertices.
        let mut messages = vec![create_message(create)];
        messages.push(batch_message(&mut model, &program()));
        for (commands, present) in batches {
            messages.push(batch_message(&mut model, commands));
            if *present {
                messages.push(present_message());
            }
        }
        let calls = Arc::new(Calls::default());
        let (end, heard) = counted(&calls, &Arc::new(Budgets::default()), messages, Duration::ZERO);
        assert_eq!(calls.pictures.load(Ordering::SeqCst), 0);
        (end, losses(&heard), calls.finishes.load(Ordering::SeqCst))
    };
    let (end, _, _) = run(&[(vec![Command::Clear(0); 4097], false)]);
    assert!(matches!(end, End::Violation(_)), "{end:?}");
    assert_eq!(run(&[(vec![Command::Clear(0); 4096], false)]).0, End::Closed);
    let draw = |count, instances| Command::DrawArraysInstanced(gl::TRIANGLES, 0, count, instances);
    // Eight draws of three million vertices: a frame has room for two such lots.
    let big = vec![draw(3_000, 1_000); 8];
    assert_eq!(run(&[(big.clone(), false), (big.clone(), false), (big.clone(), false)]).1, vec![Lost::Refused]);
    assert_eq!(run(&[(big.clone(), true), (big.clone(), true), (big.clone(), true)]).1, vec![]);
    // A call the context refuses, as any page can make, draws nothing.
    assert_eq!(run(&[(vec![draw(3, u32::MAX)], false)]).1, vec![]);
    let many: Vec<_> = (0..25).map(|_| (vec![Command::DrawArrays(gl::TRIANGLES, 0, 3); 4096], false)).collect();
    assert_eq!(run(&many).1, vec![Lost::Refused]);
    // And the GPU is waited for on the way.
    let (_, lost, waits) = run(&many[..2]);
    assert_eq!((lost, waits), (vec![], 8));
}

#[test]
fn storage_and_pixels_waiting_for_the_gpu_are_waited_for() {
    // How often the GPU is waited for in `commands`, after a program, a buffer
    // (4), a texture (5, 512 by 512) and a renderbuffer (6) are made and bound.
    let waits = |size: u32, commands: Vec<Command>, resizes: u32| {
        let create = attributes(size, size, 2);
        let mut model = Context::new_remote(size, size, true, Box::new(Counting(Arc::default()))).unwrap();
        let mut first = program();
        first.extend([
            Command::CreateBuffer,
            Command::BindBuffer(gl::ARRAY_BUFFER, 4),
            Command::CreateTexture,
            Command::BindTexture(gl::TEXTURE_2D, 5),
            Command::TexImage(gl::TEXTURE_2D, 0, gl::RGBA, 512, 512, 0, gl::RGBA, gl::UNSIGNED_BYTE, None),
            Command::CreateRenderbuffer,
            Command::BindRenderbuffer(gl::RENDERBUFFER, 6),
        ]);
        let mut messages = vec![create_message(create), batch_message(&mut model, &first), batch_message(&mut model, &commands)];
        for i in 0..resizes {
            messages.push(ToService::Resize { ctx: 1, width: 1024 + i % 2, height: 1024 }.encode());
        }
        let calls = Arc::new(Calls::default());
        let (end, heard) = counted(&calls, &Arc::new(Budgets::default()), messages, Duration::ZERO);
        assert_eq!((end, losses(&heard)), (End::Closed, vec![]));
        calls.finishes.load(Ordering::SeqCst)
    };
    assert_eq!(waits(4, vec![], 0), 0);
    // A buffer replaced while a draw uses it, again and again: 2.5 GB in all.
    let replaced: Vec<_> = (0..80).flat_map(|_| [Command::BufferSize(gl::ARRAY_BUFFER, 32 << 20), Command::DrawArrays(gl::TRIANGLES, 0, 3)]).collect();
    assert_eq!(waits(4, replaced, 0), 20);
    let image = Command::TexImage(gl::TEXTURE_2D, 0, gl::RGBA, 1024, 1024, 0, gl::RGBA, gl::UNSIGNED_BYTE, None);
    assert_eq!(waits(4, vec![image; 40], 0), 5);
    assert_eq!(waits(4, vec![Command::RenderbufferStorage(gl::RENDERBUFFER, gl::RGBA4, 1024, 1024); 40], 0), 5);
    assert!(waits(4, vec![Command::GenerateMipmap(gl::TEXTURE_2D); 100], 0) >= 4);
    assert_eq!(waits(4, vec![], 64), 4);
    // Pixels: 64 of the largest pictures between waits, however they are asked for.
    for command in [
        Command::Clear(gl::COLOR_BUFFER_BIT),
        Command::ClearBuffer(0x1800, 0, 0.0, [0.0; 4], 0),
        Command::DrawArrays(gl::TRIANGLES, 0, 3),
    ] {
        assert_eq!(waits(2048, vec![command.clone(); 200], 0), 3, "{command:?}");
    }
    // A small canvas is not slowed.
    assert_eq!(waits(256, vec![Command::Clear(gl::COLOR_BUFFER_BIT); 2000], 0), 0);
}

#[test]
fn work_that_is_never_presented_is_given_to_the_driver() {
    let flushes = |step: u64, present: bool| {
        let create = attributes(4, 4, 2);
        let mut model = Context::new_remote(4, 4, true, Box::new(Counting(Arc::default()))).unwrap();
        let mut messages = vec![create_message(create)];
        for _ in 0..6 {
            messages.push(batch_message(&mut model, &[Command::Clear(gl::COLOR_BUFFER_BIT)]));
            if present {
                messages.push(ToService::Present { ctx: 1, seq: 0, want_picture: false }.encode());
                model.present_drawing_buffer();
            }
        }
        let calls = Arc::new(Calls::default());
        let (end, heard) = counted(&calls, &Arc::new(Budgets::default()), messages, Duration::from_millis(step));
        assert_eq!((end, losses(&heard)), (End::Closed, vec![]));
        calls.flushes.load(Ordering::SeqCst)
    };
    assert_eq!(flushes(200, false), 6);
    // Quick batches of one frame stay in one render pass.
    assert_eq!(flushes(0, false), 0);
    assert_eq!(flushes(0, true), 6);
}

#[cfg(unix)]
#[test]
fn a_context_learns_that_the_service_is_gone_without_asking() {
    let (client, mut peer) = crate::loopback::pair().unwrap();
    let thread = std::thread::spawn(move || {
        let budgets = Arc::new(Budgets::default());
        let mut factory = |c: &Create| c.context().ok();
        // One message, and then the process is gone.
        let mut few = Few(&mut peer, 1);
        run(&mut few, &mut factory, &budgets, &())
    });
    let client = Client::new(Box::new(client));
    let (_context, line) = client.create(&attributes(4, 4, 1)).unwrap();
    thread.join().unwrap();
    assert_eq!(line.lost(), None, "nobody looked");
    assert_eq!(line.check(), Some(Lost::Reset));
    assert_eq!(line.lost(), Some(Lost::Reset));
    assert!(client.is_dead());
}

/// Hears so many messages, and then nothing more.
struct Few<'a>(&'a mut dyn Transport, usize);
impl Transport for Few<'_> {
    fn send(&mut self, message: &[u8], block: Option<&Arc<dyn Block>>, deadline: Instant) -> Result<(), TransportError> {
        self.0.send(message, block, deadline)
    }
    fn receive(&mut self, limit: usize, deadline: Option<Instant>) -> Result<Received, TransportError> {
        self.1 = self.1.checked_sub(1).ok_or(TransportError::Closed)?;
        self.0.receive(limit, deadline)
    }
    fn create_block(&mut self, len: usize) -> Option<Arc<dyn Block>> {
        self.0.create_block(len)
    }
    fn shut_down(&mut self) {
        self.0.shut_down()
    }
}

#[test]
fn all_connections_share_one_limit_of_bytes_and_of_number() {
    let mut budgets = Budgets::new(4, 8, 2 << 20);
    budgets.bytes = 3 << 20;
    let budgets = Arc::new(budgets);
    let (first, a) = connect(&budgets);
    let (second, b) = connect(&budgets);
    let fill = |client: &Arc<Client>, len: usize| {
        let (mut context, line) = client.create(&attributes(8, 8, 1)).unwrap();
        let Ok(Reply::Number(buffer)) = line.execute(&mut context, Command::CreateBuffer) else { panic!() };
        line.execute(&mut context, Command::BindBuffer(gl::ARRAY_BUFFER, buffer as u32)).unwrap();
        line.execute(&mut context, Command::BufferSize(gl::ARRAY_BUFFER, len)).unwrap();
        let alive = context.picture().is_ok();
        (context, line, alive)
    };
    // A buffer is held twice. Each connection is under its own limit.
    let one = fill(&first, 900 << 10);
    assert!(one.2 && budgets.used() > 1800 << 10);
    let two = fill(&second, 900 << 10);
    assert!(!two.2);
    assert_eq!(two.1.lost(), Some(Lost::Memory));
    // What the first gives back, the second can have.
    drop(one);
    drop(first);
    a.join().unwrap();
    assert!(fill(&second, 900 << 10).2);
    drop(two);
    drop(second);
    b.join().unwrap();
    assert_eq!(budgets.used(), 0);

    let mut places: Vec<_> = (0..16).map(|_| budgets.connect().unwrap()).collect();
    assert!(budgets.connect().is_none());
    let (_client, service) = queues();
    assert!(spawn(Box::new(service), Box::new(software), budgets.clone(), Arc::new(())).is_err());
    places.pop();
    assert!(budgets.connect().is_some());
}

/// Creates shaders 1 and 2 and program 3, linked and in use.
fn program() -> Vec<Command> {
    let mut commands = vec![
        Command::CreateShader(gl::VERTEX_SHADER),
        Command::CreateShader(gl::FRAGMENT_SHADER),
        Command::CreateProgram,
    ];
    let sources = ["void main(){gl_Position=vec4(0.0);}", "void main(){gl_FragColor=vec4(1.0);}"];
    for (shader, source) in (1..).zip(sources) {
        commands.push(Command::ShaderSource(shader, source.into()));
        commands.push(Command::CompileShader(shader));
        commands.push(Command::AttachShader(3, shader));
    }
    commands.push(Command::LinkProgram(3));
    commands.push(Command::UseProgram(3));
    commands
}

#[test]
fn both_ends_refuse_the_same_translation_and_can_relink() {
    crate::glsl::on_service_stack(|| {
        let (send, receive) = queues();
        let budgets = Arc::new(Budgets::default());
        let thread = spawn(Box::new(receive), Box::new(software), budgets.clone(), Arc::new(())).unwrap();
        let client = Client::new(Box::new(send));
        let (mut context, line) = client.create(&attributes(4, 4, 1)).unwrap();
        let deep = format!(
            "precision highp float; uniform float u; void main(){{ gl_FragColor=vec4({}u{}); }}",
            "abs(".repeat(250), ")".repeat(250)
        );
        for command in program() {
            let command = match command {
                Command::ShaderSource(1, _) => Command::ShaderSource(1,
                    "void main(){ gl_Position=vec4(0.,0.,0.,1.); gl_PointSize=2.; }".into()),
                Command::ShaderSource(2, _) => Command::ShaderSource(2, deep.clone()),
                Command::UseProgram(3) => {
                    assert_eq!(context.shader_compile_status(2), Ok(true));
                    assert_eq!(context.program_link_status(3), Ok(false));
                    assert!(context.program_info_log(3).unwrap().contains("deeply"));
                    // Failed state changes are sent too. If the software
                    // service accepted that link, the batch outcomes differ.
                    assert_eq!(line.execute(&mut context, command).err(), Some(gl::INVALID_OPERATION));
                    continue;
                }
                other => other,
            };
            line.execute(&mut context, command).unwrap();
        }
        line.present(&mut context, true).unwrap();
        assert_eq!(line.lost(), None);
        for command in [
            Command::ShaderSource(2, "void main(){ gl_FragColor=vec4(1.,0.,0.,1.); }".into()),
            Command::CompileShader(2),
            Command::LinkProgram(3),
            Command::UseProgram(3),
            Command::DrawArrays(gl::POINTS, 0, 1),
        ] {
            line.execute(&mut context, command).unwrap();
        }
        assert_eq!(context.program_link_status(3), Ok(true));
        assert_eq!(context.program_info_log(3), Ok(""));
        let picture = line.present(&mut context, true).unwrap().unwrap();
        assert!(picture.chunks_exact(4).any(|p| p == [255, 0, 0, 255]));
        assert_eq!(line.lost(), None);
        drop((context, line));
        client.shut_down();
        assert_eq!(thread.join().unwrap(), End::Closed);
        assert_eq!(budgets.live(), 0);
    });
}

#[test]
fn a_long_queue_is_reported_while_it_runs() {
    let create = attributes(4, 4, 1);
    let mut model = create.context().unwrap();
    let messages = vec![create_message(create), batch_message(&mut model, &vec![Command::Clear(0); 10])];
    let calls = Arc::new(Calls::default());
    let said = |step| {
        let (_, heard) = counted(&calls, &Arc::new(Budgets::default()), messages.clone(), step);
        heard.iter().filter(|m| ToClient::decode(m) == Some(ToClient::Progress)).count()
    };
    assert_eq!(said(Duration::from_millis(1)), 0);
    assert_eq!(said(Duration::from_secs(2)), 10);
    assert_eq!(said(Duration::from_millis(200)), 3);
    assert_eq!(said(Duration::from_millis(400)), 5);
}

/// A service in a script: each wait takes four seconds and brings the next
/// message, or nothing. A send finds no room `busy` times.
struct Slow {
    clock: Arc<AtomicUsize>,
    answers: VecDeque<Option<Vec<u8>>>,
    then: Option<Vec<u8>>,
    busy: usize,
    arrived: bool,
}
impl Transport for Slow {
    fn send(&mut self, _: &[u8], _: Option<&Arc<dyn Block>>, _: Instant) -> Result<(), TransportError> {
        if self.busy > 0 {
            self.busy -= 1;
            self.clock.fetch_add(4, Ordering::SeqCst);
            self.arrived = true;
            return Err(TransportError::Timeout);
        }
        Ok(())
    }
    fn receive(&mut self, _: usize, deadline: Option<Instant>) -> Result<Received, TransportError> {
        let bytes = if deadline.is_some_and(|at| at <= Instant::now()) {
            // A look without waiting: a sign of life while a send is stuck.
            std::mem::take(&mut self.arrived).then(|| ToClient::Progress.encode())
        } else {
            self.clock.fetch_add(4, Ordering::SeqCst);
            self.answers.pop_front().unwrap_or_else(|| self.then.clone())
        };
        Ok(Received { bytes: bytes.ok_or(TransportError::Timeout)?, block: None })
    }
    fn create_block(&mut self, _: usize) -> Option<Arc<dyn Block>> {
        None
    }
    fn shut_down(&mut self) {}
}

#[test]
fn the_client_waits_as_long_as_the_service_shows_life() {
    let progress = ToClient::Progress.encode();
    let created = ToClient::Created { seq: 1, refusal: 0, float_linear: true, float_blend: true }.encode();
    let ask = |answers: Vec<Option<Vec<u8>>>, then: Option<Vec<u8>>, busy| {
        let clock = Arc::new(AtomicUsize::new(0));
        let transport = Slow { clock: clock.clone(), answers: answers.into(), then, busy, arrived: false };
        let started = Instant::now();
        let time = clock.clone();
        let now = Arc::new(move || started + Duration::from_secs(time.load(Ordering::SeqCst) as u64));
        let client = Client::with_clock(Box::new(transport), Duration::from_secs(5), now);
        let made = client.create(&attributes(4, 4, 1)).map(|_| ());
        (made, clock.load(Ordering::SeqCst))
    };
    // Eight signs of life and then the answer, 36 seconds after the question.
    let mut answers = vec![Some(progress.clone()); 8];
    answers.push(Some(created.clone()));
    assert_eq!(ask(answers, None, 0), (Ok(()), 36));
    // Silence is noticed after five.
    let (made, after) = ask(vec![], None, 0);
    assert_eq!(made, Err(CreateError::Lost(Lost::Timeout)));
    assert!((5..=8).contains(&after), "{after}");
    // Life without an answer ends at a minute.
    let (made, after) = ask(vec![], Some(progress), 0);
    assert_eq!(made, Err(CreateError::Lost(Lost::Timeout)));
    assert!((60..=64).contains(&after), "{after}");
    // A send that waits behind a queue is carried through by the same signs.
    assert_eq!(ask(vec![Some(created)], None, 6).0, Ok(()));
}

#[test]
fn deeply_nested_shaders_do_not_overflow_the_thread() {
    let create = attributes(4, 4, 1);
    let depth = 600;
    let source = format!("precision mediump float;void main(){{gl_FragColor=vec4({}1.0{});}}", "(".repeat(depth), ")".repeat(depth));
    let mut writer = BatchWriter::new();
    writer.push(&Command::CreateShader(gl::FRAGMENT_SHADER)).unwrap();
    writer.push(&Command::ShaderSource(1, source)).unwrap();
    writer.push(&Command::CompileShader(1)).unwrap();
    let (commands, payload) = writer.finish();
    let batch = ToService::Batch { ctx: 1, outcome: 0, commands: &commands, payload: &payload }.encode();
    let script = Script { messages: vec![create_message(create), batch].into(), taken: 0 };
    let thread = spawn(Box::new(script), Box::new(software), Arc::new(Budgets::default()), Arc::new(())).unwrap();
    assert_eq!(thread.join().unwrap(), End::Closed);
}

// ------------------------------------------------------- a driver that is slow

/// `draws` draws in one batch and then the picture, each draw taking `slow`,
/// and `uploads` messages of 2 MiB sent while it draws, with the watchdog and
/// the client's limit given. Returns how often the
/// watchdog fired and whether the frame arrived.
#[cfg(unix)]
fn slow_frame(draws: usize, uploads: usize, slow: Duration, watchdog: Duration, deadline: Duration) -> (usize, bool) {
    let calls = Arc::new(Calls { slow, ..Calls::default() });
    let fired = Arc::new(AtomicUsize::new(0));
    let count = fired.clone();
    let watchdog = TimerWatchdog::new(watchdog, move || {
        count.fetch_add(1, Ordering::SeqCst);
    })
    .unwrap();
    let factory = Box::new(move |c: &Create| Context::new_remote(c.width, c.height, c.version == 2, Box::new(Counting(calls.clone()))).ok());
    let (client, service) = crate::loopback::pair().unwrap();
    let thread = spawn(Box::new(service), factory, Arc::new(Budgets::default()), Arc::new(watchdog)).unwrap();
    let client = Client::with_deadline(Box::new(client), deadline);
    let (mut context, line) = client.create(&attributes(8, 8, 2)).unwrap();
    for command in program() {
        line.execute(&mut context, command).unwrap();
    }
    for _ in 0..draws {
        line.execute(&mut context, Command::DrawArrays(gl::TRIANGLES, 0, 3)).unwrap();
    }
    let Ok(Reply::Number(buffer)) = line.execute(&mut context, Command::CreateBuffer) else { panic!() };
    line.execute(&mut context, Command::BindBuffer(gl::ARRAY_BUFFER, buffer as u32)).unwrap();
    let bytes = vec![7; 2 << 20];
    for _ in 0..uploads {
        line.execute(&mut context, Command::BufferData(gl::ARRAY_BUFFER, bytes.as_slice().into())).unwrap();
    }
    let arrived = matches!(line.present(&mut context, true), Ok(Some(_))) && line.lost().is_none();
    drop((context, line));
    client.shut_down();
    thread.join().unwrap();
    (fired.load(Ordering::SeqCst), arrived)
}

/// The limits are on one command and on silence, not on a batch or a frame:
/// eight slow commands take longer than either limit.
#[cfg(unix)]
#[test]
fn a_slow_batch_passes_both_limits() {
    let (fired, arrived) = slow_frame(8, 0, Duration::from_millis(400), Duration::from_millis(1500), Duration::from_secs(2));
    assert_eq!((fired, arrived), (0, true));
}

/// A message larger than the socket's buffer stays half sent while the service
/// is busy: that is waiting, not a broken connection.
#[cfg(unix)]
#[test]
fn large_messages_wait_for_a_busy_service() {
    let (fired, arrived) = slow_frame(3, 3, Duration::from_millis(400), Duration::from_secs(3), Duration::from_secs(5));
    assert_eq!((fired, arrived), (0, true));
}

#[cfg(unix)]
#[test]
fn one_command_over_the_limit_is_caught() {
    let (fired, _) = slow_frame(1, 0, Duration::from_millis(900), Duration::from_millis(300), Duration::from_secs(5));
    assert_eq!(fired, 1);
}

/// A trace gives the same pictures through the service as in one context.
#[cfg(unix)]
#[test]
fn a_replayed_trace_looks_the_same() {
    use crate::trace::{Recorder, Trace};
    let create = attributes(32, 16, 2);
    let mut bytes = Vec::new();
    let mut recorder = Recorder::new(&mut bytes, &create);
    let mut context = create.context().unwrap();
    let mut wanted = Vec::new();
    for command in program() {
        recorder.command(&command);
        command.execute(&mut context, true).unwrap();
    }
    for frame in 0..6u8 {
        if frame == 4 {
            recorder.resize(8, 8);
            context.resize(8, 8).unwrap();
        }
        for command in [
            Command::ClearColor([f32::from(frame) / 8., 0.5, 0., 1.]),
            Command::Clear(gl::COLOR_BUFFER_BIT),
            Command::Viewport(0, 0, 4, 4),
            Command::DrawArrays(gl::TRIANGLES, 0, 3),
        ] {
            recorder.command(&command);
            command.execute(&mut context, true).unwrap();
        }
        recorder.present();
        wanted.push(context.picture().unwrap());
        context.present_drawing_buffer();
    }
    drop(recorder);
    for picture in [true, false] {
        let mut seen = Vec::new();
        let factory = Box::new(software);
        crate::service_replay::replay(Trace::parse(&bytes).unwrap(), factory, Arc::new(()), picture, &mut |_, _, pixels| {
            seen.push(pixels.to_vec())
        })
        .unwrap();
        if picture {
            assert!(seen == wanted);
        } else {
            assert_eq!(seen.len(), wanted.len());
            // The pixel at the bottom left: the first of the last row.
            for (pixel, full) in seen.iter().zip(&wanted) {
                let row = if full.len() == 32 * 16 * 4 { 32 * 4 } else { 8 * 4 };
                assert_eq!(pixel[..], full[full.len() - row..][..4]);
            }
        }
    }
}

#[test]
fn the_client_learns_that_floats_are_not_filtered() {
    for lacks in [false, true] {
        let (client, mut service) = queues();
        let thread = std::thread::spawn(move || {
            let mut factory = |c: &Create| {
                if lacks {
                    Context::new_remote(c.width, c.height, c.version == 2, Box::new(crate::device_tests::Fake::without_float_extras())).ok()
                } else {
                    software(c)
                }
            };
            run(&mut service, &mut factory, &Arc::new(Budgets::default()), &())
        });
        let client = Client::new(Box::new(client));
        let (context, remote) = client.create(&attributes(4, 4, 2)).unwrap();
        assert_eq!((context.float_linear(), context.float_blend()), (!lacks, !lacks));
        drop((context, remote, client));
        assert_eq!(thread.join().unwrap(), End::Closed);
    }
}
