//! The renderer's end of the connection to the GPU process.
//!
//! A [`Client`] owns the connection and is shared by every context of the
//! process (a page and its workers, on several threads). Each context is a
//! remote [`Context`], which checks every command and answers queries itself,
//! and a [`Remote`] that the application calls in its place to run commands:
//! those that change state are collected and sent in batches.
//!
//! Locking: a context's batch has its own lock, the connection another, always
//! taken in that order. A question holds the connection until its answer is
//! in, so no context can take another's answer. No lock is held while calling
//! into the application or a context.
//!
//! The service is our own program, but it is the one next to the driver: its
//! answers are checked against what was asked, and every failure, silence
//! included, loses the context.
use crate::command::{Command, Reply};
use crate::device::{Device, DeviceResult, DrawCall, Image, Lost, Pixels};
use crate::messages::{Block, Clock, Outcome, Received, ToClient, ToService, Transport, TransportError, CONTEXT_LOST, MAX_TO_CLIENT, MAX_UPLOAD_BYTES, SLOTS};
use crate::trace::Create;
use crate::wire::{BatchWriter, WireError};
use crate::{gl, Context};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// How long the service may give no sign of life while we wait to send or for
/// an answer: it sends `Progress` while it works through what is queued.
const DEADLINE: Duration = Duration::from_secs(7);
/// And how long one wait may last with them.
const LIMIT: Duration = Duration::from_secs(60);
/// A send that finds no room looks for signs of life this often.
const SEND_SLICE: Duration = Duration::from_millis(100);
/// A batch is sent when it reaches either size.
const FLUSH_BYTES: usize = 1024 * 1024;
/// Few: the service draws them while the page makes the next ones.
const FLUSH_COMMANDS: u32 = 64;
/// Unasked messages taken before a send.
const MAX_PENDING: usize = 64;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Why a context was lost, once it is.
type Flag = Arc<OnceLock<Lost>>;

struct Connection {
    transport: Box<dyn Transport>,
    /// Set when the connection is gone: every context with it.
    dead: Option<Lost>,
    next_seq: u32,
    next_id: u32,
    contexts: HashMap<u32, Flag>,
    /// Pictures asked for and not collected yet, by question.
    late: HashMap<u32, Late>,
    deadline: Duration,
    now: Clock,
}

/// How long to wait for a picture.
#[derive(Clone, Copy, Debug)]
pub enum Patience {
    /// As long as the service gives signs of life.
    Full,
    Until(Instant),
}

/// A picture nobody waited for.
enum Late {
    Asked,
    Here(Answered),
    /// Its context is gone: the answer is dropped when it comes.
    Unwanted,
}

/// An answer, without the borrow of its message.
struct Answered {
    bytes: Vec<u8>,
    block: Option<Arc<dyn Block>>,
}

impl Connection {
    fn die(&mut self, why: Lost) -> Lost {
        if self.dead.is_none() {
            self.dead = Some(why);
            for flag in self.contexts.values() {
                let _ = flag.set(why);
            }
            self.transport.shut_down();
        }
        self.dead.unwrap_or(why)
    }

    fn failed(&mut self, error: TransportError) -> Lost {
        self.die(match error {
            TransportError::Timeout => Lost::Timeout,
            TransportError::Closed => Lost::Reset,
            TransportError::Malformed => Lost::Refused,
        })
    }

    /// The service gave a context up.
    fn lost(&mut self, id: u32, why: Lost) -> Result<(), Lost> {
        if id == 0 || id >= self.next_id {
            return Err(self.die(Lost::Refused));
        }
        if let Some(flag) = self.contexts.get(&id) {
            let _ = flag.set(why);
        }
        Ok(())
    }

    /// Takes a message that answers no question being waited for.
    fn unasked(&mut self, received: Received) -> Result<(), Lost> {
        match ToClient::decode(&received.bytes) {
            Some(ToClient::Progress) => Ok(()),
            Some(ToClient::Lost { ctx, why }) => self.lost(ctx, why),
            Some(ToClient::Shared { seq, .. } | ToClient::Failed { seq, .. }) => match self.late.get_mut(&seq) {
                Some(late @ Late::Asked) => {
                    *late = Late::Here(Answered { bytes: received.bytes, block: received.block });
                    Ok(())
                }
                Some(Late::Unwanted) => {
                    self.late.remove(&seq);
                    Ok(())
                }
                _ => Err(self.die(Lost::Refused)),
            },
            _ => Err(self.die(Lost::Refused)),
        }
    }

    /// Takes the unasked messages already there; true if there were any.
    fn drain(&mut self) -> Result<bool, Lost> {
        for taken in 0..MAX_PENDING {
            match self.transport.receive(MAX_TO_CLIENT, Some(Instant::now())) {
                Ok(received) => self.unasked(received)?,
                Err(TransportError::Timeout) => return Ok(taken > 0),
                Err(error) => return Err(self.failed(error)),
            }
        }
        // More can wait: no sender holds us here.
        Ok(true)
    }

    /// Whether a wait begun at `start`, last heard from at `alive`, is over.
    fn overdue(&self, start: Instant, alive: Instant) -> bool {
        let now = (self.now)();
        now.saturating_duration_since(alive) >= self.deadline || now.saturating_duration_since(start) >= LIMIT
    }

    fn send(&mut self, message: &ToService) -> Result<(), Lost> {
        if let Some(why) = self.dead {
            return Err(why);
        }
        let bytes = message.encode();
        let start = (self.now)();
        let mut alive = start;
        loop {
            // A service that closed may still have said why: that is taken first.
            if self.drain()? {
                alive = (self.now)();
            }
            match self.transport.send(&bytes, None, Instant::now() + SEND_SLICE.min(self.deadline)) {
                Ok(()) => return Ok(()),
                Err(TransportError::Timeout) if !self.overdue(start, alive) => {}
                Err(error) => return Err(self.failed(error)),
            }
        }
    }

    fn seq(&mut self) -> u32 {
        self.next_seq = self.next_seq.wrapping_add(1);
        self.next_seq
    }

    /// Sends a question and waits for its answer.
    fn ask(&mut self, question: impl FnOnce(u32) -> ToService<'static>) -> Result<Answered, Lost> {
        let seq = self.seq();
        self.send(&question(seq))?;
        self.wait(seq)
    }

    /// Asks for a picture without waiting for it.
    fn ask_late(&mut self, question: impl FnOnce(u32) -> ToService<'static>) -> Result<u32, Lost> {
        let seq = self.seq();
        self.late.insert(seq, Late::Asked);
        self.send(&question(seq))?;
        Ok(seq)
    }

    /// The picture of [`Connection::ask_late`], waited for as long as
    /// `patience` says; None: not here yet.
    fn collect(&mut self, seq: u32, patience: Patience) -> Result<Option<Answered>, Lost> {
        if let Some(why) = self.dead {
            return Err(why);
        }
        let end = match patience {
            Patience::Full => None,
            Patience::Until(end) => Some(end),
        };
        loop {
            match self.late.remove(&seq) {
                Some(Late::Here(answered)) => return Ok(Some(answered)),
                Some(Late::Asked) => {}
                _ => return Err(self.die(Lost::Refused)),
            }
            let Some(end) = end else { return self.wait(seq).map(Some) };
            self.late.insert(seq, Late::Asked);
            match self.transport.receive(MAX_TO_CLIENT, Some(end)) {
                Ok(received) => self.unasked(received)?,
                Err(TransportError::Timeout) => return Ok(None),
                Err(error) => return Err(self.failed(error)),
            }
        }
    }

    fn wait(&mut self, seq: u32) -> Result<Answered, Lost> {
        let start = (self.now)();
        let mut alive = start;
        loop {
            if self.overdue(start, alive) {
                return Err(self.die(Lost::Timeout));
            }
            let now = (self.now)();
            let left = (alive + self.deadline).min(start + LIMIT).saturating_duration_since(now);
            let received = match self.transport.receive(MAX_TO_CLIENT, Some(Instant::now() + left.min(Duration::from_secs(1)))) {
                Ok(received) => received,
                Err(TransportError::Timeout) => continue,
                Err(error) => return Err(self.failed(error)),
            };
            alive = (self.now)();
            match ToClient::decode(&received.bytes) {
                Some(
                    ToClient::Created { seq: s, .. } | ToClient::Data { seq: s, .. } | ToClient::Shared { seq: s, .. } | ToClient::Failed { seq: s, .. },
                ) if s == seq => return Ok(Answered { bytes: received.bytes, block: received.block }),
                _ => self.unasked(received)?,
            }
        }
    }
}

/// The connection of one renderer process.
pub struct Client {
    connection: Mutex<Connection>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Client")
    }
}

/// Why a context could not be made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CreateError {
    /// Over the service's budgets, or it cannot make one.
    Refused,
    Lost(Lost),
}

impl Client {
    pub fn new(transport: Box<dyn Transport>) -> Arc<Self> {
        Self::with_deadline(transport, DEADLINE)
    }

    /// `deadline`: the longest silence of the service that is waited through.
    pub fn with_deadline(transport: Box<dyn Transport>, deadline: Duration) -> Arc<Self> {
        Self::with_clock(transport, deadline, Arc::new(Instant::now))
    }

    pub(crate) fn with_clock(transport: Box<dyn Transport>, deadline: Duration, now: Clock) -> Arc<Self> {
        let connection = Connection { transport, dead: None, next_seq: 0, next_id: 1, contexts: HashMap::new(), late: HashMap::new(), deadline, now };
        Arc::new(Self { connection: Mutex::new(connection) })
    }

    /// The connection is gone: no new context can be had from it.
    pub fn is_dead(&self) -> bool {
        lock(&self.connection).dead.is_some()
    }

    pub fn shut_down(&self) {
        lock(&self.connection).die(Lost::Reset);
    }

    /// A context drawn by the service, and the handle its commands go through.
    pub fn create(self: &Arc<Self>, create: &Create) -> Result<(Context, Remote), CreateError> {
        // What we would refuse ourselves is not worth a question.
        crate::dimensions(create.width, create.height).map_err(|_| CreateError::Refused)?;
        let flag = Flag::default();
        let (float_linear, float_blend);
        let id = {
            let mut c = lock(&self.connection);
            let id = c.next_id;
            c.next_id = id.checked_add(1).ok_or(CreateError::Refused)?;
            let create = *create;
            let answered = c.ask(|seq| ToService::Create { seq, ctx: id, create }).map_err(CreateError::Lost)?;
            match ToClient::decode(&answered.bytes) {
                Some(ToClient::Created { refusal: 0, float_linear: linear, float_blend: blend, .. }) => (float_linear, float_blend) = (linear, blend),
                Some(ToClient::Created { .. }) => return Err(CreateError::Refused),
                _ => return Err(CreateError::Lost(c.die(Lost::Refused))),
            }
            c.contexts.insert(id, flag.clone());
            id
        };
        let stream = Arc::new(Stream {
            client: self.clone(),
            id,
            flag,
            batch: Mutex::new(Pending::default()),
            blocks: Mutex::new(Default::default()),
            flight: Mutex::new(None),
        });
        let remote = Remote { stream: stream.clone(), alpha: create.alpha, preserve: create.preserve };
        let mut context = Context::new_remote(create.width, create.height, create.version == 2, Box::new(Proxy { stream, float_linear, float_blend }))
            .map_err(|_| CreateError::Refused)?;
        context.set_alpha_channel(create.alpha);
        context.set_depth_channel(create.depth);
        context.set_stencil_channel(create.stencil);
        Ok((context, remote))
    }
}

#[derive(Default)]
struct Pending {
    writer: BatchWriter,
    outcome: Outcome,
    count: u32,
}

/// What a context's [`Remote`] and its device share.
struct Stream {
    client: Arc<Client>,
    id: u32,
    flag: Flag,
    batch: Mutex<Pending>,
    blocks: Mutex<[Option<Arc<dyn Block>>; SLOTS]>,
    /// The question and length of the picture on its way. (One at most: it
    /// takes a slot, and the other is for who has to wait for his.)
    flight: Mutex<Option<(u32, usize)>>,
}

impl Stream {
    fn alive(&self) -> DeviceResult {
        match self.flag.get() {
            Some(&why) => Err(why),
            None => Ok(()),
        }
    }

    fn lose(&self, why: Lost) -> Lost {
        let _ = self.flag.set(why);
        *self.flag.get().unwrap_or(&why)
    }

    fn send_batch(&self, pending: &mut Pending) -> DeviceResult {
        if pending.writer.is_empty() {
            return self.alive();
        }
        let (commands, payload) = pending.writer.finish();
        let outcome = std::mem::take(&mut pending.outcome).value();
        pending.count = 0;
        self.alive()?;
        let message = ToService::Batch { ctx: self.id, outcome, commands: &commands, payload: &payload };
        lock(&self.client.connection).send(&message).map_err(|why| self.lose(why))
    }

    fn flush(&self) -> DeviceResult {
        self.send_batch(&mut lock(&self.batch))
    }

    fn push(&self, command: &Command, result: &Result<Reply, u32>) {
        if self.alive().is_err() {
            return;
        }
        let mut pending = lock(&self.batch);
        if let Err(error) = pending.writer.push(command) {
            // The batch may only be full.
            if self.send_batch(&mut pending).is_err() {
                return;
            }
            if error != WireError::TooLarge || pending.writer.push(command).is_err() {
                // Refused here and sent nowhere is harmless; done here is not.
                if result.is_ok() {
                    self.lose(Lost::Refused);
                }
                return;
            }
        }
        pending.outcome.add(result);
        pending.count += 1;
        if pending.writer.len() >= FLUSH_BYTES || pending.count >= FLUSH_COMMANDS {
            let _ = self.send_batch(&mut pending);
        }
    }

    /// Flushes, asks, and returns the answer's bytes, which must be `len` long.
    fn data(&self, len: usize, question: impl FnOnce(u32, u32) -> ToService<'static>) -> DeviceResult<Vec<u8>> {
        self.flush()?;
        let id = self.id;
        let mut c = lock(&self.client.connection);
        let answered = c.ask(|seq| question(id, seq)).map_err(|why| self.lose(why))?;
        match ToClient::decode(&answered.bytes) {
            Some(ToClient::Data { bytes, .. }) if bytes.len() == len => Ok(bytes.to_vec()),
            Some(ToClient::Failed { why, .. }) => Err(self.lose(why)),
            _ => Err(self.lose(c.die(Lost::Refused))),
        }
    }

    /// Asks for the drawing buffer, `len` bytes, through a shared block.
    fn picture(&self, len: usize, question: impl FnOnce(u32, u32) -> ToService<'static>) -> DeviceResult<Vec<u8>> {
        self.flush()?;
        let id = self.id;
        let mut c = lock(&self.client.connection);
        let answered = c.ask(|seq| question(id, seq)).map_err(|why| self.lose(why))?;
        self.unpack(&mut c, answered, len)
    }

    /// The pixels of a picture's answer, whose slot is given back.
    fn unpack(&self, c: &mut Connection, answered: Answered, len: usize) -> DeviceResult<Vec<u8>> {
        let (slot, new_block) = match ToClient::decode(&answered.bytes) {
            Some(ToClient::Shared { slot, len: got, new_block, .. }) if usize::from(slot) < SLOTS && got as usize == len => (slot, new_block),
            Some(ToClient::Failed { why, .. }) => return Err(self.lose(why)),
            _ => return Err(self.lose(c.die(Lost::Refused))),
        };
        let mut blocks = lock(&self.blocks);
        let held = &mut blocks[usize::from(slot)];
        if new_block {
            *held = answered.block;
        }
        let mut out = Vec::new();
        out.try_reserve_exact(len).map_err(|_| self.lose(Lost::Memory))?;
        out.resize(len, 0);
        if !held.as_ref().is_some_and(|b| b.len() >= len && b.read(&mut out)) {
            return Err(self.lose(c.die(Lost::Refused)));
        }
        // Copied: the service may use the slot again.
        c.send(&ToService::Release { ctx: self.id, slot }).map_err(|why| self.lose(why))?;
        Ok(out)
    }
}

fn picture_len(context: &Context) -> usize {
    let (w, h) = context.dimensions();
    w as usize * h as usize * 4
}

/// Bytes of the buffer or texture data a command carries.
fn upload_len(command: &Command) -> usize {
    use Command::*;
    match command {
        BufferData(_, b) | BufferSubData(_, _, b) => b.len(),
        TexImage(.., data) => data.as_ref().map_or(0, Vec::len),
        TexImageX(.., data, _) => data.as_ref().map_or(0, Vec::len),
        TexSubImage(.., b) | TexSubImageX(.., b, _) | TexImageDom(.., b, _, _) | TexSubImageDom(.., b, _, _) => b.len(),
        _ => 0,
    }
}

/// A context's line to the service, kept beside its [`Context`].
pub struct Remote {
    stream: Arc<Stream>,
    alpha: bool,
    preserve: bool,
}

impl std::fmt::Debug for Remote {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Remote").field("context", &self.stream.id).field("lost", &self.lost()).finish()
    }
}

impl Remote {
    /// Why the context is lost, if it is. The [`Context`] itself learns it at
    /// its next call to the device.
    pub fn lost(&self) -> Option<Lost> {
        self.stream.flag.get().copied()
    }

    /// Runs `command` on the context and, if it changes state, sends it on.
    pub fn execute(&self, context: &mut Context, command: Command) -> Result<Reply, u32> {
        if self.lost().is_some() {
            return Err(CONTEXT_LOST);
        }
        if !command.changes_state() {
            return command.execute(context, self.alpha);
        }
        if upload_len(&command) > MAX_UPLOAD_BYTES {
            return Err(gl::OUT_OF_MEMORY);
        }
        // Sent after it ran: what it asks the service meanwhile must not find
        // it already done there. Failed commands go too: some move counters.
        let sent = command.clone();
        let result = command.execute(context, self.alpha);
        if !matches!(result, Err(CONTEXT_LOST)) {
            self.stream.push(&sent, &result);
        }
        result
    }

    /// Sends what has been collected.
    pub fn flush(&self) -> DeviceResult {
        self.stream.flush()
    }

    /// `Err` is the GL error code.
    pub fn resize(&self, context: &mut Context, width: u32, height: u32) -> Result<(), u32> {
        self.flush().map_err(|_| CONTEXT_LOST)?;
        context.resize(width, height).map_err(|e| e.code())?;
        let ctx = self.stream.id;
        lock(&self.stream.client.connection)
            .send(&ToService::Resize { ctx, width, height })
            .map_err(|why| {
                self.stream.lose(why);
                CONTEXT_LOST
            })
    }

    /// The end of a frame. With `want_picture`, waits for it and returns it as
    /// [`Context::picture`] would; without (a canvas nobody sees) it can still
    /// be had from `Context::picture` until the next frame draws.
    pub fn present(&self, context: &mut Context, want_picture: bool) -> DeviceResult<Option<Vec<u8>>> {
        let picture = if want_picture {
            let len = picture_len(context);
            Some(self.stream.picture(len, |ctx, seq| ToService::Present { ctx, seq, want_picture: true })?)
        } else {
            self.stream.flush()?;
            let ctx = self.stream.id;
            lock(&self.stream.client.connection)
                .send(&ToService::Present { ctx, seq: 0, want_picture: false })
                .map_err(|why| self.stream.lose(why))?;
            None
        };
        if !self.preserve {
            context.present_drawing_buffer();
        }
        Ok(picture)
    }

    /// The end of a frame whose picture is had later from [`Remote::collect`],
    /// so that the page makes its next frame meanwhile. The one before must
    /// have been collected.
    pub fn present_late(&self, context: &mut Context) -> DeviceResult {
        self.ask_late(context, |ctx, seq| ToService::Present { ctx, seq, want_picture: true })?;
        if !self.preserve {
            context.present_drawing_buffer();
        }
        Ok(())
    }

    /// Asks for the picture of a frame that was presented without, and that
    /// nothing was drawn after. It is had from [`Remote::collect`] too.
    pub fn picture_late(&self, context: &Context) -> DeviceResult {
        self.ask_late(context, |ctx, seq| ToService::Picture { ctx, seq })
    }

    fn ask_late(&self, context: &Context, question: impl FnOnce(u32, u32) -> ToService<'static>) -> DeviceResult {
        self.stream.flush()?;
        let (ctx, len) = (self.stream.id, picture_len(context));
        let mut flight = lock(&self.stream.flight);
        if flight.is_some() {
            return Err(self.stream.lose(Lost::Refused));
        }
        let seq = lock(&self.stream.client.connection)
            .ask_late(|seq| question(ctx, seq))
            .map_err(|why| self.stream.lose(why))?;
        *flight = Some((seq, len));
        Ok(())
    }

    /// Looks whether the service or its process gave the context up, which it
    /// says without being asked, and returns what [`Remote::lost`] then does.
    /// Never waits.
    pub fn check(&self) -> Option<Lost> {
        if self.lost().is_none() {
            let mut c = lock(&self.stream.client.connection);
            if c.dead.is_none() {
                // (An error has told every context.)
                let _ = c.drain();
            }
        }
        self.lost()
    }

    /// Whether a picture of [`Remote::present_late`] is still to be collected.
    pub fn in_flight(&self) -> bool {
        lock(&self.stream.flight).is_some()
    }

    /// The picture of [`Remote::present_late`], with the size the buffer had
    /// then. None: there is none, or it is not here yet.
    pub fn collect(&self, patience: Patience) -> DeviceResult<Option<Vec<u8>>> {
        self.stream.alive()?;
        let mut flight = lock(&self.stream.flight);
        let Some((seq, len)) = *flight else { return Ok(None) };
        let mut c = lock(&self.stream.client.connection);
        let Some(answered) = c.collect(seq, patience).map_err(|why| self.stream.lose(why))? else { return Ok(None) };
        *flight = None;
        self.stream.unpack(&mut c, answered, len).map(Some)
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        let ctx = self.stream.id;
        let flight = lock(&self.stream.flight).take();
        let mut c = lock(&self.stream.client.connection);
        if let Some((seq, _)) = flight {
            if matches!(c.late.remove(&seq), Some(Late::Asked)) {
                c.late.insert(seq, Late::Unwanted);
            }
        }
        if c.contexts.remove(&ctx).is_some() {
            let _ = c.send(&ToService::Close { ctx });
        }
        // The device may outlive the handle; it has nobody to talk to.
        let _ = self.stream.flag.set(Lost::Reset);
    }
}

/// The device of a remote context in the renderer: the commands themselves go
/// through [`Remote::execute`], so only questions do anything here.
struct Proxy {
    stream: Arc<Stream>,
    float_linear: bool,
    float_blend: bool,
}

impl std::fmt::Debug for Proxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Proxy({})", self.stream.id)
    }
}

impl Device for Proxy {
    fn wants_data(&self) -> bool {
        false
    }
    fn float_linear(&self) -> bool {
        self.float_linear
    }
    fn float_blend(&self) -> bool {
        self.float_blend
    }
    fn drawing_buffer(&mut self, _: &Context) -> DeviceResult {
        self.stream.alive()
    }
    fn tex_level(&mut self, _: &Context, _: Image, _: Option<Pixels>) -> DeviceResult {
        self.stream.alive()
    }
    fn tex_storage(&mut self, _: &Context, _: u32) -> DeviceResult {
        self.stream.alive()
    }
    fn tex_region(&mut self, _: &Context, _: Image, _: [u32; 3], _: [u32; 3], _: Pixels) -> DeviceResult {
        self.stream.alive()
    }
    fn tex_copy(&mut self, _: &Context, _: Image, _: [u32; 3], _: [i32; 4]) -> DeviceResult {
        self.stream.alive()
    }
    fn mipmap(&mut self, _: &Context, _: u32) -> DeviceResult {
        self.stream.alive()
    }
    fn renderbuffer(&mut self, _: &Context, _: u32) -> DeviceResult {
        self.stream.alive()
    }
    fn buffer(&mut self, _: &Context, _: u32, _: std::ops::Range<usize>, _: bool) -> DeviceResult {
        self.stream.alive()
    }
    fn clear(&mut self, _: &Context, _: u32) -> DeviceResult {
        self.stream.alive()
    }
    fn clear_color(&mut self, _: &Context, _: usize, _: [f64; 4], _: u8) -> DeviceResult {
        self.stream.alive()
    }
    fn draw(&mut self, _: &Context, _: &DrawCall) -> DeviceResult {
        self.stream.alive()
    }
    fn blit(&mut self, _: &Context, _: [i32; 4], _: [i32; 4], _: u32, _: u32) -> DeviceResult {
        self.stream.alive()
    }
    fn read(&mut self, _: &Context, rect: [i32; 4], wide: bool) -> DeviceResult<Vec<u8>> {
        let pixels = (rect[2].max(0) as usize).saturating_mul(rect[3].max(0) as usize);
        let len = pixels.saturating_mul(if wide { 16 } else { 4 });
        self.stream.data(len, |ctx, seq| ToService::Read { ctx, seq, rect, wide })
    }
    fn picture(&mut self, context: &Context) -> DeviceResult<Vec<u8>> {
        self.stream.picture(picture_len(context), |ctx, seq| ToService::Picture { ctx, seq })
    }
    fn feedback(&mut self, _: &Context, buffer: u32, range: std::ops::Range<usize>) -> DeviceResult<Vec<u8>> {
        let (Ok(start), Ok(end)) = (u32::try_from(range.start), u32::try_from(range.end)) else {
            return Err(Lost::Refused);
        };
        self.stream.data(range.len(), |ctx, seq| ToService::Feedback { ctx, seq, buffer, start, end })
    }
    fn samples_passed(&mut self) -> DeviceResult<u64> {
        let bytes = self.stream.data(8, |ctx, seq| ToService::Samples { ctx, seq })?;
        Ok(u64::from_le_bytes(bytes.try_into().map_err(|_| Lost::Refused)?))
    }
    fn release(&mut self, _: crate::device::Resource) -> DeviceResult {
        // The service sees the same command and releases its own storage.
        Ok(())
    }
    fn sweep(&mut self, _: &Context) {}
}
