//! H.264 decoding through the NDK `AMediaCodec` (hardware decoder where the
//! device has one). `libmediandk.so` is loaded at run time and never
//! unloaded; when it or the codec is missing, H.264 is reported as
//! unsupported and the player shows the poster. Output is read from
//! `ByteBuffer`s (no surface) and converted to RGBA on the CPU.

use crate::video::{avcc_parameter_sets, h264_sps_dimensions, h264_to_annexb, semi_planar_to_rgba_rows, yuv_to_rgba, Matrix, Planes, VideoDecoder, VideoFrame};
use std::collections::VecDeque;
use std::ffi::{c_char, c_long, c_void, CStr};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

mod aac;
pub use aac::AndroidAacDecoder;

const INFO_TRY_AGAIN_LATER: isize = -1;
const INFO_OUTPUT_FORMAT_CHANGED: isize = -2;
const INFO_OUTPUT_BUFFERS_CHANGED: isize = -3;
const BUFFER_FLAG_END_OF_STREAM: u32 = 4;

/// `COLOR_FormatYUV420Flexible`.
const COLOR_FORMAT_FLEXIBLE: i32 = 0x7F42_0888;
/// `COLOR_FormatYUV420Planar` (I420).
const COLOR_FORMAT_I420: i32 = 19;
/// `COLOR_FormatYUV420SemiPlanar` (NV12).
const COLOR_FORMAT_NV12: i32 = 21;
/// `COLOR_FormatYUV420PackedSemiPlanar` (NV12 with a packed layout).
const COLOR_FORMAT_NV12_PACKED: i32 = 39;
/// `COLOR_FormatYUV420PackedPlanar` (I420 with a packed layout).
const COLOR_FORMAT_I420_PACKED: i32 = 20;
/// `OMX_TI_COLOR_FormatYUV420PackedSemiPlanar`, reported by some devices
/// for NV12.
const COLOR_FORMAT_TI_NV12: i32 = 0x7F00_0100;
/// `QOMX_COLOR_FormatYUV420PackedSemiPlanar32m` (Qualcomm): linear NV12 with
/// 32-aligned rows; stride and slice height come from the output format.
/// The tiled Qualcomm (`0x7FA30C03`), MediaTek (`0x7F000789`) and Samsung
/// tiled (`0x7FC00002`) formats are not converted: the decoder is reopened
/// asking for the next colour format in `COLOR_REQUESTS` instead.
const COLOR_FORMAT_QCOM_NV12_32M: i32 = 0x7FA3_0C04;
/// Colour formats asked for at configure time, in order. Devices that hand
/// back a vendor layout we cannot read for one request are reopened with the
/// next. NV12 first: it is the one every hardware decoder implements and the
/// one with a linear layout.
const COLOR_REQUESTS: [i32; 3] = [COLOR_FORMAT_NV12, COLOR_FORMAT_FLEXIBLE, COLOR_FORMAT_I420];
/// Access units kept while no picture has come out, to replay after a reopen.
const REPLAY_LIMIT: usize = 64;
/// Interval of the periodic timing line in logcat.
const STATS_INTERVAL: Duration = Duration::from_secs(10);

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct AMediaCodecBufferInfo {
    offset: i32,
    size: i32,
    presentation_time_us: i64,
    flags: u32,
}

type Format = c_void;
type Codec = c_void;

struct Api {
    format_new: unsafe extern "C" fn() -> *mut Format,
    format_delete: unsafe extern "C" fn(*mut Format) -> i32,
    format_set_string: unsafe extern "C" fn(*mut Format, *const c_char, *const c_char),
    format_set_i32: unsafe extern "C" fn(*mut Format, *const c_char, i32),
    format_set_buffer: unsafe extern "C" fn(*mut Format, *const c_char, *const c_void, usize),
    format_get_i32: unsafe extern "C" fn(*mut Format, *const c_char, *mut i32) -> bool,
    create_decoder: unsafe extern "C" fn(*const c_char) -> *mut Codec,
    configure: unsafe extern "C" fn(*mut Codec, *const Format, *mut c_void, *mut c_void, u32) -> i32,
    start: unsafe extern "C" fn(*mut Codec) -> i32,
    stop: unsafe extern "C" fn(*mut Codec) -> i32,
    delete: unsafe extern "C" fn(*mut Codec) -> i32,
    flush: unsafe extern "C" fn(*mut Codec) -> i32,
    dequeue_input: unsafe extern "C" fn(*mut Codec, i64) -> isize,
    input_buffer: unsafe extern "C" fn(*mut Codec, usize, *mut usize) -> *mut u8,
    queue_input: unsafe extern "C" fn(*mut Codec, usize, c_long, usize, u64, u32) -> i32,
    dequeue_output: unsafe extern "C" fn(*mut Codec, *mut AMediaCodecBufferInfo, i64) -> isize,
    output_buffer: unsafe extern "C" fn(*mut Codec, usize, *mut usize) -> *mut u8,
    release_output: unsafe extern "C" fn(*mut Codec, usize, bool) -> i32,
    output_format: unsafe extern "C" fn(*mut Codec) -> *mut Format,
    /// API 28+: `AMediaCodec_getName` / `AMediaCodec_releaseName`.
    get_name: Option<unsafe extern "C" fn(*mut Codec, *mut *mut c_char) -> i32>,
    release_name: Option<unsafe extern "C" fn(*mut c_char)>,
    create_by_name: Option<unsafe extern "C" fn(*const c_char) -> *mut Codec>,
}

fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(|| {
        // SAFETY: loading a system library and resolving documented NDK
        // exports with their documented signatures; never unloaded.
        unsafe {
            let lib = libloading::Library::new("libmediandk.so").ok()?;
            macro_rules! sym {
                ($name:literal) => {
                    *lib.get(concat!($name, "\0").as_bytes()).ok()?
                };
            }
            let api = Api {
                format_new: sym!("AMediaFormat_new"),
                format_delete: sym!("AMediaFormat_delete"),
                format_set_string: sym!("AMediaFormat_setString"),
                format_set_i32: sym!("AMediaFormat_setInt32"),
                format_set_buffer: sym!("AMediaFormat_setBuffer"),
                format_get_i32: sym!("AMediaFormat_getInt32"),
                create_decoder: sym!("AMediaCodec_createDecoderByType"),
                configure: sym!("AMediaCodec_configure"),
                start: sym!("AMediaCodec_start"),
                stop: sym!("AMediaCodec_stop"),
                delete: sym!("AMediaCodec_delete"),
                flush: sym!("AMediaCodec_flush"),
                dequeue_input: sym!("AMediaCodec_dequeueInputBuffer"),
                input_buffer: sym!("AMediaCodec_getInputBuffer"),
                queue_input: sym!("AMediaCodec_queueInputBuffer"),
                dequeue_output: sym!("AMediaCodec_dequeueOutputBuffer"),
                output_buffer: sym!("AMediaCodec_getOutputBuffer"),
                release_output: sym!("AMediaCodec_releaseOutputBuffer"),
                output_format: sym!("AMediaCodec_getOutputFormat"),
                get_name: lib.get(b"AMediaCodec_getName\0").ok().map(|s| *s),
                release_name: lib.get(b"AMediaCodec_releaseName\0").ok().map(|s| *s),
                create_by_name: lib.get(b"AMediaCodec_createCodecByName\0").ok().map(|s| *s),
            };
            std::mem::forget(lib);
            Some(api)
        }
    })
    .as_ref()
}

/// Baseline 640x360 parameter sets (the fixture's avcC) for the probe.
const PROBE_SPS: [u8; 23] = [0x67, 0x42, 0xc0, 0x0a, 0xd9, 0x04, 0x7b, 0x01, 0x10, 0x00, 0x00, 0x03, 0x00, 0x10, 0x00, 0x00, 0x03, 0x01, 0x40, 0xf1, 0x22, 0x64, 0x80];
const PROBE_PPS: [u8; 5] = [0x68, 0xcb, 0x83, 0xcb, 0x20];

/// Can a hardware or software H.264 `AMediaCodec` be created? (Probed once:
/// create, configure at 640x360, start, stop, delete.)
pub fn h264_available() -> bool {
    static OK: OnceLock<bool> = OnceLock::new();
    *OK.get_or_init(|| {
        std::thread::spawn(|| AndroidH264Decoder::open(640, 360, &[PROBE_SPS.to_vec(), PROBE_PPS.to_vec()]).is_some()).join().unwrap_or(false)
    })
}

fn log_once(flag: &std::sync::atomic::AtomicBool, msg: &str) {
    if !flag.swap(true, std::sync::atomic::Ordering::Relaxed) {
        eprintln!("rh_media android h264: {msg}");
        logcat(msg);
    }
}

/// Write a line to logcat (tag `RabbitHoleMedia`) through liblog, which
/// is loaded at run time like libmediandk.
fn logcat(msg: &str) {
    type WriteFn = unsafe extern "C" fn(i32, *const c_char, *const c_char) -> i32;
    static WRITE: OnceLock<Option<WriteFn>> = OnceLock::new();
    let write = WRITE.get_or_init(|| {
        // SAFETY: documented liblog export; the library is never unloaded.
        unsafe {
            let lib = libloading::Library::new("liblog.so").ok()?;
            let f: WriteFn = *lib.get::<WriteFn>(b"__android_log_write\0").ok()?;
            std::mem::forget(lib);
            Some(f)
        }
    });
    if let (Some(write), Ok(msg)) = (write, std::ffi::CString::new(msg.replace('\0', " "))) {
        // SAFETY: both strings are valid and NUL-terminated; priority 4 is INFO.
        unsafe { write(4, c"RabbitHoleMedia".as_ptr(), msg.as_ptr()) };
    }
}

/// Name of the component behind `codec` (API 28+), for logs.
fn codec_name(api: &Api, codec: *mut Codec) -> Option<String> {
    let (get, release) = (api.get_name?, api.release_name?);
    let mut name: *mut c_char = std::ptr::null_mut();
    // SAFETY: live codec; the returned string is NUL-terminated and released below.
    unsafe {
        if get(codec, &mut name) != 0 || name.is_null() {
            return None;
        }
        let s = CStr::from_ptr(name).to_string_lossy().into_owned();
        release(name);
        Some(s)
    }
}

fn is_software(name: &str) -> bool {
    name.starts_with("OMX.google.") || name.starts_with("c2.android.")
}

/// Hardware H.264 decoder names of the common SoC families, tried when the
/// default decoder for the type is a software one. The NDK has no codec list
/// below API 29, so these are guesses that simply fail when absent.
const HARDWARE_NAMES: [&CStr; 5] = [c"c2.qti.avc.decoder", c"c2.mtk.avc.decoder", c"c2.exynos.h264.decoder", c"OMX.qcom.video.decoder.avc", c"OMX.Exynos.avc.dec"];

/// Create, configure and start an H.264 decoder asking for `color_format`.
fn create_codec(api: &Api, width: usize, height: usize, param_sets: &[Vec<u8>], color_format: i32) -> Option<*mut Codec> {
    // SAFETY: the default decoder for the type; deleted on every failure path
    // inside `configure_codec`.
    let default = unsafe { (api.create_decoder)(c"video/avc".as_ptr()) };
    if default.is_null() {
        return None;
    }
    let name = codec_name(api, default);
    if name.as_deref().is_some_and(is_software) {
        logcat(&format!("default h264 decoder {} is software; looking for a hardware one", name.as_deref().unwrap_or("?")));
        if let Some(by_name) = api.create_by_name {
            for hw in HARDWARE_NAMES {
                // SAFETY: valid C string.
                let c = unsafe { by_name(hw.as_ptr()) };
                if c.is_null() {
                    continue;
                }
                if configure_codec(api, c, width, height, param_sets, color_format) {
                    logcat(&format!("h264 decoder {} (hardware), color-format request {color_format:#x}", hw.to_string_lossy()));
                    // SAFETY: the unused default decoder is deleted once.
                    unsafe { (api.delete)(default) };
                    return Some(c);
                }
            }
        }
    }
    if configure_codec(api, default, width, height, param_sets, color_format) {
        logcat(&format!("h264 decoder {}, color-format request {color_format:#x}", name.as_deref().unwrap_or("(name unavailable below API 28)")));
        Some(default)
    } else {
        None
    }
}

/// Configure and start `codec`; deletes it on failure.
fn configure_codec(api: &Api, codec: *mut Codec, width: usize, height: usize, param_sets: &[Vec<u8>], color_format: i32) -> bool {
    // SAFETY: NDK calls with valid C strings and live handles; the format is
    // deleted and the codec deleted on each failure path.
    unsafe {
        let format = (api.format_new)();
        if format.is_null() {
            (api.delete)(codec);
            return false;
        }
        (api.format_set_string)(format, c"mime".as_ptr(), c"video/avc".as_ptr());
        (api.format_set_i32)(format, c"width".as_ptr(), width as i32);
        (api.format_set_i32)(format, c"height".as_ptr(), height as i32);
        (api.format_set_i32)(format, c"color-format".as_ptr(), color_format);
        let mut csd = [Vec::new(), Vec::new()];
        for ps in param_sets {
            let slot = match ps.first().map(|b| b & 0x1f) {
                Some(7) if csd[0].is_empty() => 0,
                Some(8) if csd[1].is_empty() => 1,
                _ => continue,
            };
            csd[slot].extend_from_slice(&[0, 0, 0, 1]);
            csd[slot].extend_from_slice(ps);
        }
        for (key, data) in [(c"csd-0", &csd[0]), (c"csd-1", &csd[1])] {
            if !data.is_empty() {
                (api.format_set_buffer)(format, key.as_ptr(), data.as_ptr().cast(), data.len());
            }
        }
        let status = (api.configure)(codec, format, std::ptr::null_mut(), std::ptr::null_mut(), 0);
        (api.format_delete)(format);
        if status != 0 || (api.start)(codec) != 0 {
            (api.delete)(codec);
            return false;
        }
        true
    }
}

/// How the decoder lays out its output picture.
#[derive(Clone, Copy)]
struct OutputLayout {
    color_format: i32,
    stride: usize,
    slice_height: usize,
    /// Visible rectangle: left, top, width, height.
    crop: (usize, usize, usize, usize),
    matrix: Matrix,
    full_range: bool,
}

/// An H.264 decoder backed by `AMediaCodec`.
pub struct AndroidH264Decoder {
    api: &'static Api,
    codec: *mut Codec,
    param_sets: Vec<Vec<u8>>,
    layout: Option<OutputLayout>,
    width: usize,
    height: usize,
    /// No picture has come out since the start or the last flush: wait a
    /// little for the first one.
    awaiting_first: bool,
    /// Index into `COLOR_REQUESTS` of the colour format the codec was opened with.
    request: usize,
    /// Access units not yet handed to the codec (no free input buffer), in order.
    pending: VecDeque<Unit>,
    /// Access units queued since the open or flush while no picture has been
    /// converted yet, so a reopen can replay them.
    history: Vec<Unit>,
    got_picture: bool,
    /// The codec produced a layout we cannot convert.
    unsupported: bool,
    stats: Stats,
    /// Decoder name and output layout, for `about:media`.
    note: String,
}

/// One access unit (or the end-of-stream marker) on its way to the codec.
#[derive(Clone)]
struct Unit {
    data: Vec<u8>,
    pts_us: u64,
    flags: u32,
}

/// Per-decoder counters, logged to logcat every `STATS_INTERVAL`.
struct Stats {
    since: Instant,
    calls: u32,
    queued: u32,
    /// Units that could not be queued because the buffer was too small.
    dropped: u32,
    /// Times no input buffer was free.
    input_stalls: u32,
    max_pending: usize,
    outputs: u32,
    drain_ms: f64,
    drain_max_ms: f64,
    convert_ms: f64,
    convert_max_ms: f64,
}

impl Stats {
    fn new() -> Stats {
        Stats { since: Instant::now(), calls: 0, queued: 0, dropped: 0, input_stalls: 0, max_pending: 0, outputs: 0, drain_ms: 0.0, drain_max_ms: 0.0, convert_ms: 0.0, convert_max_ms: 0.0 }
    }

    fn report(&mut self, tag: usize) -> Option<String> {
        let secs = self.since.elapsed();
        if secs < STATS_INTERVAL {
            return None;
        }
        let n = self.outputs.max(1) as f64;
        let line = format!(
            "h264 #{tag:x} {:.0}s: decode calls {} queued {} dropped {} input stalls {} max pending {} outputs {} ({:.1}/s) drain avg {:.2} max {:.2} ms convert avg {:.2} max {:.2} ms",
            secs.as_secs_f64(),
            self.calls,
            self.queued,
            self.dropped,
            self.input_stalls,
            self.max_pending,
            self.outputs,
            self.outputs as f64 / secs.as_secs_f64(),
            (self.drain_ms - self.convert_ms) / n,
            self.drain_max_ms,
            self.convert_ms / n,
            self.convert_max_ms,
        );
        logcat(&line);
        *self = Stats::new();
        Some(line)
    }
}

// SAFETY: the codec is only used from the thread that owns the decoder
// (the video thread); AMediaCodec calls themselves are thread-safe.
unsafe impl Send for AndroidH264Decoder {}

static UNSUPPORTED_FORMAT_LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static OVERSIZE_LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl AndroidH264Decoder {
    /// A decoder for the stream described by the container's avcC record.
    pub fn new(avcc: &[u8]) -> Option<AndroidH264Decoder> {
        let param_sets = avcc_parameter_sets(avcc);
        let (w, h) = param_sets.iter().find(|p| p.first().is_some_and(|b| b & 0x1f == 7)).and_then(|sps| h264_sps_dimensions(sps)).unwrap_or((1280, 720));
        Self::open(w as usize, h as usize, &param_sets)
    }

    fn open(width: usize, height: usize, param_sets: &[Vec<u8>]) -> Option<AndroidH264Decoder> {
        let api = api()?;
        // Fall through the colour requests until one configures and starts.
        let (request, codec) = (0..COLOR_REQUESTS.len()).find_map(|i| create_codec(api, width, height, param_sets, COLOR_REQUESTS[i]).map(|c| (i, c)))?;
        Some(AndroidH264Decoder {
            api,
            codec,
            param_sets: param_sets.to_vec(),
            layout: None,
            width,
            height,
            awaiting_first: true,
            request,
            pending: VecDeque::new(),
            history: Vec::new(),
            got_picture: false,
            unsupported: false,
            stats: Stats::new(),
            note: String::new(),
        })
    }

    /// The codec handed back a layout we cannot read: reopen it asking for the
    /// next colour format and replay what was queued so far.
    fn reopen_next(&mut self) -> bool {
        self.unsupported = false;
        let mut replay: VecDeque<Unit> = std::mem::take(&mut self.history).into();
        replay.extend(self.pending.drain(..));
        for next in self.request + 1..COLOR_REQUESTS.len() {
            if let Some(codec) = create_codec(self.api, self.width, self.height, &self.param_sets, COLOR_REQUESTS[next]) {
                // SAFETY: the old codec is stopped and deleted exactly once.
                unsafe {
                    (self.api.stop)(self.codec);
                    (self.api.delete)(self.codec);
                }
                self.codec = codec;
                self.request = next;
                self.layout = None;
                self.awaiting_first = true;
                self.pending = replay;
                logcat(&format!("reopened the decoder asking for colour format {:#x}", COLOR_REQUESTS[next]));
                return true;
            }
        }
        false
    }

    /// Read the picture layout from the codec's current output format.
    fn read_output_format(&mut self) {
        let api = self.api;
        // SAFETY: the format returned by the codec is owned by us and
        // deleted below; keys are C strings.
        unsafe {
            let f = (api.output_format)(self.codec);
            if f.is_null() {
                return;
            }
            let get = |key: &CStr| -> Option<i32> {
                let mut v = 0i32;
                (api.format_get_i32)(f, key.as_ptr(), &mut v).then_some(v)
            };
            let color_format = get(c"color-format").unwrap_or(COLOR_FORMAT_NV12);
            let width = get(c"width").filter(|&w| w > 0).unwrap_or(self.width as i32) as usize;
            let height = get(c"height").filter(|&h| h > 0).unwrap_or(self.height as i32) as usize;
            let stride = get(c"stride").filter(|&s| s > 0).map(|s| s as usize).unwrap_or(width);
            let slice_height = get(c"slice-height").filter(|&s| s > 0).map(|s| s as usize).unwrap_or(height);
            let crop = match (get(c"crop-left"), get(c"crop-top"), get(c"crop-right"), get(c"crop-bottom")) {
                (Some(l), Some(t), Some(r), Some(b)) if r >= l && b >= t && l >= 0 && t >= 0 => (l as usize, t as usize, (r - l + 1) as usize, (b - t + 1) as usize),
                // Some decoders report the macroblock-aligned size and no crop
                // rectangle: the SPS size is then the visible picture.
                _ => (0, 0, width.min(self.width), height.min(self.height)),
            };
            let matrix = match get(c"color-standard") {
                Some(1) => Matrix::Bt709,
                Some(2) | Some(4) => Matrix::Bt601,
                Some(6) => Matrix::Bt2020,
                _ => {
                    if crop.3 >= 720 {
                        Matrix::Bt709
                    } else {
                        Matrix::Bt601
                    }
                }
            };
            let full_range = get(c"color-range") == Some(1);
            (api.format_delete)(f);
            let layout = OutputLayout { color_format, stride, slice_height, crop, matrix, full_range };
            logcat(&format!("output color-format {:#x} stride {} slice-height {} crop {:?} full-range {}", layout.color_format, layout.stride, layout.slice_height, layout.crop, layout.full_range));
            self.layout = Some(layout);
            self.note = format!(
                "h264 {} output color-format {:#x} stride {} slice-height {} {}x{}",
                codec_name(api, self.codec).unwrap_or_else(|| "?".into()), layout.color_format, layout.stride, layout.slice_height, layout.crop.2, layout.crop.3
            );
            crate::perf::set_decoder_note(self as *const Self as usize, self.note.clone());
        }
    }

    /// Convert one output buffer to RGBA.
    fn convert(&mut self, data: &[u8], pts_us: i64) -> Option<VideoFrame> {
        let l = self.layout?;
        let (cl, ct, w, h) = l.crop;
        let conversion = crate::video_stats::clock();
        let (stride, sh) = (l.stride, l.slice_height);
        let rgba = match l.color_format {
            COLOR_FORMAT_NV12 | COLOR_FORMAT_NV12_PACKED | COLOR_FORMAT_TI_NV12 | COLOR_FORMAT_QCOM_NV12_32M | COLOR_FORMAT_FLEXIBLE => semi_planar_to_rgba(data, stride, sh, (cl, ct, w, h), l.matrix, l.full_range, false),
            COLOR_FORMAT_I420 | COLOR_FORMAT_I420_PACKED => planar_to_rgba(data, stride, sh, (cl, ct, w, h), l.matrix, l.full_range),
            other => {
                log_once(&UNSUPPORTED_FORMAT_LOGGED, &format!("unsupported output color format {other:#x}; trying the next requested format"));
                self.unsupported = true;
                return None;
            }
        }?;
        Some(VideoFrame { timing: crate::video_stats::FrameTiming::converted(conversion), pts: pts_us as f64 / 1e6, width: w as u32, height: h as u32, rgba: Arc::new(rgba) })
    }

    /// Pull every picture that is ready (`first_wait_us` for the first
    /// dequeue only). Returns true when the end-of-stream flag was seen.
    fn drain(&mut self, out: &mut Vec<VideoFrame>, first_wait_us: i64) -> bool {
        let api = self.api;
        let mut wait = first_wait_us;
        let started = Instant::now();
        let before = self.stats.convert_ms;
        let mut eos = false;
        for _ in 0..64 {
            let mut info = AMediaCodecBufferInfo::default();
            // SAFETY: live codec; `info` is a valid out pointer.
            let idx = unsafe { (api.dequeue_output)(self.codec, &mut info, wait) };
            wait = 0;
            match idx {
                INFO_TRY_AGAIN_LATER => break,
                INFO_OUTPUT_FORMAT_CHANGED => {
                    self.read_output_format();
                    continue;
                }
                INFO_OUTPUT_BUFFERS_CHANGED => continue,
                i if i < 0 => break,
                i => {
                    let i = i as usize;
                    if self.layout.is_none() {
                        self.read_output_format();
                    }
                    // SAFETY: the buffer is valid until released below; the
                    // slice covers the `offset..offset + size` region the
                    // codec reports.
                    unsafe {
                        let mut cap = 0usize;
                        let p = (api.output_buffer)(self.codec, i, &mut cap);
                        if !p.is_null() && info.size > 0 && info.offset >= 0 {
                            let (off, size) = (info.offset as usize, info.size as usize);
                            let end = (off + size).min(cap);
                            if off < end {
                                let data = std::slice::from_raw_parts(p.add(off), end - off);
                                let t = Instant::now();
                                let frame = self.convert(data, info.presentation_time_us);
                                let ms = t.elapsed().as_secs_f64() * 1e3;
                                if let Some(f) = frame {
                                    self.stats.convert_ms += ms;
                                    self.stats.convert_max_ms = self.stats.convert_max_ms.max(ms);
                                    self.stats.outputs += 1;
                                    self.awaiting_first = false;
                                    self.got_picture = true;
                                    self.history.clear();
                                    out.push(f);
                                } else {
                                    crate::perf::add(crate::perf::Counter::Unconverted, 1);
                                }
                            }
                        }
                        (api.release_output)(self.codec, i, false);
                    }
                    if info.flags & BUFFER_FLAG_END_OF_STREAM != 0 {
                        eos = true;
                        break;
                    }
                }
            }
            if self.unsupported {
                break;
            }
        }
        let total = started.elapsed().as_secs_f64() * 1e3;
        let own = total - (self.stats.convert_ms - before);
        self.stats.drain_ms += total;
        self.stats.drain_max_ms = self.stats.drain_max_ms.max(own);
        eos
    }

    /// Hand pending units to the codec, in order, for at most `budget`. A unit
    /// that finds no free input buffer stays pending and is retried on the
    /// next call; units are never dropped for lack of a buffer (a missing
    /// reference breaks every following picture up to the next key frame).
    fn pump(&mut self, out: &mut Vec<VideoFrame>, budget: Duration) {
        let api = self.api;
        let started = Instant::now();
        while !self.pending.is_empty() {
            // SAFETY: live codec.
            let mut idx = unsafe { (api.dequeue_input)(self.codec, 0) };
            if idx < 0 {
                self.stats.input_stalls += 1;
                // The codec may be waiting for us to take pictures.
                self.drain(out, 0);
                if self.unsupported {
                    return;
                }
                // SAFETY: live codec.
                idx = unsafe { (api.dequeue_input)(self.codec, 5_000) };
            }
            if idx < 0 {
                if started.elapsed() >= budget {
                    return;
                }
                continue;
            }
            self.queue_at(idx as usize);
        }
    }

    /// Copy the front pending unit into input buffer `idx` and queue it.
    fn queue_at(&mut self, idx: usize) -> bool {
        let api = self.api;
        let Some(unit) = self.pending.pop_front() else { return false };
        // SAFETY: `idx` was just dequeued from the live codec; the copy is
        // bounded by the buffer's capacity.
        unsafe {
            let mut cap = 0usize;
            let p = (api.input_buffer)(self.codec, idx, &mut cap);
            if p.is_null() || cap < unit.data.len() {
                // Cannot hold the access unit: hand the buffer back empty.
                (api.queue_input)(self.codec, idx, 0, 0, unit.pts_us, 0);
                self.stats.dropped += 1;
                log_once(&OVERSIZE_LOGGED, &format!("access unit of {} bytes does not fit the {} byte input buffer; dropped", unit.data.len(), cap));
                return false;
            }
            std::ptr::copy_nonoverlapping(unit.data.as_ptr(), p, unit.data.len());
            let ok = (api.queue_input)(self.codec, idx, 0, unit.data.len(), unit.pts_us, unit.flags) == 0;
            if ok {
                self.stats.queued += 1;
                if !self.got_picture && unit.flags == 0 && self.history.len() < REPLAY_LIMIT {
                    self.history.push(unit);
                }
            }
            ok
        }
    }
}

impl Drop for AndroidH264Decoder {
    fn drop(&mut self) {
        // SAFETY: the codec is stopped and deleted exactly once.
        unsafe {
            (self.api.stop)(self.codec);
            (self.api.delete)(self.codec);
        }
        crate::perf::clear_decoder_note(self as *const Self as usize);
    }
}

impl VideoDecoder for AndroidH264Decoder {
    fn decode(&mut self, data: &[u8], pts: f64) -> Vec<VideoFrame> {
        let mut out = Vec::new();
        let annexb = h264_to_annexb(data, &self.param_sets);
        if annexb.is_empty() {
            return out;
        }
        self.stats.calls += 1;
        let pts_us = (pts * 1e6).round() as i64 as u64;
        self.pending.push_back(Unit { data: annexb, pts_us, flags: 0 });
        self.stats.max_pending = self.stats.max_pending.max(self.pending.len());
        // A long backlog means the codec is behind: wait for it instead of
        // letting the backlog grow without bound.
        let budget = if self.pending.len() > 8 { Duration::from_millis(250) } else { Duration::from_millis(20) };
        self.pump(&mut out, budget);
        let wait = if self.awaiting_first { 5_000 } else { 0 };
        self.drain(&mut out, wait);
        if self.unsupported && !self.reopen_next() {
            // Nothing else to ask for: keep skipping frames quietly.
            self.unsupported = false;
        }
        let id = self as *const Self as usize;
        if let Some(line) = self.stats.report(id) {
            crate::perf::set_decoder_note(id, format!("{}; last 10 s: {line}", self.note));
        }
        out
    }

    fn end_of_stream(&mut self) -> Vec<VideoFrame> {
        let mut frames = Vec::new();
        self.pending.push_back(Unit { data: Vec::new(), pts_us: 0, flags: BUFFER_FLAG_END_OF_STREAM });
        self.pump(&mut frames, Duration::from_secs(1));
        if self.pending.is_empty() {
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(1) {
                if self.drain(&mut frames, 20_000) {
                    break;
                }
            }
        }
        self.reset();
        frames
    }

    fn flush(&mut self) {
        self.reset();
    }
}

impl AndroidH264Decoder {
    /// MSE may append again after end of stream and seeks restart decoding:
    /// back to the flushed state.
    fn reset(&mut self) {
        // SAFETY: live codec.
        unsafe { (self.api.flush)(self.codec) };
        self.pending.clear();
        self.history.clear();
        self.got_picture = false;
        self.awaiting_first = true;
    }
}

/// A `w`x`h` picture cropped at (`cl`, `ct`) out of an NV12 / NV21 buffer
/// with the given stride and slice height, as RGBA. Chroma is read in place.
fn semi_planar_to_rgba(data: &[u8], stride: usize, slice_height: usize, crop: (usize, usize, usize, usize), m: Matrix, full: bool, swap_uv: bool) -> Option<Vec<u8>> {
    let (cl, ct, w, h) = crop;
    let uv_base = stride * slice_height;
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    if w == 0 || h == 0 || stride < cl + w || data.len() < uv_base + stride * (ct / 2 + ch).saturating_sub(1) + (cl & !1) + cw * 2 {
        return None;
    }
    let y = data.get(ct * stride + cl..)?;
    let uv = data.get(uv_base + (ct / 2) * stride + (cl & !1)..)?;
    semi_planar_to_rgba_rows(y, stride, uv, stride, w, h, m, full, swap_uv)
}

/// As `semi_planar_to_rgba` for a planar I420 buffer.
fn planar_to_rgba(data: &[u8], stride: usize, slice_height: usize, crop: (usize, usize, usize, usize), m: Matrix, full: bool) -> Option<Vec<u8>> {
    let (cl, ct, w, h) = crop;
    let (cstride, cslice) = (stride / 2, slice_height.div_ceil(2));
    let u_base = stride * slice_height;
    let v_base = u_base + cstride * cslice;
    let ch = h.div_ceil(2);
    if w == 0 || h == 0 || cstride == 0 || stride < cl + w || data.len() < v_base + cstride * (ct / 2 + ch) {
        return None;
    }
    let y = data.get(ct * stride + cl..)?;
    let u = data.get(u_base + (ct / 2) * cstride + cl / 2..)?;
    let v = data.get(v_base + (ct / 2) * cstride + cl / 2..)?;
    Some(yuv_to_rgba(&Planes { y, u, v, strides: [stride, cstride, cstride], hbd: false, shift: 0 }, w, h, 1, 1, m, full))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gray_nv12(w: usize, h: usize, stride: usize, slice: usize) -> Vec<u8> {
        let mut d = vec![0u8; stride * slice * 3 / 2];
        for y in 0..h {
            for x in 0..w {
                d[y * stride + x] = 235;
            }
        }
        for b in &mut d[stride * slice..] {
            *b = 128;
        }
        d
    }

    #[test]
    fn nv12_with_padding_and_crop_converts_to_white() {
        let d = gray_nv12(66, 42, 80, 48);
        let rgba = semi_planar_to_rgba(&d, 80, 48, (0, 0, 66, 42), Matrix::Bt709, false, false).unwrap();
        assert_eq!(rgba.len(), 66 * 42 * 4);
        assert!(rgba.chunks(4).all(|p| p[0] > 250 && p[1] > 250 && p[2] > 250));
        assert!(semi_planar_to_rgba(&d[..100], 80, 48, (0, 0, 66, 42), Matrix::Bt709, false, false).is_none());
    }

    #[test]
    fn i420_with_padding_converts_to_white() {
        let (w, h, stride, slice) = (64, 48, 64, 48);
        let mut d = vec![128u8; stride * slice * 3 / 2];
        d[..stride * slice].fill(235);
        let rgba = planar_to_rgba(&d, stride, slice, (0, 0, w, h), Matrix::Bt601, false).unwrap();
        assert!(rgba.chunks(4).all(|p| p[0] > 250 && p[1] > 250 && p[2] > 250));
    }
}
