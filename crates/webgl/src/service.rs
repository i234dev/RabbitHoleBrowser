//! The GPU process's end of one connection from one renderer.
//!
//! The renderer is assumed to be hostile. Every command is decoded with checks
//! and run on a [`Context`] of our own, which checks it again; the client's
//! answers are only compared with ours. A request we cannot afford is refused
//! or loses that context. A message that is malformed or out of order ends the
//! connection.
//!
//! [`run`] is the whole of a connection and belongs on its own thread, with
//! [`STACK_BYTES`] of stack: compiling a shader recurses with its nesting.
//! [`spawn`] starts such a thread. Nothing of the page's content is logged or
//! returned in errors.
//!
//! Work is bounded in three ways. A frame (from `Present` to `Present`) may ask
//! for [`MAX_FRAME_VERTICES`] and [`MAX_FRAME_DRAWS`]. A job may not go long
//! without progress (the [`Watchdog`]). And since a driver takes commands long
//! before it has run them, a context that has issued a fence's worth of work is
//! made to wait for it, by reading its picture back, before the next batch is
//! taken: what is then queued on the GPU for one connection is that much and no
//! more, and a wait too long ends the process like any other stuck job. Draws
//! whose cost is all in their fragments are only counted as draws; a fence in
//! the device would be better than a read.
//!
//! Presenting clears a drawing buffer that is not preserved only when the next
//! command draws into it or reads it: until then the picture can still be asked
//! for, which is how a canvas that nobody sees pays for no read-back.
use crate::command::{Command, Reply};
use crate::device::Lost;
use crate::messages::{Block, Clock, Outcome, ToClient, ToService, Transport, TransportError, CONTEXT_LOST, MAX_TO_SERVICE, SLOTS};
use crate::trace::Create;
use crate::wire::{Batch, Payload};
use crate::{gl, Context, Error};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

/// How long a renderer may leave us unable to send before we give it up.
const SEND_LIMIT: Duration = Duration::from_secs(10);
/// Contexts a connection may have open or lost and not yet closed.
const MAX_ENTRIES: usize = 64;
/// A context keeps what a page names and writes outside its byte budgets, and
/// only the page's own process would pay for it there. Here the objects of one
/// context are counted, and all the text it ever sent (sources and names).
const MAX_OBJECTS: usize = 1 << 16;
const MAX_TEXT_BYTES: usize = 256 * 1024 * 1024;
/// Every extension name there is is far shorter, and so is their list.
const MAX_EXTENSION_NAME: usize = 64;
const MAX_EXTENSIONS: usize = 64;
/// The client sends a batch at this size.
const MAX_BATCH_COMMANDS: usize = 4096;
/// Vertices (times instances) and draw calls of one frame of one context.
pub const MAX_FRAME_VERTICES: u64 = 64_000_000;
pub const MAX_FRAME_DRAWS: u32 = 100_000;
/// Work after which a context waits for the GPU.
const FENCE_VERTICES: u64 = 8_000_000;
const FENCE_DRAWS: u32 = 1_000;
/// Stack of a connection's thread. Only what is used is ever touched.
pub const STACK_BYTES: usize = 64 * 1024 * 1024;
/// Bytes of a pixel of the drawing buffer: colour, depth and stencil.
const PIXEL_BYTES: usize = 8;
/// While commands run, the client hears from us after this much time, at the
/// end of the command then running: with the watchdog's limit on one command,
/// its silence stays under the client's limit.
const PROGRESS_EVERY: Duration = Duration::from_millis(500);
/// A progress message that finds no room is not worth waiting for.
const PROGRESS_LIMIT: Duration = Duration::from_millis(100);

/// What the contexts of all connections of the process may use.
#[derive(Debug)]
pub struct Budgets {
    pub contexts_per_connection: usize,
    pub contexts: usize,
    /// Live bytes of one connection: textures, buffers, renderbuffers and an
    /// estimate of the drawing buffers.
    pub bytes_per_connection: usize,
    live: AtomicUsize,
}

impl Default for Budgets {
    fn default() -> Self {
        Self::new(4, 8, 512 * 1024 * 1024)
    }
}

impl Budgets {
    pub fn new(contexts_per_connection: usize, contexts: usize, bytes_per_connection: usize) -> Self {
        Self { contexts_per_connection, contexts, bytes_per_connection, live: AtomicUsize::new(0) }
    }
    /// Contexts live now.
    pub fn live(&self) -> usize {
        self.live.load(Ordering::SeqCst)
    }
}

/// One context's place in [`Budgets::contexts`].
#[derive(Debug)]
struct Seat(Arc<Budgets>);
impl Seat {
    fn take(budgets: &Arc<Budgets>) -> Option<Self> {
        // The seat is taken first and given back if it was one too many.
        if budgets.live.fetch_add(1, Ordering::SeqCst) >= budgets.contexts {
            budgets.live.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        Some(Self(budgets.clone()))
    }
}
impl Drop for Seat {
    fn drop(&mut self) {
        self.0.live.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Told when a job (a batch, a question) starts, moves on and ends. Waiting for
/// the renderer is never inside a job.
pub trait Watchdog: Send + Sync {
    fn begin(&self);
    fn progress(&self);
    fn end(&self);
}

/// No watching (tests of everything else).
impl Watchdog for () {
    fn begin(&self) {}
    fn progress(&self) {}
    fn end(&self) {}
}

/// Calls `stuck` when a job goes `limit` without progress. The application
/// ends the process there: a driver that does not come back cannot be stopped.
#[derive(Debug)]
pub struct TimerWatchdog {
    last: Arc<Mutex<Option<Instant>>>,
}

impl TimerWatchdog {
    /// `None` if the thread cannot be started.
    pub fn new(limit: Duration, stuck: impl Fn() + Send + 'static) -> Option<Self> {
        let last = Arc::new(Mutex::new(None::<Instant>));
        let seen: Weak<Mutex<Option<Instant>>> = Arc::downgrade(&last);
        let step = (limit / 8).max(Duration::from_millis(1));
        std::thread::Builder::new()
            .name("webgl-watchdog".into())
            .spawn(move || {
                while let Some(last) = seen.upgrade() {
                    let mut at = last.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    if at.is_some_and(|at| at.elapsed() >= limit) {
                        *at = None;
                        drop(at);
                        stuck();
                    } else {
                        drop(at);
                    }
                    drop(last);
                    std::thread::sleep(step);
                }
            })
            .ok()?;
        Some(Self { last })
    }
    fn set(&self, at: Option<Instant>) {
        *self.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = at;
    }
}
impl Watchdog for TimerWatchdog {
    fn begin(&self) {
        self.set(Some(Instant::now()));
    }
    fn progress(&self) {
        self.set(Some(Instant::now()));
    }
    fn end(&self) {
        self.set(None);
    }
}

/// Why a connection ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Closed,
    /// The renderer broke the protocol.
    Violation(&'static str),
    Transport(TransportError),
}

struct Slot {
    block: Option<Arc<dyn Block>>,
    busy: bool,
}

/// What a frame has asked of the GPU, and what of it has not been waited for.
#[derive(Default)]
struct Work {
    vertices: u64,
    draws: u32,
    unfenced_vertices: u64,
    unfenced_draws: u32,
}

impl Work {
    /// Counts a draw call before it runs; false when the frame has had its
    /// share of them.
    fn call(&mut self) -> bool {
        self.draws = self.draws.saturating_add(1);
        self.unfenced_draws = self.unfenced_draws.saturating_add(1);
        self.draws <= MAX_FRAME_DRAWS
    }
    /// A call that was not refused drew; false when the frame is over its
    /// vertices. The context bounds what one call can draw.
    fn drawn(&mut self, vertices: u64) -> bool {
        self.vertices = self.vertices.saturating_add(vertices);
        self.unfenced_vertices = self.unfenced_vertices.saturating_add(vertices);
        self.vertices <= MAX_FRAME_VERTICES
    }
    fn needs_fence(&self) -> bool {
        self.unfenced_vertices >= FENCE_VERTICES || self.unfenced_draws >= FENCE_DRAWS
    }
    fn fenced(&mut self) {
        (self.unfenced_vertices, self.unfenced_draws) = (0, 0);
    }
}

// Fields are dropped in this order: the seat is given back when the context,
// and its device, are gone.
struct Live {
    context: Context,
    create: Create,
    /// Presented and not yet cleared for the next frame.
    presented: bool,
    text_bytes: usize,
    work: Work,
    slots: [Slot; SLOTS],
    _seat: Seat,
}

/// An answer to a question, made inside the job and sent after it.
enum Answer {
    Data(Vec<u8>),
    Picture { slot: u8, len: u32, block: Option<Arc<dyn Block>> },
    Failed(Lost),
}

/// Ends the job however the handling goes.
struct Job<'a>(&'a dyn Watchdog);
impl<'a> Job<'a> {
    fn start(watchdog: &'a dyn Watchdog) -> Self {
        watchdog.begin();
        Self(watchdog)
    }
}
impl Drop for Job<'_> {
    fn drop(&mut self) {
        self.0.end();
    }
}

struct Connection<'a> {
    transport: &'a mut dyn Transport,
    factory: &'a mut dyn FnMut(&Create) -> Option<Context>,
    budgets: &'a Arc<Budgets>,
    watchdog: &'a dyn Watchdog,
    /// `None`: lost, waiting to be closed.
    contexts: HashMap<u32, Option<Box<Live>>>,
    last_id: u32,
    now: Clock,
    /// When the client last had a message of ours.
    said: Instant,
}

/// [`run`] on a new thread with the stack it needs.
pub fn spawn(
    mut transport: Box<dyn Transport>,
    mut factory: Box<dyn FnMut(&Create) -> Option<Context> + Send>,
    budgets: Arc<Budgets>,
    watchdog: Arc<dyn Watchdog>,
) -> std::io::Result<std::thread::JoinHandle<End>> {
    std::thread::Builder::new()
        .name("webgl-service".into())
        .stack_size(STACK_BYTES)
        .spawn(move || run(&mut *transport, &mut *factory, &budgets, &*watchdog))
}

/// Serves one connection until it closes or breaks the rules. `factory` makes
/// the context for a `Create` (`None`: it cannot be had).
pub fn run(
    transport: &mut dyn Transport,
    factory: &mut dyn FnMut(&Create) -> Option<Context>,
    budgets: &Arc<Budgets>,
    watchdog: &dyn Watchdog,
) -> End {
    run_with_clock(transport, factory, budgets, watchdog, Arc::new(Instant::now))
}

pub(crate) fn run_with_clock(
    transport: &mut dyn Transport,
    factory: &mut dyn FnMut(&Create) -> Option<Context>,
    budgets: &Arc<Budgets>,
    watchdog: &dyn Watchdog,
    now: Clock,
) -> End {
    let said = now();
    let mut connection = Connection { transport, factory, budgets, watchdog, contexts: HashMap::new(), last_id: 0, now, said };
    let end = connection.serve();
    for (_, live) in std::mem::take(&mut connection.contexts) {
        connection.dispose(live);
    }
    connection.transport.shut_down();
    end
}

impl Connection<'_> {
    fn serve(&mut self) -> End {
        loop {
            let received = match self.transport.receive(MAX_TO_SERVICE, None) {
                Ok(received) => received,
                Err(TransportError::Closed) => return End::Closed,
                Err(error) => return End::Transport(error),
            };
            if received.block.is_some() || received.bytes.len() > MAX_TO_SERVICE {
                return End::Violation("unexpected block or size");
            }
            let Some(message) = ToService::decode(&received.bytes) else {
                return End::Violation("malformed message");
            };
            if let Err(end) = self.handle(message) {
                return end;
            }
        }
    }

    fn send(&mut self, message: ToClient, block: Option<&Arc<dyn Block>>) -> Result<(), End> {
        self.said = (self.now)();
        self.transport
            .send(&message.encode(), block, Instant::now() + SEND_LIMIT)
            .map_err(End::Transport)
    }

    fn answer(&mut self, seq: u32, answer: Answer) -> Result<(), End> {
        match answer {
            Answer::Data(bytes) => self.send(ToClient::Data { seq, bytes: &bytes }, None),
            Answer::Picture { slot, len, block } => {
                self.send(ToClient::Shared { seq, slot, len, new_block: block.is_some() }, block.as_ref())
            }
            Answer::Failed(why) => self.send(ToClient::Failed { seq, why }, None),
        }
    }

    /// The context's entry; a message for one never made ends the connection.
    fn entry(&mut self, id: u32) -> Result<&mut Option<Box<Live>>, End> {
        self.contexts.get_mut(&id).ok_or(End::Violation("unknown context"))
    }

    /// Freeing a context calls the driver, which may not come back: a job.
    fn dispose(&self, live: Option<Box<Live>>) {
        if let Some(live) = live {
            let _job = Job::start(self.watchdog);
            drop(live);
        }
    }

    /// Frees the context; its entry stays until `Close`.
    fn lose(&mut self, id: u32) {
        let live = self.contexts.get_mut(&id).and_then(Option::take);
        self.dispose(live);
    }

    fn handle(&mut self, message: ToService) -> Result<(), End> {
        match message {
            ToService::Create { seq, ctx, create } => {
                if ctx <= self.last_id || self.contexts.len() >= MAX_ENTRIES {
                    return Err(End::Violation("context id"));
                }
                self.last_id = ctx;
                let refusal = self.create(ctx, create);
                let live = self.contexts.get(&ctx).and_then(Option::as_ref);
                let float_linear = live.is_none_or(|l| l.context.float_linear());
                self.send(ToClient::Created { seq, refusal, float_linear }, None)
            }
            ToService::Batch { ctx, outcome, commands, payload } => {
                if self.entry(ctx)?.is_none() {
                    return Ok(());
                }
                if let Some(why) = self.batch(ctx, outcome, commands, payload)? {
                    self.lose(ctx);
                    self.send(ToClient::Lost { ctx, why }, None)?;
                }
                Ok(())
            }
            ToService::Resize { ctx, width, height } => {
                let watchdog = self.watchdog;
                let Some(live) = self.entry(ctx)? else { return Ok(()) };
                let failed = {
                    let _job = Job::start(watchdog);
                    live.presented = false;
                    live.context.resize(width, height).is_err()
                };
                if failed || self.live_bytes() > self.budgets.bytes_per_connection {
                    self.lose(ctx);
                    self.send(ToClient::Lost { ctx, why: Lost::Memory }, None)?;
                }
                Ok(())
            }
            ToService::Present { ctx, seq, want_picture } => {
                let watchdog = self.watchdog;
                if let Some(live) = self.entry(ctx)? {
                    live.presented = !live.create.preserve;
                    (live.work.vertices, live.work.draws) = (0, 0);
                    // The end of a frame: the device drops what is gone, with
                    // a preserved drawing buffer too. (A context without a
                    // device has nothing to drop.)
                    let _job = Job::start(watchdog);
                    live.context.sweep_device();
                }
                if want_picture {
                    self.question(ctx, seq, Self::picture)
                } else {
                    Ok(())
                }
            }
            ToService::Picture { ctx, seq } => self.question(ctx, seq, Self::picture),
            ToService::Read { ctx, seq, rect, wide } => self.question(ctx, seq, |_, live| {
                if live.context.reads_default_framebuffer() {
                    clear_presented(live);
                }
                let [x, y, w, h] = rect;
                // Negative sizes become too large to be had.
                let (w, h) = (w as u32, h as u32);
                let read = if wide { live.context.read_pixels_wide(x, y, w, h) } else { live.context.read_pixels(x, y, w, h) };
                read.map(Answer::Data).map_err(lost_by)
            }),
            ToService::Feedback { ctx, seq, buffer, start, end } => self.question(ctx, seq, |_, live| {
                buffer_bytes(&live.context, buffer, start as usize, end as usize).map(Answer::Data)
            }),
            ToService::Samples { ctx, seq } => self.question(ctx, seq, |_, live| {
                Ok(Answer::Data(live.context.samples_passed().to_le_bytes().to_vec()))
            }),
            ToService::Release { ctx, slot } => {
                let Some(live) = self.entry(ctx)? else { return Ok(()) };
                match live.slots.get_mut(usize::from(slot)) {
                    Some(slot) if slot.busy => {
                        slot.busy = false;
                        Ok(())
                    }
                    _ => Err(End::Violation("slot not in use")),
                }
            }
            ToService::Close { ctx } => {
                let live = self.contexts.remove(&ctx).ok_or(End::Violation("unknown context"))?;
                self.dispose(live);
                Ok(())
            }
        }
    }

    /// Makes context `id`; the answer is the refusal byte of `Created`.
    fn create(&mut self, id: u32, create: Create) -> u8 {
        const OVER_BUDGET: u8 = 1;
        const FAILED: u8 = 2;
        let open = self.contexts.values().filter(|c| c.is_some()).count();
        if open >= self.budgets.contexts_per_connection {
            return OVER_BUDGET;
        }
        let Some(seat) = Seat::take(self.budgets) else { return OVER_BUDGET };
        let _job = Job::start(self.watchdog);
        let Some(mut context) = (self.factory)(&create) else { return FAILED };
        context.translate_shaders = true;
        create.set_channels(&mut context);
        if context.is_lost() {
            return FAILED;
        }
        if self.live_bytes().saturating_add(bytes_of(&context)) > self.budgets.bytes_per_connection {
            return OVER_BUDGET;
        }
        let slots = std::array::from_fn(|_| Slot { block: None, busy: false });
        self.contexts.insert(id, Some(Box::new(Live { context, create, presented: false, text_bytes: 0, work: Work::default(), slots, _seat: seat })));
        0
    }

    fn live_bytes(&self) -> usize {
        self.contexts.values().flatten().fold(0, |sum, live| sum.saturating_add(bytes_of(&live.context)))
    }

    /// Runs a batch; `Some`: the context is lost.
    fn batch(&mut self, id: u32, expected: u64, commands: &[u8], payload: &[u8]) -> Result<Option<Lost>, End> {
        const BAD: End = End::Violation("malformed batch");
        let watchdog = self.watchdog;
        let _job = Job::start(watchdog);
        let payload: &dyn Payload = &payload;
        let others = {
            let own = self.contexts.get(&id).and_then(Option::as_ref);
            self.live_bytes() - own.map_or(0, |l| bytes_of(&l.context))
        };
        let limit = self.budgets.bytes_per_connection;
        let Some(Some(live)) = self.contexts.get_mut(&id) else { return Ok(None) };
        let mut outcome = Outcome::default();
        for (index, command) in Batch::new(commands, Some(payload)).map_err(|_| BAD)?.enumerate() {
            if index >= MAX_BATCH_COMMANDS {
                return Err(End::Violation("batch too long"));
            }
            let command = command.map_err(|_| BAD)?;
            if !command.changes_state() {
                return Err(End::Violation("question inside a batch"));
            }
            live.text_bytes = live.text_bytes.saturating_add(text_len(&command));
            if live.text_bytes > MAX_TEXT_BYTES || objects(&live.context) >= MAX_OBJECTS {
                return Ok(Some(Lost::Memory));
            }
            let draw = vertices(&command);
            if draw.is_some() && !live.work.call() {
                return Ok(Some(Lost::Refused));
            }
            if touches_presented(&command, &live.context) {
                clear_presented(live);
            }
            // A name that no extension has changes nothing, and the list of
            // those a context keeps does not grow without end.
            let idle = matches!(&command, Command::EnableExtension(name)
                if name.len() > MAX_EXTENSION_NAME || live.context.extensions.len() >= MAX_EXTENSIONS);
            let result = if idle { Ok(Reply::Void) } else { command.execute(&mut live.context, live.create.alpha) };
            if matches!(result, Err(CONTEXT_LOST)) {
                return Ok(Some(Lost::Refused));
            }
            outcome.add(&result);
            if let (Some(n), Ok(_)) = (draw, &result) {
                if !live.work.drawn(n) {
                    return Ok(Some(Lost::Refused));
                }
            }
            if others.saturating_add(bytes_of(&live.context)) > limit {
                return Ok(Some(Lost::Memory));
            }
            if live.work.needs_fence() {
                // The wait has a limit of its own, apart from the command's.
                watchdog.progress();
                // Waits for all that was issued; the pixels are not wanted.
                if live.context.picture().is_err() {
                    return Ok(Some(Lost::Refused));
                }
                live.work.fenced();
            }
            watchdog.progress();
            let now = (self.now)();
            if now.saturating_duration_since(self.said) >= PROGRESS_EVERY {
                self.said = now;
                match self.transport.send(&ToClient::Progress.encode(), None, Instant::now() + PROGRESS_LIMIT) {
                    Ok(()) | Err(TransportError::Timeout) => {}
                    Err(error) => return Err(End::Transport(error)),
                }
            }
        }
        Ok((outcome.value() != expected).then_some(Lost::Refused))
    }

    fn question(
        &mut self,
        id: u32,
        seq: u32,
        ask: impl FnOnce(&mut dyn Transport, &mut Live) -> Result<Answer, Lost>,
    ) -> Result<(), End> {
        let watchdog = self.watchdog;
        let Some(live) = self.contexts.get_mut(&id).ok_or(End::Violation("unknown context"))? else {
            return self.answer(seq, Answer::Failed(Lost::Refused));
        };
        let answer = {
            let _job = Job::start(watchdog);
            let answer = ask(&mut *self.transport, live);
            // A read back has waited for the GPU.
            live.work.fenced();
            answer
        };
        match answer {
            Ok(answer) => self.answer(seq, answer),
            Err(why) => {
                self.lose(id);
                self.answer(seq, Answer::Failed(why))
            }
        }
    }

    /// Puts the drawing buffer into a free slot, in a new block if its size changed.
    fn picture(transport: &mut dyn Transport, live: &mut Live) -> Result<Answer, Lost> {
        let picture = live.context.picture().map_err(lost_by)?;
        let fits = |s: &Slot| s.block.as_ref().is_some_and(|b| b.len() == picture.len());
        let index = (0..SLOTS)
            .find(|&i| !live.slots[i].busy && fits(&live.slots[i]))
            .or_else(|| (0..SLOTS).find(|&i| !live.slots[i].busy))
            // The client holds every slot: it broke the rules of its own side.
            .ok_or(Lost::Refused)?;
        let slot = &mut live.slots[index];
        let mut new = None;
        if !fits(slot) {
            slot.block = transport.create_block(picture.len());
            new = slot.block.clone();
        }
        let written = slot.block.as_ref().is_some_and(|b| b.write(&picture));
        if !written {
            return Err(Lost::Memory);
        }
        slot.busy = true;
        Ok(Answer::Picture { slot: index as u8, len: picture.len() as u32, block: new })
    }
}

fn lost_by(error: Error) -> Lost {
    match error {
        Error::OutOfMemory => Lost::Memory,
        _ => Lost::Refused,
    }
}

fn bytes_of(context: &Context) -> usize {
    let (width, height) = context.dimensions();
    (width as usize * height as usize * PIXEL_BYTES)
        .saturating_add(context.texture_bytes)
        .saturating_add(context.buffer_bytes)
        .saturating_add(context.renderbuffer_bytes)
        .saturating_add(context.emitted_bytes)
}

/// The vertices a draw asks for, instances included.
fn vertices(command: &Command) -> Option<u64> {
    let (count, instances) = match *command {
        Command::DrawArrays(_, _, count) | Command::DrawElements(_, count, _, _) => (count, 1),
        Command::DrawArraysInstanced(_, _, count, instances) | Command::DrawElementsInstanced(_, count, _, _, instances) => (count, instances),
        _ => return None,
    };
    Some(u64::from(count) * u64::from(instances))
}

fn text_len(command: &Command) -> usize {
    match command {
        Command::ShaderSource(_, text)
        | Command::BindAttrib(_, _, text)
        | Command::FeedbackVaryings(_, text, _)
        | Command::EnableExtension(text) => text.len(),
        _ => 0,
    }
}

fn objects(c: &Context) -> usize {
    c.shaders.len()
        + c.programs.len()
        + c.buffers.len()
        + c.textures.len()
        + c.samplers.len()
        + c.framebuffers.len()
        + c.renderbuffers.len()
        + c.vertex_arrays.len()
        + c.feedbacks.len()
}

/// Whether `command` draws into or reads the drawing buffer.
fn touches_presented(command: &Command, context: &Context) -> bool {
    command.draws() && context.framebuffer_binding(gl::FRAMEBUFFER) == Ok(0)
        || command.reads() && context.reads_default_framebuffer()
}

fn clear_presented(live: &mut Live) {
    if std::mem::take(&mut live.presented) {
        live.context.present_drawing_buffer();
    }
}

/// Bytes `start..end` of a buffer, as transform feedback left them.
fn buffer_bytes(context: &Context, buffer: u32, start: usize, end: usize) -> Result<Vec<u8>, Lost> {
    let len = context.buffers.get(&buffer).map(|b| b.bytes.len()).ok_or(Lost::Refused)?;
    if start > end || end > len {
        return Err(Lost::Refused);
    }
    Ok(context.buffers[&buffer].bytes[start..end].to_vec())
}
