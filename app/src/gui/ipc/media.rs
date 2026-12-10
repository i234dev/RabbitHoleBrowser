//! The browser's half of video and audio for renderer processes (see
//! docs/multiprocess.md, "Frames and shared memory" and "Audio").
//!
//! Video: a renderer sends decoded pictures as RGBA in shared buffers
//! (`ToBrowser::VideoPicture`); each stream keeps the latest one, mapped
//! read-only, for the UI to composite, and gives a buffer back
//! (`ToRenderer::VideoRelease`) when its picture is no longer shown.
//!
//! Audio: a renderer sends PCM (`ToBrowser::AudioData`) for a stream the
//! browser opened on a real output device. A thread per stream feeds the
//! device and returns credits as it consumes the data.

use std::collections::VecDeque;
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard};

use super::protocol::{AudioFormat, RpcReply, ToRenderer, AUDIO_QUEUE_SECS};
use super::shm::SharedBuffer;
use super::wire::to_bytes;
use crate::gui::content::{PictureSource, RemoteVideo};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Video streams a tab may have at once (the oldest is dropped).
const MAX_VIDEO_STREAMS: usize = 4;
/// Mapped picture buffers kept per stream (a renderer uses at most three).
const MAX_VIDEO_MAPPED: usize = 6;
/// Bytes of mapped video pictures per renderer process.
pub(super) const MAX_VIDEO_PROCESS_BYTES: usize = 384 * 1024 * 1024;

/// A mapped picture buffer; it counts against the process's video bytes
/// until the last reference is gone.
struct Mapped {
    buf: SharedBuffer,
    counter: Arc<AtomicUsize>,
}

impl Drop for Mapped {
    fn drop(&mut self) {
        self.counter.fetch_sub(self.buf.len(), Ordering::Relaxed);
    }
}

/// The picture shown by a stream; dropping it returns the buffer.
struct Lease {
    mapped: Arc<Mapped>,
    release: Arc<dyn Fn() + Send + Sync>,
}

impl PictureSource for Lease {
    fn bytes(&self) -> &[u8] {
        self.mapped.buf.as_bytes()
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        (self.release)();
    }
}

/// One video stream of a tab.
pub(super) struct VideoRx {
    pub remote: Arc<RemoteVideo>,
    buffers: Mutex<Vec<(u32, Arc<Mapped>)>>,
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
    /// A picture arrived in `buffer` (`len` bytes, a descriptor attached the
    /// first time). Err: a protocol violation. Ok(true): the UI must redraw.
    pub fn receive(&self, process_bytes: &Arc<AtomicUsize>, fd: Option<OwnedFd>, buffer: u32, len: usize, size: (u32, u32), release: Arc<dyn Fn() + Send + Sync>) -> Result<bool, ()> {
        let mapped = match fd {
            Some(fd) => {
                if process_bytes.load(Ordering::Relaxed).saturating_add(len) > MAX_VIDEO_PROCESS_BYTES {
                    return Err(());
                }
                let buf = SharedBuffer::map_readonly(fd, len).map_err(|_| ())?;
                process_bytes.fetch_add(buf.len(), Ordering::Relaxed);
                let mapped = Arc::new(Mapped { buf, counter: process_bytes.clone() });
                let mut buffers = lock(&self.buffers);
                buffers.retain(|(id, _)| *id != buffer);
                buffers.push((buffer, mapped.clone()));
                if buffers.len() > MAX_VIDEO_MAPPED {
                    buffers.remove(0);
                }
                mapped
            }
            None => {
                let buffers = lock(&self.buffers);
                // Unknown buffer: nothing to show, nothing to release.
                let Some((_, mapped)) = buffers.iter().find(|(id, _)| *id == buffer) else { return Ok(false) };
                mapped.clone()
            }
        };
        // The announced length is what was mapped, which holds the picture.
        if mapped.buf.len() < (size.0 as usize) * (size.1 as usize) * 4 {
            return Err(());
        }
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
