//! The browser's half of video and audio for renderer processes (see
//! docs/multiprocess.md, "Frames and shared memory" and "Audio").
//!
//! Video: the browser grants capacity to each stream and keeps its latest
//! complete RGBA picture for compositing. Linux uses read-only mappings;
//! macOS assembles chunks in browser-owned allocations. The last display
//! lease returns the slot to the renderer.
//!
//! Audio: a renderer sends PCM (`ToBrowser::AudioData`) for a stream the
//! browser opened on a real output device. A thread per stream feeds the
//! device and returns credits as it consumes the data.

use std::collections::VecDeque;
#[cfg(any(target_os = "linux", windows))]
use super::OwnedFd;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard};

use super::protocol::{AudioFormat, RpcReply, ToRenderer, AUDIO_QUEUE_SECS};
#[cfg(any(target_os = "linux", windows))]
use super::shm::SharedBuffer;
#[cfg(target_os = "macos")]
use super::pixel_chunks::{ChunkBudget, ChunkGrant, FramePixels, VideoPixels};
use super::wire::to_bytes;
use crate::gui::content::{PictureSource, RemoteVideo};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Video streams a tab may have at once (the oldest is dropped).
const MAX_VIDEO_STREAMS: usize = 4;
/// Mapped picture buffers kept per stream (a renderer uses at most three).
const MAX_VIDEO_MAPPED: usize = 6;
/// Picture buffer ids are unique across the browser.
static NEXT_VIDEO_BUFFER: AtomicU32 = AtomicU32::new(1);
/// Bytes of mapped video pictures per renderer process.
pub(super) const MAX_VIDEO_PROCESS_BYTES: usize = 384 * 1024 * 1024;

/// A mapped picture buffer; it counts against the process's video bytes
/// until the last reference is gone.
#[cfg(any(target_os = "linux", windows))]
struct Mapped {
    buf: SharedBuffer,
    counter: Arc<AtomicUsize>,
}

#[cfg(any(target_os = "linux", windows))]
impl Drop for Mapped {
    fn drop(&mut self) {
        self.counter.fetch_sub(self.buf.len(), Ordering::Relaxed);
    }
}

/// The picture shown by a stream; dropping it returns the buffer.
#[cfg(target_os = "linux")]
struct Lease {
    mapped: Arc<Mapped>,
    release: Arc<dyn Fn() + Send + Sync>,
}

#[cfg(target_os = "linux")]
impl PictureSource for Lease {
    fn bytes(&self) -> &[u8] {
        self.mapped.buf.as_bytes()
    }
}

#[cfg(target_os = "linux")]
impl Drop for Lease {
    fn drop(&mut self) {
        (self.release)();
    }
}

// Sending Release can immediately make the producer reuse the same credit.
// Rust drops fields in declaration order: first return the storage to the
// grant, then notify the renderer that the credit is available again.
#[cfg(any(target_os = "macos", windows))]
pub(super) struct DisplayLease<T> {
    image: T,
    _release: ReturnCredit,
}

#[cfg(any(target_os = "macos", windows))]
struct ReturnCredit(Arc<dyn Fn() + Send + Sync>);

#[cfg(any(target_os = "macos", windows))]
impl Drop for ReturnCredit {
    fn drop(&mut self) { (self.0)(); }
}

#[cfg(any(target_os = "macos", windows))]
impl<T> DisplayLease<T> {
    pub fn new(image: T, release: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self { image, _release: ReturnCredit(release) }
    }
}

#[cfg(target_os = "macos")]
impl crate::gui::content::PixelSource for DisplayLease<FramePixels> {
    fn pixels(&self) -> &[u32] { self.image.as_slice() }
}

#[cfg(target_os = "macos")]
impl PictureSource for DisplayLease<VideoPixels> {
    fn bytes(&self) -> &[u8] { self.image.as_slice() }
}

#[cfg(windows)]
impl crate::gui::content::PixelSource for DisplayLease<super::shm::Snapshot> {
    fn pixels(&self) -> &[u32] { self.image.as_slice_u32() }
}

#[cfg(windows)]
impl PictureSource for DisplayLease<super::shm::Snapshot> {
    fn bytes(&self) -> &[u8] { self.image.as_bytes() }
}

/// One video stream of a tab.
pub(super) struct VideoRx {
    pub remote: Arc<RemoteVideo>,
    #[cfg(any(target_os = "linux", windows))]
    buffers: Mutex<Vec<(u32, Arc<Mapped>)>>,
    #[cfg(target_os = "macos")]
    buffers: Mutex<Vec<(u32, ChunkGrant<u8>)>>,
    /// Pictures received (diagnostics and tests).
    received: AtomicUsize,
}

/// The video streams of one tab.
#[derive(Default)]
pub(super) struct VideoStreams(Mutex<Vec<(u32, Arc<VideoRx>)>>);

impl VideoStreams {
    /// Pictures received over all the tab's streams.
    #[cfg(test)]
    pub fn pictures(&self) -> usize {
        lock(&self.0).iter().map(|(_, rx)| rx.received.load(Ordering::Relaxed)).sum()
    }

    /// The renderer freed `buffer` of `stream`.
    pub fn free(&self, stream: u32, buffer: u32) {
        let rx = lock(&self.0).iter().find(|(id, _)| *id == stream).map(|(_, rx)| rx.clone());
        if let Some(rx) = rx {
            lock(&rx.buffers).retain(|(id, _)| *id != buffer);
        }
    }

    #[cfg(target_os = "macos")]
    pub fn push_chunk(&self, stream: u32, buffer: u32, total: usize, offset: usize, data: &[u8]) -> bool {
        let streams = lock(&self.0);
        let Some((_, rx)) = streams.iter().find(|(id, _)| *id == stream) else { return false };
        let mut buffers = lock(&rx.buffers);
        buffers.iter_mut().find(|(id, _)| *id == buffer).is_some_and(|(_, grant)| grant.push(total, offset, data))
    }

    pub fn get_or_create(&self, stream: u32) -> Arc<VideoRx> {
        let mut streams = lock(&self.0);
        if let Some(at) = streams.iter().position(|(id, _)| *id == stream) {
            let item = streams.remove(at);
            streams.push(item.clone());
            return item.1;
        }
        let rx = Arc::new(VideoRx { remote: Arc::new(RemoteVideo::new()), buffers: Mutex::new(Vec::new()), received: AtomicUsize::new(0) });
        streams.push((stream, rx.clone()));
        if streams.len() > MAX_VIDEO_STREAMS {
            streams.remove(0);
        }
        rx
    }
}

impl VideoRx {
    /// Create a picture buffer of `len` bytes for this stream (the browser
    /// sizes and seals it, keeps a read-only mapping that counts against
    /// `process_bytes`) and return its id and the descriptor for the renderer.
    /// Err: a protocol violation (a size no picture has, or more buffers than
    /// a renderer uses). Ok(None): refused, the process holds too much.
    #[cfg(any(target_os = "linux", windows))]
    pub fn grant(&self, process_bytes: &Arc<AtomicUsize>, len: usize) -> Result<Option<(u32, OwnedFd)>, ()> {
        if len == 0 || len % 4 != 0 || len > super::codec::MAX_VIDEO_BYTES {
            return Err(());
        }
        let mut buffers = lock(&self.buffers);
        if buffers.len() >= MAX_VIDEO_MAPPED {
            return Err(());
        }
        if process_bytes.load(Ordering::Relaxed).saturating_add(len) > MAX_VIDEO_PROCESS_BYTES {
            return Ok(None);
        }
        let Ok(buf) = SharedBuffer::create_for_peer(len) else { return Ok(None) };
        let Ok(fd) = buf.fd().try_clone_to_owned() else { return Ok(None) };
        process_bytes.fetch_add(buf.len(), Ordering::Relaxed);
        let id = NEXT_VIDEO_BUFFER.fetch_add(1, Ordering::Relaxed).max(1);
        buffers.push((id, Arc::new(Mapped { buf, counter: process_bytes.clone() })));
        Ok(Some((id, fd)))
    }

    #[cfg(target_os = "macos")]
    pub fn grant_credit(&self, budget: &ChunkBudget, len: usize) -> Result<Option<u32>, ()> {
        if len == 0 || len % 4 != 0 || len > super::codec::MAX_VIDEO_BYTES { return Err(()); }
        let mut buffers = lock(&self.buffers);
        if buffers.len() >= MAX_VIDEO_MAPPED { return Err(()); }
        let Some(grant) = ChunkGrant::new(budget, len) else { return Ok(None) };
        let id = NEXT_VIDEO_BUFFER.fetch_add(1, Ordering::Relaxed).max(1);
        buffers.push((id, grant));
        Ok(Some(id))
    }

    #[cfg(target_os = "macos")]
    pub fn receive(&self, buffer: u32, len: usize, size: (u32, u32), release: Arc<dyn Fn() + Send + Sync>) -> Result<bool, ()> {
        let bytes = (size.0 as usize).checked_mul(size.1 as usize).and_then(|n| n.checked_mul(4)).ok_or(())?;
        if len != bytes { return Err(()); }
        let mut buffers = lock(&self.buffers);
        let (_, grant) = buffers.iter_mut().find(|(id, _)| *id == buffer).ok_or(())?;
        let image = grant.finish(len).ok_or(())?;
        drop(buffers);
        let picture = Arc::new(DisplayLease::new(image, release));
        self.received.fetch_add(1, Ordering::Relaxed);
        Ok(self.remote.set(picture, size))
    }

    /// A picture arrived in `buffer` (`len` bytes announced). Err: a protocol
    /// violation (a buffer this stream was not granted, or a length beyond it).
    /// Ok(true): the UI must redraw.
    #[cfg(any(target_os = "linux", windows))]
    pub fn receive(&self, buffer: u32, len: usize, size: (u32, u32), release: Arc<dyn Fn() + Send + Sync>, #[cfg(windows)] snapshots: &super::shm::SnapshotBudget) -> Result<bool, ()> {
        let mapped = {
            let buffers = lock(&self.buffers);
            let Some((_, mapped)) = buffers.iter().find(|(id, _)| *id == buffer) else { return Err(()) };
            mapped.clone()
        };
        // The picture has to lie inside what the browser created.
        if len > mapped.buf.len() || len < (size.0 as usize) * (size.1 as usize) * 4 {
            return Err(());
        }
        #[cfg(windows)]
        let lease = Arc::new(DisplayLease::new(mapped.buf.snapshot(len, snapshots).ok_or(())?, release));
        #[cfg(target_os = "linux")]
        let lease: Arc<dyn PictureSource> = Arc::new(Lease { mapped, release });
        self.received.fetch_add(1, Ordering::Relaxed);
        Ok(self.remote.set(lease, size))
    }
}

// ------------------------------------------------------------------- audio

static NEXT_AUDIO_STREAM: AtomicU32 = AtomicU32::new(1);

/// An audio output opened for a renderer, fed by its own thread.
pub(super) struct AudioStream {
    pub id: u32,
    queue: Mutex<VecDeque<f32>>,
    channels: AtomicUsize,
    rate: AtomicU32,
    closed: AtomicBool,
}

impl AudioStream {
    /// Queue PCM from the renderer. False: a protocol violation (not a
    /// whole number of frames, more than the queue holds, or no format yet).
    pub fn push(&self, samples: Vec<f32>) -> bool {
        let channels = self.channels.load(Ordering::Acquire);
        let rate = self.rate.load(Ordering::Acquire);
        if channels == 0 || samples.len() % channels != 0 {
            return false;
        }
        let cap = (AUDIO_QUEUE_SECS * rate as f64) as usize * channels;
        let mut queue = lock(&self.queue);
        if queue.len() + samples.len() > cap {
            return false;
        }
        // The device must never see NaN or a huge value.
        queue.extend(samples.into_iter().map(|s| if s.is_finite() { s.clamp(-1.0, 1.0) } else { 0.0 }));
        true
    }

    /// Stop the thread; it closes the device and ends.
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
    }
}

/// Open the platform output for a renderer on a new thread that answers
/// call `reply_id`, then feeds the device until the stream is closed.
pub(super) fn open_audio(out: Sender<Option<Vec<u8>>>, reply_id: u64) -> Arc<AudioStream> {
    let stream = Arc::new(AudioStream {
        id: NEXT_AUDIO_STREAM.fetch_add(1, Ordering::Relaxed),
        queue: Mutex::new(VecDeque::new()),
        channels: AtomicUsize::new(0),
        rate: AtomicU32::new(0),
        closed: AtomicBool::new(false),
    });
    let thread_stream = stream.clone();
    let reply_out = out.clone();
    let spawned = std::thread::Builder::new().name("rabbithole-audio-out".into()).spawn(move || audio_thread(thread_stream, out, reply_id));
    if spawned.is_err() {
        let reply = RpcReply::Audio(Err("could not start the audio thread".into()));
        let _ = reply_out.send(Some(to_bytes(&ToRenderer::Reply { id: reply_id, payload: reply })));
    }
    stream
}

fn audio_thread(stream: Arc<AudioStream>, out: Sender<Option<Vec<u8>>>, reply_id: u64) {
    let reply = |payload: RpcReply| {
        if reply_id != 0 {
            let _ = out.send(Some(to_bytes(&ToRenderer::Reply { id: reply_id, payload })));
        }
    };
    let mut device = match rabbithole_engine::script::media_audio::open_platform_output() {
        Ok(device) => device,
        Err(e) => {
            reply(RpcReply::Audio(Err(e)));
            return;
        }
    };
    let (rate, channels) = (device.rate(), device.channels().clamp(1, 8));
    stream.rate.store(rate, Ordering::Release);
    stream.channels.store(channels, Ordering::Release);
    reply(RpcReply::Audio(Ok(AudioFormat { stream: stream.id, rate, channels: channels as u32, name: device.name().to_string(), latency_s: device.latency() as f32 })));
    let mut credit = 0u32;
    let mut buf: Vec<f32> = Vec::new();
    while !stream.closed.load(Ordering::SeqCst) {
        let frames = match device.wait() {
            Ok(n) => n.clamp(1, 16384),
            Err(_) => break,
        };
        buf.clear();
        {
            let mut queue = lock(&stream.queue);
            let take = (queue.len() / channels).min(frames) * channels;
            buf.extend(queue.drain(..take));
        }
        let real = (buf.len() / channels) as u32;
        // Underrun: the device gets silence; only real frames are credited.
        buf.resize(frames * channels, 0.0);
        if device.write(&buf).is_err() {
            break;
        }
        credit += real;
        // Credits go in batches of 10 ms, and at once when the queue ran dry
        // (so the renderer's figure of audio in flight never stays stale).
        if credit >= rate / 100 || (credit > 0 && (real as usize) < frames) {
            let msg = ToRenderer::AudioCredit { stream: stream.id, frames: credit, latency_s: device.latency() as f32 };
            if out.send(Some(to_bytes(&msg))).is_err() {
                break;
            }
            credit = 0;
        }
    }
    stream.closed.store(true, Ordering::SeqCst);
    lock(&stream.queue).clear();
}
