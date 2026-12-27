//! Traces: the commands of one context in a file, to run them again.
//!
//! A file is a comment line, a magic number and records: first the creation of
//! the context, then batches of commands (see [`crate::wire`]), resizes and
//! frame ends. Only commands that change state are kept. Object ids and uniform
//! locations are counters of the context, and only such commands move them, so
//! a replay hands out the same ones.
//!
//! A trace holds what the page drew with: shader text, pictures, geometry.
use crate::command::Command;
use crate::wire::{Batch, BatchWriter, WireError};
use crate::{Context, Result as GlResult};
use std::io::Write;

/// Largest trace file.
pub const MAX_TRACE_BYTES: u64 = 256 * 1024 * 1024;
/// A batch is written out when it reaches this size.
const FLUSH_BYTES: usize = 4 * 1024 * 1024;
const COMMENT: &[u8] = b"# RabbitHole WebGL trace. It may hold page content (shaders, pictures, geometry): keep it private.\n";
const MAGIC: &[u8; 4] = b"RHWT";
const VERSION: u16 = 1;

const CREATE: u8 = 1;
const BATCH: u8 = 2;
const RESIZE: u8 = 3;
const PRESENT: u8 = 4;

/// How the traced context was made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Create {
    pub width: u32,
    pub height: u32,
    /// 1 or 2: WebGL 1 or WebGL 2.
    pub version: u8,
    pub alpha: bool,
    pub depth: bool,
    pub stencil: bool,
    pub premultiplied: bool,
    pub preserve: bool,
}

impl Create {
    /// A software context set up as the traced one was.
    pub fn context(&self) -> GlResult<Context> {
        let mut context = match self.version {
            2 => Context::new_webgl2(self.width, self.height)?,
            _ => Context::new(self.width, self.height)?,
        };
        self.set_channels(&mut context);
        Ok(context)
    }
    /// The planes the traced drawing buffer had, on a new context.
    pub fn set_channels(&self, context: &mut Context) {
        context.set_alpha_channel(self.alpha);
        context.set_depth_channel(self.depth);
        context.set_stencil_channel(self.stencil);
    }
}

/// Records one context. It stops at the size limit, or at the first failed
/// write or command it cannot hold: what is in the file is always a prefix of
/// what happened.
pub struct Recorder<W: Write> {
    out: W,
    batch: BatchWriter,
    written: u64,
    limit: u64,
    stopped: bool,
}

impl<W: Write> std::fmt::Debug for Recorder<W> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Recorder").field("written", &self.written).field("stopped", &self.stopped).finish()
    }
}

impl<W: Write> Recorder<W> {
    pub fn new(out: W, create: &Create) -> Self {
        Self::with_limit(out, create, MAX_TRACE_BYTES)
    }

    pub fn with_limit(out: W, create: &Create, limit: u64) -> Self {
        let mut recorder = Self { out, batch: BatchWriter::new(), written: 0, limit, stopped: false };
        let mut head = COMMENT.to_vec();
        head.extend_from_slice(MAGIC);
        head.extend_from_slice(&VERSION.to_le_bytes());
        head.push(CREATE);
        head.extend_from_slice(&create.width.to_le_bytes());
        head.extend_from_slice(&create.height.to_le_bytes());
        head.push(create.version);
        head.extend([create.alpha, create.depth, create.stencil, create.premultiplied, create.preserve].map(u8::from));
        recorder.write(&[&head]);
        recorder
    }

    fn write(&mut self, parts: &[&[u8]]) {
        if self.stopped {
            return;
        }
        let size: u64 = parts.iter().map(|p| p.len() as u64).sum();
        if size > self.limit.saturating_sub(self.written) || parts.iter().any(|p| self.out.write_all(p).is_err()) {
            self.stopped = true;
            return;
        }
        self.written += size;
    }

    fn write_batch(&mut self) {
        if self.batch.is_empty() {
            return;
        }
        let (commands, payload) = self.batch.finish();
        let mut head = [BATCH; 9];
        head[1..5].copy_from_slice(&(commands.len() as u32).to_le_bytes());
        head[5..9].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        self.write(&[&head, &commands, &payload]);
    }

    /// Call before the command runs, in execution order. Commands that change
    /// nothing are ignored; one that will fail is kept.
    pub fn command(&mut self, command: &Command) {
        if self.stopped || !command.changes_state() {
            return;
        }
        if let Err(error) = self.batch.push(command) {
            // The batch may only be full.
            self.write_batch();
            if error != WireError::TooLarge || self.batch.push(command).is_err() {
                self.stopped = true;
                return;
            }
        }
        if self.batch.len() >= FLUSH_BYTES {
            self.write_batch();
        }
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        self.write_batch();
        let mut record = [RESIZE; 9];
        record[1..5].copy_from_slice(&width.to_le_bytes());
        record[5..9].copy_from_slice(&height.to_le_bytes());
        self.write(&[&record]);
    }

    /// The end of a frame: the picture was handed to the page's compositor.
    pub fn present(&mut self) {
        self.write_batch();
        self.write(&[&[PRESENT]]);
        if self.out.flush().is_err() {
            self.stopped = true;
        }
    }
}

impl<W: Write> Drop for Recorder<W> {
    fn drop(&mut self) {
        self.write_batch();
        let _ = self.out.flush();
    }
}

/// What can be wrong with a trace file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceError {
    /// Not a trace of this version.
    Header,
    /// The file ends inside a record.
    Truncated,
    /// An unknown record.
    Record(u8),
    Wire(WireError),
}
impl std::fmt::Display for TraceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for TraceError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Record<'a> {
    Batch { commands: &'a [u8], payload: &'a [u8] },
    Resize { width: u32, height: u32 },
    Present,
}

/// A trace read from memory. The file is as hostile as any input.
#[derive(Debug)]
pub struct Trace<'a> {
    pub create: Create,
    rest: &'a [u8],
}

fn take<'a>(bytes: &mut &'a [u8], n: usize) -> std::result::Result<&'a [u8], TraceError> {
    if n > bytes.len() {
        return Err(TraceError::Truncated);
    }
    let (head, tail) = bytes.split_at(n);
    *bytes = tail;
    Ok(head)
}

fn word(bytes: &mut &[u8]) -> std::result::Result<u32, TraceError> {
    Ok(u32::from_le_bytes(take(bytes, 4)?.try_into().map_err(|_| TraceError::Truncated)?))
}

impl<'a> Trace<'a> {
    pub fn parse(mut bytes: &'a [u8]) -> std::result::Result<Self, TraceError> {
        while bytes.first() == Some(&b'#') {
            let end = bytes.iter().position(|&b| b == b'\n').ok_or(TraceError::Header)?;
            bytes = &bytes[end + 1..];
        }
        if take(&mut bytes, 4)? != MAGIC || take(&mut bytes, 2)? != VERSION.to_le_bytes() || take(&mut bytes, 1)? != [CREATE] {
            return Err(TraceError::Header);
        }
        let (width, height) = (word(&mut bytes)?, word(&mut bytes)?);
        let fields = take(&mut bytes, 6)?;
        if !matches!(fields[0], 1 | 2) || fields[1..].iter().any(|&f| f > 1) {
            return Err(TraceError::Header);
        }
        let [alpha, depth, stencil, premultiplied, preserve] = std::array::from_fn(|i| fields[i + 1] == 1);
        let create = Create { width, height, version: fields[0], alpha, depth, stencil, premultiplied, preserve };
        Ok(Self { create, rest: bytes })
    }

    /// The next record; None at the end.
    pub fn next_record(&mut self) -> std::result::Result<Option<Record<'a>>, TraceError> {
        if self.rest.is_empty() {
            return Ok(None);
        }
        self.record().map(Some)
    }

    fn record(&mut self) -> std::result::Result<Record<'a>, TraceError> {
        let bytes = &mut self.rest;
        Ok(match take(bytes, 1)?[0] {
            BATCH => {
                let (commands, payload) = (word(bytes)? as usize, word(bytes)? as usize);
                Record::Batch { commands: take(bytes, commands)?, payload: take(bytes, payload)? }
            }
            RESIZE => Record::Resize { width: word(bytes)?, height: word(bytes)? },
            PRESENT => Record::Present,
            other => return Err(TraceError::Record(other)),
        })
    }

    /// Runs the trace on `context`, calling `frame` at every frame end while
    /// the frame's picture is in the drawing buffer. GL errors are part of
    /// what was recorded and are ignored.
    pub fn replay(mut self, context: &mut Context, mut frame: impl FnMut(&mut Context)) -> std::result::Result<(), TraceError> {
        while let Some(record) = self.next() {
            match record? {
                Record::Batch { commands, payload } => {
                    for command in Batch::new(commands, Some(&payload)).map_err(TraceError::Wire)? {
                        let _ = command.map_err(TraceError::Wire)?.execute(context, self.create.alpha);
                    }
                }
                Record::Resize { width, height } => {
                    let _ = context.resize(width, height);
                }
                Record::Present => {
                    frame(context);
                    if self.create.preserve {
                        context.sweep_device();
                    } else {
                        context.present_drawing_buffer();
                    }
                }
            }
        }
        Ok(())
    }
}

impl<'a> Iterator for Trace<'a> {
    type Item = std::result::Result<Record<'a>, TraceError>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.rest.is_empty() {
            return None;
        }
        let record = self.record();
        if record.is_err() {
            self.rest = &[];
        }
        Some(record)
    }
}

#[cfg(test)]
#[path = "trace_tests.rs"]
mod tests;
