//! H.264 decoding through the NDK `AMediaCodec` (hardware decoder where the
//! device has one). `libmediandk.so` is loaded at run time and never
//! unloaded; when it or the codec is missing, H.264 is reported as
//! unsupported and the player shows the poster. Output is read from
//! `ByteBuffer`s (no surface) and converted to RGBA on the CPU.

use crate::video::{avcc_parameter_sets, h264_sps_dimensions, h264_to_annexb, yuv_to_rgba, Matrix, Planes, VideoDecoder, VideoFrame};
use std::ffi::{c_char, c_long, c_void, CStr};
use std::sync::{Arc, OnceLock};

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
}

// SAFETY: the codec is only used from the thread that owns the decoder
// (the video thread); AMediaCodec calls themselves are thread-safe.
unsafe impl Send for AndroidH264Decoder {}

static UNSUPPORTED_FORMAT_LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static FORMAT_LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl AndroidH264Decoder {
    /// A decoder for the stream described by the container's avcC record.
    pub fn new(avcc: &[u8]) -> Option<AndroidH264Decoder> {
        let param_sets = avcc_parameter_sets(avcc);
        let (w, h) = param_sets.iter().find(|p| p.first().is_some_and(|b| b & 0x1f == 7)).and_then(|sps| h264_sps_dimensions(sps)).unwrap_or((1280, 720));
        Self::open(w as usize, h as usize, &param_sets)
    }

    fn open(width: usize, height: usize, param_sets: &[Vec<u8>]) -> Option<AndroidH264Decoder> {
        let api = api()?;
        // SAFETY: NDK calls with valid C strings and live handles; every
        // handle created here is deleted on each failure path.
        unsafe {
            let codec = (api.create_decoder)(c"video/avc".as_ptr());
            if codec.is_null() {
                return None;
            }
            let format = (api.format_new)();
            if format.is_null() {
                (api.delete)(codec);
                return None;
            }
            (api.format_set_string)(format, c"mime".as_ptr(), c"video/avc".as_ptr());
            (api.format_set_i32)(format, c"width".as_ptr(), width as i32);
            (api.format_set_i32)(format, c"height".as_ptr(), height as i32);
            (api.format_set_i32)(format, c"color-format".as_ptr(), COLOR_FORMAT_FLEXIBLE);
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
                return None;
            }
            Some(AndroidH264Decoder { api, codec, param_sets: param_sets.to_vec(), layout: None, width, height, awaiting_first: true })
        }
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
            log_once(&FORMAT_LOGGED, &format!("output color-format {:#x} stride {} slice-height {} crop {:?} full-range {}", layout.color_format, layout.stride, layout.slice_height, layout.crop, layout.full_range));
            self.layout = Some(layout);
        }
    }

    /// Convert one output buffer to RGBA.
    fn convert(&self, data: &[u8], pts_us: i64) -> Option<VideoFrame> {
        let l = self.layout?;
        let (cl, ct, w, h) = l.crop;
        let conversion = crate::video_stats::clock();
        let (stride, sh) = (l.stride, l.slice_height);
        let rgba = match l.color_format {
            COLOR_FORMAT_NV12 | COLOR_FORMAT_NV12_PACKED | COLOR_FORMAT_TI_NV12 | COLOR_FORMAT_FLEXIBLE => semi_planar_to_rgba(data, stride, sh, (cl, ct, w, h), l.matrix, l.full_range, false),
            COLOR_FORMAT_I420 | COLOR_FORMAT_I420_PACKED => planar_to_rgba(data, stride, sh, (cl, ct, w, h), l.matrix, l.full_range),
            other => {
                log_once(&UNSUPPORTED_FORMAT_LOGGED, &format!("unsupported output color format {other:#x}; frames skipped"));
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
        for _ in 0..64 {
            let mut info = AMediaCodecBufferInfo::default();
            // SAFETY: live codec; `info` is a valid out pointer.
            let idx = unsafe { (api.dequeue_output)(self.codec, &mut info, wait) };
            wait = 0;
            match idx {
                INFO_TRY_AGAIN_LATER => return false,
                INFO_OUTPUT_FORMAT_CHANGED => {
                    self.read_output_format();
                    continue;
                }
                INFO_OUTPUT_BUFFERS_CHANGED => continue,
                i if i < 0 => return false,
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
                                if let Some(f) = self.convert(data, info.presentation_time_us) {
                                    self.awaiting_first = false;
                                    out.push(f);
                                }
                            }
                        }
                        (api.release_output)(self.codec, i, false);
                    }
                    if info.flags & BUFFER_FLAG_END_OF_STREAM != 0 {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Queue one input buffer; false if none became available.
    fn queue(&mut self, data: &[u8], pts_us: u64, flags: u32, out: &mut Vec<VideoFrame>) -> bool {
        let api = self.api;
        for _ in 0..5 {
            // SAFETY: live codec; the input buffer is valid until queued and
            // the copy is bounded by its capacity.
            unsafe {
                let idx = (api.dequeue_input)(self.codec, 10_000);
                if idx >= 0 {
                    let mut cap = 0usize;
                    let p = (api.input_buffer)(self.codec, idx as usize, &mut cap);
                    if p.is_null() || cap < data.len() {
                        // Cannot hold the access unit: hand the buffer back empty.
                        (api.queue_input)(self.codec, idx as usize, 0, 0, pts_us, 0);
                        return false;
                    }
                    std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
                    return (api.queue_input)(self.codec, idx as usize, 0, data.len(), pts_us, flags) == 0;
                }
            }
            // No free input buffer: the codec is waiting for us to take pictures.
            self.drain(out, 0);
        }
        false
    }
}

impl Drop for AndroidH264Decoder {
    fn drop(&mut self) {
        // SAFETY: the codec is stopped and deleted exactly once.
        unsafe {
            (self.api.stop)(self.codec);
            (self.api.delete)(self.codec);
        }
    }
}

impl VideoDecoder for AndroidH264Decoder {
    fn decode(&mut self, data: &[u8], pts: f64) -> Vec<VideoFrame> {
        let mut out = Vec::new();
        let annexb = h264_to_annexb(data, &self.param_sets);
        if annexb.is_empty() {
            return out;
        }
        let pts_us = (pts * 1e6).round() as i64 as u64;
        self.queue(&annexb, pts_us, 0, &mut out);
        let wait = if self.awaiting_first { 5_000 } else { 0 };
        self.drain(&mut out, wait);
        out
    }

    fn end_of_stream(&mut self) -> Vec<VideoFrame> {
        let mut frames = Vec::new();
        if self.queue(&[], 0, BUFFER_FLAG_END_OF_STREAM, &mut frames) {
            let start = std::time::Instant::now();
            while start.elapsed() < std::time::Duration::from_secs(1) {
                if self.drain(&mut frames, 20_000) {
                    break;
                }
            }
        }
        // MSE may append again after endOfStream: back to the flushed state.
        // SAFETY: live codec.
        unsafe { (self.api.flush)(self.codec) };
        self.awaiting_first = true;
        frames
    }

    fn flush(&mut self) {
        // SAFETY: live codec.
        unsafe { (self.api.flush)(self.codec) };
        self.awaiting_first = true;
    }
}

/// Planes of a `w`x`h` picture cropped at (`cl`, `ct`) out of an NV12 /
/// NV21 buffer with the given stride and slice height, as RGBA.
fn semi_planar_to_rgba(data: &[u8], stride: usize, slice_height: usize, crop: (usize, usize, usize, usize), m: Matrix, full: bool, swap_uv: bool) -> Option<Vec<u8>> {
    let (cl, ct, w, h) = crop;
    let uv_base = stride * slice_height;
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    if w == 0 || h == 0 || stride < cl + w || data.len() < uv_base + stride * (ct / 2 + ch).saturating_sub(1) + (cl & !1) + cw * 2 {
        return None;
    }
    let mut u = vec![128u8; cw * ch];
    let mut v = vec![128u8; cw * ch];
    for y in 0..ch {
        let row = uv_base + (ct / 2 + y) * stride + (cl & !1);
        let src = data.get(row..row + cw * 2)?;
        for x in 0..cw {
            let (a, b) = (src[2 * x], src[2 * x + 1]);
            let (a, b) = if swap_uv { (b, a) } else { (a, b) };
            u[y * cw + x] = a;
            v[y * cw + x] = b;
        }
    }
    let y_off = ct * stride + cl;
    let y = data.get(y_off..)?;
    Some(yuv_to_rgba(&Planes { y, u: &u, v: &v, strides: [stride, cw, cw], hbd: false, shift: 0 }, w, h, 1, 1, m, full))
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
