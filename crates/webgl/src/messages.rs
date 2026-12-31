//! What the renderer ([`crate::client`]) and the GPU process
//! ([`crate::service`]) say to each other, and the connection they say it over.
//!
//! A message is a `u8` kind and its fields, little endian. The connection keeps
//! message boundaries; the application supplies it over its socket.
//!
//! Renderer to service. `ctx` is chosen by the client, each larger than the
//! last. A message with `seq` is a question (`Present` only with
//! `want_picture`): it gets exactly one answer with the same `seq`.
//! `Create`, `Batch`, `Resize`, `Present`, `Read`, `Picture`, `Feedback`,
//! `Samples`, `Release`, `Close`.
//!
//! Service to renderer: `Created`, `Data`, `Shared` (a picture in a shared
//! block), `Failed` (answers), `Lost` (unasked, at most once per context) and
//! `Progress` (unasked): after a command of a batch, when the service has been
//! silent for half a second, so that a client behind a long queue knows it is
//! at work.
//!
//! A batch carries the commands in the form of [`crate::wire`] and one hash of
//! what the client's context answered to them: per command the error code (0 if
//! none) and the number returned, which for a state command is the id it
//! created. The service computes the same from its own context; any difference
//! means the two no longer agree, and the context is lost. This is eight bytes
//! per batch instead of a result per command; which command differed is of no
//! use to anyone, since nothing can be repaired.
use crate::command::Reply;
use crate::device::Lost;
use crate::trace::Create;
use std::sync::Arc;
use std::time::Instant;

/// Largest message to the service: one upload of [`MAX_UPLOAD_BYTES`] and the
/// commands collected before it.
pub const MAX_TO_SERVICE: usize = 56 * 1024 * 1024;
/// Largest message to the client: the widest `readPixels` of the largest buffer.
pub const MAX_TO_CLIENT: usize = crate::MAX_PIXELS * 16 + 64;
/// Largest buffer or texture data of one command on this path.
pub const MAX_UPLOAD_BYTES: usize = 48 * 1024 * 1024;
/// Picture slots per context.
pub const SLOTS: usize = 2;
/// How long a message may be under way. A service that hangs ends sooner, by
/// its watchdog, and its end closes the connection.
pub const HALF_SENT: std::time::Duration = std::time::Duration::from_secs(60);
/// The time, which tests can set.
pub(crate) type Clock = Arc<dyn Fn() -> Instant + Send + Sync>;
/// `CONTEXT_LOST_WEBGL`.
pub(crate) const CONTEXT_LOST: u32 = 0x9242;

/// Memory both processes see: written by the service, only read by the client.
pub trait Block: Send + Sync + std::fmt::Debug {
    fn len(&self) -> usize;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Copies `data` to the start; false if it does not fit or cannot be written.
    fn write(&self, data: &[u8]) -> bool;
    /// Fills `to` from the start; false if the block is shorter.
    fn read(&self, to: &mut [u8]) -> bool;
    /// For the transport that made it, to find its descriptor again.
    fn as_any(&self) -> &dyn std::any::Any;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportError {
    Closed,
    /// The deadline passed. Of a message being sent nothing has gone.
    Timeout,
    /// A message over the limit, or one that is not a message.
    Malformed,
}

#[derive(Debug)]
pub struct Received {
    pub bytes: Vec<u8>,
    /// The block sent with the message, mapped for reading.
    pub block: Option<Arc<dyn Block>>,
}

/// One end of a connection.
pub trait Transport: Send {
    /// Sends one message, with a block's descriptor if given: whole, or with
    /// `Timeout` not at all. `deadline` is for its first byte. A message that
    /// has begun has [`HALF_SENT`] to end: a service busy with long commands
    /// reads nothing meanwhile, and a large message does not fit in a socket's
    /// buffer. A transport that sent part of it and no more closes itself.
    fn send(&mut self, message: &[u8], block: Option<&Arc<dyn Block>>, deadline: Instant) -> Result<(), TransportError>;
    /// The next message, of at most `limit` bytes (checked before memory is
    /// had for it). `None` waits for ever; a deadline that has passed only
    /// takes what is already there.
    fn receive(&mut self, limit: usize, deadline: Option<Instant>) -> Result<Received, TransportError>;
    /// A new shared block of `len` bytes (the service's side only).
    fn create_block(&mut self, len: usize) -> Option<Arc<dyn Block>>;
    fn shut_down(&mut self);
}

/// The running hash of the answers to the commands of a batch (FNV-1a).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Outcome(u64);

impl Default for Outcome {
    fn default() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
}
impl Outcome {
    pub(crate) fn add(&mut self, result: &Result<Reply, u32>) {
        let (code, number) = match result {
            Ok(Reply::Number(n)) => (0, n.to_bits()),
            Ok(_) => (0, 0),
            Err(code) => (*code, 0),
        };
        for byte in code.to_le_bytes().into_iter().chain(number.to_le_bytes()) {
            self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
        }
    }
    pub(crate) fn value(self) -> u64 {
        self.0
    }
}

pub(crate) fn lost_byte(why: Lost) -> u8 {
    match why {
        Lost::Reset => 0,
        Lost::Memory => 1,
        Lost::Refused => 2,
        Lost::Timeout => 3,
    }
}
fn lost_from(byte: u8) -> Option<Lost> {
    Some(match byte {
        0 => Lost::Reset,
        1 => Lost::Memory,
        2 => Lost::Refused,
        3 => Lost::Timeout,
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ToService<'a> {
    Create { seq: u32, ctx: u32, create: Create },
    Batch { ctx: u32, outcome: u64, commands: &'a [u8], payload: &'a [u8] },
    Resize { ctx: u32, width: u32, height: u32 },
    Present { ctx: u32, seq: u32, want_picture: bool },
    Read { ctx: u32, seq: u32, rect: [i32; 4], wide: bool },
    Picture { ctx: u32, seq: u32 },
    Feedback { ctx: u32, seq: u32, buffer: u32, start: u32, end: u32 },
    Samples { ctx: u32, seq: u32 },
    Release { ctx: u32, slot: u8 },
    Close { ctx: u32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToClient<'a> {
    /// `refusal`: 0 none, 1 over budget, 2 it could not be made. `float_linear`:
    /// the device filters float textures.
    Created { seq: u32, refusal: u8, float_linear: bool, float_blend: bool },
    Data { seq: u32, bytes: &'a [u8] },
    /// `len` bytes of picture in `slot`; `new_block` comes with the slot's block.
    Shared { seq: u32, slot: u8, len: u32, new_block: bool },
    Failed { seq: u32, why: Lost },
    Lost { ctx: u32, why: Lost },
    Progress,
}

struct Put(Vec<u8>);
impl Put {
    fn new(kind: u8) -> Self {
        Self(vec![kind])
    }
    fn u8(mut self, v: u8) -> Self {
        self.0.push(v);
        self
    }
    fn u32(mut self, v: u32) -> Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn u64(mut self, v: u64) -> Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn bytes(mut self, v: &[u8]) -> Self {
        self.0.reserve_exact(v.len());
        self.0.extend_from_slice(v);
        self
    }
}

struct Get<'a>(&'a [u8]);
impl<'a> Get<'a> {
    fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        if n > self.0.len() {
            return None;
        }
        let (head, tail) = self.0.split_at(n);
        self.0 = tail;
        Some(head)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.bytes(1)?[0])
    }
    fn flag(&mut self) -> Option<bool> {
        match self.u8()? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.bytes(4)?.try_into().ok()?))
    }
    fn i32(&mut self) -> Option<i32> {
        Some(self.u32()? as i32)
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.bytes(8)?.try_into().ok()?))
    }
    fn rest(&mut self) -> &'a [u8] {
        std::mem::take(&mut self.0)
    }
}

impl<'a> ToService<'a> {
    pub(crate) fn encode(&self) -> Vec<u8> {
        match *self {
            Self::Create { seq, ctx, create: c } => Put::new(1)
                .u32(seq)
                .u32(ctx)
                .u32(c.width)
                .u32(c.height)
                .u8(c.version)
                .u8(c.alpha.into())
                .u8(c.depth.into())
                .u8(c.stencil.into())
                .u8(c.premultiplied.into())
                .u8(c.preserve.into()),
            Self::Batch { ctx, outcome, commands, payload } => {
                Put::new(2).u32(ctx).u64(outcome).u32(commands.len() as u32).bytes(commands).bytes(payload)
            }
            Self::Resize { ctx, width, height } => Put::new(3).u32(ctx).u32(width).u32(height),
            Self::Present { ctx, seq, want_picture } => Put::new(4).u32(ctx).u32(seq).u8(want_picture.into()),
            Self::Read { ctx, seq, rect, wide } => {
                rect.iter().fold(Put::new(5).u32(ctx).u32(seq), |p, &v| p.u32(v as u32)).u8(wide.into())
            }
            Self::Picture { ctx, seq } => Put::new(6).u32(ctx).u32(seq),
            Self::Feedback { ctx, seq, buffer, start, end } => Put::new(7).u32(ctx).u32(seq).u32(buffer).u32(start).u32(end),
            Self::Samples { ctx, seq } => Put::new(8).u32(ctx).u32(seq),
            Self::Release { ctx, slot } => Put::new(9).u32(ctx).u8(slot),
            Self::Close { ctx } => Put::new(10).u32(ctx),
        }
        .0
    }

    /// `None` for anything that is not exactly one message.
    pub(crate) fn decode(bytes: &'a [u8]) -> Option<Self> {
        let mut g = Get(bytes);
        let message = match g.u8()? {
            1 => {
                let (seq, ctx) = (g.u32()?, g.u32()?);
                let (width, height, version) = (g.u32()?, g.u32()?, g.u8()?);
                if !matches!(version, 1 | 2) {
                    return None;
                }
                let create = Create {
                    width,
                    height,
                    version,
                    alpha: g.flag()?,
                    depth: g.flag()?,
                    stencil: g.flag()?,
                    premultiplied: g.flag()?,
                    preserve: g.flag()?,
                };
                Self::Create { seq, ctx, create }
            }
            2 => {
                let (ctx, outcome, len) = (g.u32()?, g.u64()?, g.u32()?);
                let commands = g.bytes(len as usize)?;
                Self::Batch { ctx, outcome, commands, payload: g.rest() }
            }
            3 => Self::Resize { ctx: g.u32()?, width: g.u32()?, height: g.u32()? },
            4 => Self::Present { ctx: g.u32()?, seq: g.u32()?, want_picture: g.flag()? },
            5 => Self::Read { ctx: g.u32()?, seq: g.u32()?, rect: [g.i32()?, g.i32()?, g.i32()?, g.i32()?], wide: g.flag()? },
            6 => Self::Picture { ctx: g.u32()?, seq: g.u32()? },
            7 => Self::Feedback { ctx: g.u32()?, seq: g.u32()?, buffer: g.u32()?, start: g.u32()?, end: g.u32()? },
            8 => Self::Samples { ctx: g.u32()?, seq: g.u32()? },
            9 => Self::Release { ctx: g.u32()?, slot: g.u8()? },
            10 => Self::Close { ctx: g.u32()? },
            _ => return None,
        };
        g.0.is_empty().then_some(message)
    }
}

impl<'a> ToClient<'a> {
    pub(crate) fn encode(&self) -> Vec<u8> {
        match *self {
            Self::Created { seq, refusal, float_linear, float_blend } => Put::new(1).u32(seq).u8(refusal).u8(float_linear.into()).u8(float_blend.into()),
            Self::Data { seq, bytes } => Put::new(2).u32(seq).bytes(bytes),
            Self::Shared { seq, slot, len, new_block } => Put::new(3).u32(seq).u8(slot).u32(len).u8(new_block.into()),
            Self::Failed { seq, why } => Put::new(4).u32(seq).u8(lost_byte(why)),
            Self::Lost { ctx, why } => Put::new(5).u32(ctx).u8(lost_byte(why)),
            Self::Progress => Put::new(6),
        }
        .0
    }

    pub(crate) fn decode(bytes: &'a [u8]) -> Option<Self> {
        let mut g = Get(bytes);
        let message = match g.u8()? {
            1 => Self::Created { seq: g.u32()?, refusal: g.u8()?, float_linear: g.flag()?, float_blend: g.flag()? },
            2 => Self::Data { seq: g.u32()?, bytes: g.rest() },
            3 => Self::Shared { seq: g.u32()?, slot: g.u8()?, len: g.u32()?, new_block: g.flag()? },
            4 => Self::Failed { seq: g.u32()?, why: lost_from(g.u8()?)? },
            5 => Self::Lost { ctx: g.u32()?, why: lost_from(g.u8()?)? },
            6 => Self::Progress,
            _ => return None,
        };
        g.0.is_empty().then_some(message)
    }
}
