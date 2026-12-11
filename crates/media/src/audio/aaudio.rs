//! Android output through AAudio (`libaaudio.so`, API 26+), loaded at run
//! time like `libmediandk` so the binary has no link-time dependency on it.
//! No manifest permission is needed to play audio.
//!
//! One shared-mode output stream, `FLOAT` samples (16-bit when the device
//! refuses them), two channels, the device's own sample rate. The
//! performance mode is `NONE`: the mixer compensates the reported latency
//! when it computes the media clock, so lip sync does not need a low-latency
//! (and power hungry) path, and a deeper buffer keeps the mixer thread (not
//! a real-time thread) from underrunning. Blocking writes pace the mixer
//! like the other backends. A disconnected device (headphones unplugged,
//! Bluetooth gone) reopens the stream on the spot; if that fails the error
//! goes to the mixer, which reopens the whole backend.

use super::Backend;
use libloading::Library;
use std::ffi::{c_int, c_long, c_void};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const AAUDIO_OK: i32 = 0;
const DIRECTION_OUTPUT: i32 = 0;
const FORMAT_PCM_I16: i32 = 1;
const FORMAT_PCM_FLOAT: i32 = 2;
const PERFORMANCE_MODE_NONE: i32 = 10;
const USAGE_MEDIA: i32 = 1;
const CONTENT_TYPE_MOVIE: i32 = 3;
const STATE_STARTED: i32 = 4;
const CLOCK_MONOTONIC: i32 = 1;
/// Frames the mixer is asked for per write (10 ms at the device rate).
const CHUNK_MS: u32 = 10;
/// Output buffer the stream is asked to hold (clamped to its capacity).
const BUFFER_MS: u32 = 60;
/// Longest a single blocking write may wait.
const WRITE_TIMEOUT_NS: i64 = 100_000_000;
/// A write that makes no progress for this long is an error.
const STALL_LIMIT: Duration = Duration::from_millis(1500);
/// Interval of the `about:media` window line.
const WINDOW: Duration = Duration::from_secs(10);

#[repr(C)]
struct Timespec {
    tv_sec: c_long,
    tv_nsec: c_long,
}

extern "C" {
    fn clock_gettime(clock: c_int, ts: *mut Timespec) -> c_int;
}

type Stream = c_void;
type Builder = c_void;

struct Api {
    _lib: Library,
    create_builder: unsafe extern "C" fn(*mut *mut Builder) -> i32,
    set_direction: unsafe extern "C" fn(*mut Builder, i32),
    set_format: unsafe extern "C" fn(*mut Builder, i32),
    set_channel_count: unsafe extern "C" fn(*mut Builder, i32),
    set_performance_mode: unsafe extern "C" fn(*mut Builder, i32),
    /// API 28.
    set_usage: Option<unsafe extern "C" fn(*mut Builder, i32)>,
    /// API 28.
    set_content_type: Option<unsafe extern "C" fn(*mut Builder, i32)>,
    open_stream: unsafe extern "C" fn(*mut Builder, *mut *mut Stream) -> i32,
    delete_builder: unsafe extern "C" fn(*mut Builder) -> i32,
    request_start: unsafe extern "C" fn(*mut Stream) -> i32,
    request_stop: unsafe extern "C" fn(*mut Stream) -> i32,
    close: unsafe extern "C" fn(*mut Stream) -> i32,
    write: unsafe extern "C" fn(*mut Stream, *const c_void, i32, i64) -> i32,
    get_sample_rate: unsafe extern "C" fn(*mut Stream) -> i32,
    get_channel_count: unsafe extern "C" fn(*mut Stream) -> i32,
    get_format: unsafe extern "C" fn(*mut Stream) -> i32,
    get_frames_written: unsafe extern "C" fn(*mut Stream) -> i64,
    get_frames_read: unsafe extern "C" fn(*mut Stream) -> i64,
    get_xrun_count: unsafe extern "C" fn(*mut Stream) -> i32,
    get_timestamp: unsafe extern "C" fn(*mut Stream, i32, *mut i64, *mut i64) -> i32,
    get_buffer_capacity: unsafe extern "C" fn(*mut Stream) -> i32,
    set_buffer_size: unsafe extern "C" fn(*mut Stream, i32) -> i32,
    get_state: unsafe extern "C" fn(*mut Stream) -> i32,
}

impl Api {
    fn load() -> Result<Api, String> {
        // SAFETY: loading a system library; the symbol types below match
        // the NDK `aaudio/AAudio.h` declarations.
        unsafe {
            let lib = Library::new("libaaudio.so").map_err(|e| e.to_string())?;
            macro_rules! sym {
                ($name:literal) => {
                    *lib.get(concat!($name, "\0").as_bytes()).map_err(|e| format!("{}: {e}", $name))?
                };
            }
            macro_rules! opt {
                ($name:literal) => {
                    lib.get(concat!($name, "\0").as_bytes()).ok().map(|s| *s)
                };
            }
            let api = Api {
                create_builder: sym!("AAudio_createStreamBuilder"),
                set_direction: sym!("AAudioStreamBuilder_setDirection"),
                set_format: sym!("AAudioStreamBuilder_setFormat"),
                set_channel_count: sym!("AAudioStreamBuilder_setChannelCount"),
                set_performance_mode: sym!("AAudioStreamBuilder_setPerformanceMode"),
                set_usage: opt!("AAudioStreamBuilder_setUsage"),
                set_content_type: opt!("AAudioStreamBuilder_setContentType"),
                open_stream: sym!("AAudioStreamBuilder_openStream"),
                delete_builder: sym!("AAudioStreamBuilder_delete"),
                request_start: sym!("AAudioStream_requestStart"),
                request_stop: sym!("AAudioStream_requestStop"),
                close: sym!("AAudioStream_close"),
                write: sym!("AAudioStream_write"),
                get_sample_rate: sym!("AAudioStream_getSampleRate"),
                get_channel_count: sym!("AAudioStream_getChannelCount"),
                get_format: sym!("AAudioStream_getFormat"),
                get_frames_written: sym!("AAudioStream_getFramesWritten"),
                get_frames_read: sym!("AAudioStream_getFramesRead"),
                get_xrun_count: sym!("AAudioStream_getXRunCount"),
                get_timestamp: sym!("AAudioStream_getTimestamp"),
                get_buffer_capacity: sym!("AAudioStream_getBufferCapacityInFrames"),
                set_buffer_size: sym!("AAudioStream_setBufferSizeInFrames"),
                get_state: sym!("AAudioStream_getState"),
                _lib: lib,
            };
            Ok(api)
        }
    }

    /// Open an output stream asking for `format`, start it, and size its buffer.
    fn open_stream(&self, format: i32) -> Result<*mut Stream, String> {
        // SAFETY: builder and stream handles are used only between their
        // creation and deletion/close; every failure path releases them.
        unsafe {
            let mut builder: *mut Builder = std::ptr::null_mut();
            let r = (self.create_builder)(&mut builder);
            if r != AAUDIO_OK || builder.is_null() {
                return Err(format!("createStreamBuilder: {r}"));
            }
            (self.set_direction)(builder, DIRECTION_OUTPUT);
            (self.set_format)(builder, format);
            (self.set_channel_count)(builder, 2);
            (self.set_performance_mode)(builder, PERFORMANCE_MODE_NONE);
            if let Some(f) = self.set_usage {
                f(builder, USAGE_MEDIA);
            }
            if let Some(f) = self.set_content_type {
                f(builder, CONTENT_TYPE_MOVIE);
            }
            let mut stream: *mut Stream = std::ptr::null_mut();
            let r = (self.open_stream)(builder, &mut stream);
            (self.delete_builder)(builder);
            if r != AAUDIO_OK || stream.is_null() {
                return Err(format!("openStream: {r}"));
            }
            let rate = (self.get_sample_rate)(stream).max(8000);
            let want = (rate as i64 * BUFFER_MS as i64 / 1000) as i32;
            let cap = (self.get_buffer_capacity)(stream);
            (self.set_buffer_size)(stream, if cap > 0 { want.min(cap) } else { want });
            let r = (self.request_start)(stream);
            if r != AAUDIO_OK {
                (self.close)(stream);
                return Err(format!("requestStart: {r}"));
            }
            Ok(stream)
        }
    }
}

/// Ids for the `about:media` notes (one per open backend).
static NOTE_ID: AtomicUsize = AtomicUsize::new(0xA0D1_0000);

pub(crate) struct AAudioBackend {
    api: Api,
    stream: *mut Stream,
    /// Format of the open stream (`FORMAT_PCM_FLOAT` or `FORMAT_PCM_I16`).
    format: i32,
    rate: u32,
    channels: usize,
    chunk: usize,
    latency_secs: f64,
    pcm16: Vec<i16>,
    note_id: usize,
    window_start: Instant,
    window_frames: u64,
    window_xruns_base: i32,
    reopened: u32,
}

// The stream is only used from the mixer thread that owns the backend.
unsafe impl Send for AAudioBackend {}

impl AAudioBackend {
    pub(crate) fn open() -> Result<AAudioBackend, String> {
        let api = Api::load()?;
        let (stream, format) = match api.open_stream(FORMAT_PCM_FLOAT) {
            Ok(s) => (s, FORMAT_PCM_FLOAT),
            Err(float_err) => match api.open_stream(FORMAT_PCM_I16) {
                Ok(s) => (s, FORMAT_PCM_I16),
                Err(e) => return Err(format!("{float_err}; i16: {e}")),
            },
        };
        let mut b = AAudioBackend {
            api,
            stream,
            format,
            rate: 48_000,
            channels: 2,
            chunk: 480,
            latency_secs: BUFFER_MS as f64 / 1000.0,
            pcm16: Vec::new(),
            note_id: NOTE_ID.fetch_add(1, Ordering::Relaxed),
            window_start: Instant::now(),
            window_frames: 0,
            window_xruns_base: 0,
            reopened: 0,
        };
        b.read_format();
        b.publish("no audio written yet");
        Ok(b)
    }

    fn read_format(&mut self) {
        // SAFETY: live stream.
        unsafe {
            self.format = (self.api.get_format)(self.stream);
            self.rate = ((self.api.get_sample_rate)(self.stream).max(8000)) as u32;
            self.channels = ((self.api.get_channel_count)(self.stream).max(1)) as usize;
            self.window_xruns_base = (self.api.get_xrun_count)(self.stream).max(0);
        }
        self.chunk = (self.rate * CHUNK_MS / 1000) as usize;
    }

    fn publish(&self, window: &str) {
        let fmt = if self.format == FORMAT_PCM_FLOAT { "f32" } else { "i16" };
        crate::perf::set_decoder_note(
            self.note_id,
            format!("audio output aaudio: {} Hz, {} ch, {fmt}, reopened {}x; {window}", self.rate, self.channels, self.reopened),
        );
    }

    /// Replace a dead stream with a new one (device disconnected).
    fn reopen(&mut self) -> Result<(), String> {
        // SAFETY: the old stream is closed exactly once and not used again.
        unsafe {
            (self.api.request_stop)(self.stream);
            (self.api.close)(self.stream);
        }
        self.stream = std::ptr::null_mut();
        let stream = self.api.open_stream(self.format).or_else(|_| self.api.open_stream(FORMAT_PCM_FLOAT)).or_else(|_| self.api.open_stream(FORMAT_PCM_I16))?;
        self.stream = stream;
        self.reopened += 1;
        self.read_format();
        Ok(())
    }

    /// Latency of what was written: frames written minus the frame being
    /// presented now (from the stream's timestamp, extrapolated to now),
    /// else minus the frames the device has read.
    fn update_latency(&mut self) {
        // SAFETY: live stream; out-pointers are valid locals.
        unsafe {
            let written = (self.api.get_frames_written)(self.stream);
            let mut pos: i64 = 0;
            let mut at: i64 = 0;
            let mut presented: Option<f64> = None;
            if (self.api.get_timestamp)(self.stream, CLOCK_MONOTONIC, &mut pos, &mut at) == AAUDIO_OK {
                let mut ts = Timespec { tv_sec: 0, tv_nsec: 0 };
                if clock_gettime(CLOCK_MONOTONIC, &mut ts) == 0 {
                    let now = ts.tv_sec as i64 * 1_000_000_000 + ts.tv_nsec as i64;
                    presented = Some(pos as f64 + (now - at) as f64 * self.rate as f64 / 1e9);
                }
            }
            let presented = presented.unwrap_or_else(|| (self.api.get_frames_read)(self.stream) as f64);
            let secs = (written as f64 - presented) / self.rate as f64;
            if secs.is_finite() && (0.0..1.0).contains(&secs) {
                self.latency_secs = secs;
            }
        }
    }

    fn window_tick(&mut self) {
        if self.window_start.elapsed() < WINDOW {
            return;
        }
        // SAFETY: live stream.
        let xruns = unsafe { (self.api.get_xrun_count)(self.stream) }.max(0);
        let secs = self.window_start.elapsed().as_secs_f64();
        let text = format!(
            "last {:.0} s: {} frames written ({:.0}/s), xruns {} (this stream {}), latency {:.0} ms",
            secs,
            self.window_frames,
            self.window_frames as f64 / secs,
            xruns - self.window_xruns_base,
            xruns,
            self.latency_secs * 1000.0
        );
        self.publish(&text);
        self.window_start = Instant::now();
        self.window_frames = 0;
        self.window_xruns_base = xruns;
    }

    /// Blocking write of all of `frames` frames starting at `data`.
    fn write_all(&mut self, data: *const u8, frames: usize, bytes_per_frame: usize) -> Result<(), String> {
        let mut done = 0usize;
        let mut stalled_since: Option<Instant> = None;
        while done < frames {
            // SAFETY: `data` covers `frames * bytes_per_frame` bytes and
            // `done < frames`; the stream is live.
            let r = unsafe { (self.api.write)(self.stream, data.add(done * bytes_per_frame).cast::<c_void>(), (frames - done) as i32, WRITE_TIMEOUT_NS) };
            if r < 0 {
                return Err(format!("write: {r}"));
            }
            if r > 0 {
                done += r as usize;
                stalled_since = None;
                continue;
            }
            // Timed out with nothing written: the stream may have been
            // stopped by the system.
            let since = *stalled_since.get_or_insert_with(Instant::now);
            // SAFETY: live stream.
            if unsafe { (self.api.get_state)(self.stream) } != STATE_STARTED {
                // SAFETY: live stream.
                unsafe { (self.api.request_start)(self.stream) };
            }
            if since.elapsed() > STALL_LIMIT {
                return Err("write stalled".into());
            }
        }
        Ok(())
    }
}

impl Backend for AAudioBackend {
    fn rate(&self) -> u32 {
        self.rate
    }
    fn channels(&self) -> usize {
        self.channels
    }
    fn wait(&mut self) -> Result<usize, String> {
        // The blocking write in `write` paces the mixer.
        Ok(self.chunk)
    }
    fn write(&mut self, data: &[f32]) -> Result<(), String> {
        let ch = self.channels.max(1);
        let frames = data.len() / ch;
        if frames == 0 {
            return Ok(());
        }
        for attempt in 0..2 {
            let result = if self.format == FORMAT_PCM_FLOAT {
                self.write_all(data.as_ptr().cast::<u8>(), frames, ch * 4)
            } else {
                super::f32_to_i16(data, &mut self.pcm16);
                let ptr = self.pcm16.as_ptr().cast::<u8>();
                self.write_all(ptr, frames, ch * 2)
            };
            match result {
                Ok(()) => break,
                // Device gone (or the handle died): one reopen, then retry.
                Err(e) if attempt == 0 => {
                    eprintln!("[audio] aaudio {e}; reopening the stream");
                    self.reopen()?;
                }
                Err(e) => return Err(e),
            }
        }
        self.window_frames += frames as u64;
        self.update_latency();
        self.window_tick();
        Ok(())
    }
    fn latency(&self) -> f64 {
        self.latency_secs
    }
    fn name(&self) -> &'static str {
        "aaudio"
    }
}

impl Drop for AAudioBackend {
    fn drop(&mut self) {
        crate::perf::clear_decoder_note(self.note_id);
        if !self.stream.is_null() {
            // SAFETY: stopped and closed once; the library is still loaded
            // (`api` drops after this).
            unsafe {
                (self.api.request_stop)(self.stream);
                (self.api.close)(self.stream);
            }
        }
    }
}
