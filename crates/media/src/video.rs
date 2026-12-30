//! Video decoding: AV1 through `rav1d` (the pure-Rust dav1d port the
//! image decoder already uses for AVIF), YUV → RGBA conversion, and the
//! decoded frame type the element paints.

use rav1d::include::dav1d::data::Dav1dData;
use rav1d::include::dav1d::dav1d::{Dav1dContext, Dav1dSettings};
use rav1d::include::dav1d::headers::{DAV1D_MC_BT2020_CL, DAV1D_MC_BT2020_NCL, DAV1D_MC_BT709, DAV1D_PIXEL_LAYOUT_I400, DAV1D_PIXEL_LAYOUT_I420, DAV1D_PIXEL_LAYOUT_I422};
use rav1d::include::dav1d::picture::Dav1dPicture;
use rav1d::src::lib::{dav1d_close, dav1d_data_create, dav1d_data_unref, dav1d_default_settings, dav1d_flush, dav1d_get_picture, dav1d_open, dav1d_picture_unref, dav1d_send_data};
use std::mem::MaybeUninit;
use std::ptr::NonNull;
use std::sync::Arc;

#[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd"))]
const EAGAIN: i32 = 35;
#[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd")))]
const EAGAIN: i32 = 11;

/// A decoded picture, straight RGBA.
#[derive(Clone)]
pub struct VideoFrame {
    pub pts: f64,
    pub timing: Option<crate::video_stats::FrameTiming>,
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<Vec<u8>>,
}

impl std::fmt::Debug for VideoFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "VideoFrame({}x{} @ {:.3})", self.width, self.height, self.pts)
    }
}

#[cfg(all(windows, feature = "lab-h264"))]
mod avc_lab;

#[cfg(all(windows, feature = "lab-h264"))]
static RENDERER_LAB: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Internal to the Windows renderer startup, after sandbox verification.
#[cfg(all(windows, feature = "lab-h264"))]
pub fn enable_renderer_lab() {
    RENDERER_LAB.store(true, std::sync::atomic::Ordering::Release);
}

#[cfg(all(windows, feature = "lab-h264"))]
fn use_lab() -> bool {
    RENDERER_LAB.load(std::sync::atomic::Ordering::Acquire) && !crate::mf::h264_available()
}

/// Keep the full RFC 6381 identifier until the decoder has checked it.
/// The experimental path only handles avc1 with a subset of AVC profiles.
pub fn accepts_codec_string(codec: &str, identifier: &str) -> bool {
    #[cfg(all(windows, feature = "lab-h264"))]
    if codec == "h264" && use_lab() {
        return avc_lab::accepts_codec_string(identifier);
    }
    let _ = (codec, identifier);
    true
}

/// A software-only AVC path must not reorder a page's WebM sources.
pub fn using_software_avc() -> bool {
    #[cfg(all(windows, feature = "lab-h264"))]
    { use_lab() }
    #[cfg(not(all(windows, feature = "lab-h264")))]
    { false }
}

/// Check the init segment before recording an unsupported MSE generation.
pub(crate) fn accepts_init(codec: &str, config: &[u8]) -> bool {
    #[cfg(all(windows, feature = "lab-h264"))]
    if codec == "h264" && use_lab() {
        return avc_lab::supports_config(config);
    }
    let _ = (codec, config);
    true
}

/// Apply the software decoder limit before copying a demuxed sample into
/// the queue. Other decoders retain their existing buffering policies.
pub(crate) fn packet_fits(codec: &str, len: usize) -> bool {
    #[cfg(all(windows, feature = "lab-h264"))]
    if codec == "h264" && use_lab() {
        return len <= avc_lab::PACKET_LIMIT;
    }
    let _ = (codec, len);
    true
}

/// Can this build decode the picture of `codec` ("av1", "vp9", "h264")?
/// AV1 (rav1d) and VP9 (rusty_vp9) everywhere; H.264 through the
/// operating system's decoder (Media Foundation on Windows, VideoToolbox
/// on macOS, the NDK `AMediaCodec` on Android).
pub fn can_decode_video(codec: &str) -> bool {
    match codec {
        "av1" | "vp9" => true,
        "h264" => h264_available(),
        _ => false,
    }
}

/// How many videos can have a decoder at once in this process, if that is few.
pub fn stream_limit() -> Option<usize> {
    #[cfg(target_os = "android")]
    { (crate::android_avc::capability() == Some(true)).then_some(crate::android_avc::MAX_STREAMS) }
    #[cfg(not(target_os = "android"))]
    { None }
}

/// What a player fails with when every decoder is in use: a later try can do.
pub const NONE_FREE: &str = "no video decoder is free";

static ALL_IN_USE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// For tests: as if other pages had every decoder.
pub fn set_all_in_use(on: bool) {
    ALL_IN_USE.store(on, std::sync::atomic::Ordering::SeqCst);
}

/// Did [`new_decoder`] just fail on this thread because all are in use?
pub(crate) fn none_free() -> bool {
    #[cfg(target_os = "android")]
    if crate::android_avc::take_busy() { return true; }
    ALL_IN_USE.load(std::sync::atomic::Ordering::SeqCst)
}

/// Is a platform H.264 decoder usable? (Probed once per process.)
#[cfg(windows)]
fn h264_available() -> bool {
    #[cfg(feature = "lab-h264")]
    if use_lab() {
        return true;
    }
    crate::mf::h264_available()
}

#[cfg(target_os = "android")]
fn h264_available() -> bool {
    crate::android_codec::h264_available()
}

#[cfg(target_os = "macos")]
fn h264_available() -> bool {
    crate::vt::h264_available()
}

#[cfg(not(any(windows, target_os = "android", target_os = "macos")))]
fn h264_available() -> bool {
    false
}

/// `MediaSource.isTypeSupported` only: hides VP9 / AV1 where H.264
/// decodes natively, so adaptive players pick the hardware stream.
/// `canPlayType` and `<source>` selection do not use this; they answer by
/// real decodability (`can_decode_video`). A track already selected keeps
/// its decoder. `RH_VIDEO_CODECS=all` keeps VP9 / AV1 advertised.
pub fn mse_advertises_codec(codec: &str) -> bool {
    if matches!(codec, "h264" | "vp8" | "vp9" | "av1") {
        use std::sync::OnceLock;
        static ALL: OnceLock<bool> = OnceLock::new();
        let all = *ALL.get_or_init(|| std::env::var("RH_VIDEO_CODECS").as_deref() == Ok("all"));
        // Software AVC is experimental and must never suppress native WebM choices.
        #[cfg(all(windows, feature = "lab-h264"))]
        let all = all || use_lab();
        return advertises(codec, h264_available(), all);
    }
    true
}

/// H.264 is advertised only where a decoder exists; the royalty-free
/// codecs are hidden from MSE when H.264 is available, so
/// sites pick the hardware-decoded stream.
fn advertises(codec: &str, h264_available: bool, allow_all: bool) -> bool {
    match codec {
        "h264" => h264_available,
        "vp8" => false,
        "vp9" | "av1" => allow_all || !h264_available,
        _ => true,
    }
}

#[cfg(test)]
#[test]
fn codec_advertisements_follow_decoder_availability() {
    for codec in ["vp9", "av1"] {
        assert!(!advertises(codec, true, false));
        assert!(advertises(codec, false, false));
        assert!(advertises(codec, true, true));
    }
    assert!(advertises("h264", true, false));
    assert!(!advertises("h264", false, false));
    assert!(!advertises("h264", false, true));
    assert!(!advertises("vp8", false, false));
    assert!(!advertises("vp8", true, true));
    assert!(advertises("opus", true, false));
}

/// A streaming video decoder: one coded frame (access unit) in, the
/// pictures that came out of it (display order) back.
pub trait VideoDecoder: Send {
    fn decode(&mut self, data: &[u8], pts: f64) -> Vec<VideoFrame>;
    /// Distinguish a fatal decode failure from normal frame reordering.
    fn failed(&self) -> bool { false }
    /// Emit pictures held for reordering at the end of the coded stream.
    fn end_of_stream(&mut self) -> Vec<VideoFrame> { Vec::new() }
    /// Drop decoder state (seek).
    fn flush(&mut self);
}

impl VideoDecoder for Av1Decoder {
    fn decode(&mut self, data: &[u8], pts: f64) -> Vec<VideoFrame> {
        Av1Decoder::decode(self, data, pts)
    }
    fn flush(&mut self) {
        Av1Decoder::flush(self)
    }
}

/// A decoder for `codec`; `config` is the container's codec configuration
/// (avcC for H.264; unused by AV1 / VP9, whose headers are in-band).
pub fn new_decoder(codec: &str, config: &[u8]) -> Option<Box<dyn VideoDecoder>> {
    if ALL_IN_USE.load(std::sync::atomic::Ordering::SeqCst) { return None; }
    match codec {
        "av1" => Av1Decoder::new().map(|d| Box::new(d) as Box<dyn VideoDecoder>),
        "vp9" => Some(Box::new(Vp9Decoder { dec: rusty_vp9::Vp9Decoder::new() })),
        #[cfg(all(windows, feature = "lab-h264"))]
        "h264" if use_lab() => avc_lab::Avc::new(config).map(|d| Box::new(d) as Box<dyn VideoDecoder>),
        #[cfg(windows)]
        "h264" => crate::mf::MfH264Decoder::new(config).map(|d| Box::new(d) as Box<dyn VideoDecoder>),
        #[cfg(target_os = "macos")]
        "h264" => crate::vt::VtH264Decoder::new(config).map(|d| Box::new(d) as Box<dyn VideoDecoder>),
        #[cfg(target_os = "android")]
        "h264" => crate::android_codec::new_h264_decoder(config),
        _ => {
            let _ = config;
            None
        }
    }
}

/// Is this coded frame a random access point?
pub fn is_key(codec: &str, data: &[u8]) -> bool {
    match codec {
        "av1" => av1_is_key(data),
        "vp9" => vp9_is_key(data),
        "h264" => h264_is_key(data),
        _ => true,
    }
}

/// Does this AV1 temporal unit hold a key frame (a sequence header or a
/// KEY_FRAME frame header)?
pub fn av1_is_key(data: &[u8]) -> bool {
    let mut p = 0usize;
    while p < data.len() {
        let h = data[p];
        let ty = (h >> 3) & 0x0f;
        if ty == 1 {
            return true;
        }
        let ext = h & 0x04 != 0;
        let has_size = h & 0x02 != 0;
        p += 1 + ext as usize;
        if !has_size {
            break;
        }
        let mut size = 0usize;
        let mut shift = 0;
        while p < data.len() {
            let b = data[p];
            p += 1;
            size |= ((b & 0x7f) as usize) << shift;
            shift += 7;
            if b & 0x80 == 0 || shift > 56 {
                break;
            }
        }
        if ty == 6 || ty == 3 {
            if let Some(&b) = data.get(p) {
                return b & 0x80 == 0 && (b >> 5) & 0x03 == 0;
            }
        }
        p += size;
    }
    false
}

/// VP9 uncompressed header: frame_marker, profile, show_existing_frame,
/// frame_type (0 = KEY_FRAME).
pub fn vp9_is_key(data: &[u8]) -> bool {
    let Some(&b) = data.first() else { return false };
    if b >> 6 != 2 {
        return false;
    }
    let profile = ((b >> 5) & 1) | (((b >> 4) & 1) << 1);
    let mut bit = 3; // next bit position (from the MSB side: 7 - consumed)
    if profile == 3 {
        bit -= 1; // reserved zero
    }
    let show_existing = (b >> bit) & 1;
    if show_existing == 1 {
        return false;
    }
    (b >> (bit - 1)) & 1 == 0
}

/// H.264 access unit (length-prefixed AVCC or Annex B) with an IDR slice.
pub fn h264_is_key(data: &[u8]) -> bool {
    h264_nals(data).any(|n| n.first().is_some_and(|h| h & 0x1f == 5))
}

/// Does `data` split exactly into non-empty 4-byte length-prefixed NAL
/// units? (A sample whose first NAL is 256..=511 bytes long starts with
/// `00 00 01`, so a start-code prefix alone does not mean Annex B.)
fn chains_as_length_prefixed(data: &[u8]) -> bool {
    let mut p = 0;
    while p + 4 <= data.len() {
        let n = u32::from_be_bytes([data[p], data[p + 1], data[p + 2], data[p + 3]]) as usize;
        p += 4;
        if n == 0 || n > data.len() - p || data[p] & 0x80 != 0 {
            return false;
        }
        p += n;
    }
    p == data.len() && !data.is_empty()
}

/// NAL units of an access unit: Annex B (start codes) or 4-byte
/// length-prefixed (MP4 / Matroska).
pub fn h264_nals(data: &[u8]) -> Box<dyn Iterator<Item = &[u8]> + '_> {
    let annexb = (data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1])) && !chains_as_length_prefixed(data);
    if annexb {
        let mut starts = Vec::new();
        let mut i = 0;
        while i + 3 <= data.len() {
            if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
                starts.push(i + 3);
                i += 3;
            } else {
                i += 1;
            }
        }
        let mut out: Vec<&[u8]> = Vec::new();
        for (k, &s) in starts.iter().enumerate() {
            let mut e = starts.get(k + 1).map(|&n| n - 3).unwrap_or(data.len());
            while e > s && data[e - 1] == 0 {
                e -= 1;
            }
            out.push(&data[s..e]);
        }
        Box::new(out.into_iter())
    } else {
        let mut out: Vec<&[u8]> = Vec::new();
        let mut p = 0;
        while p + 4 <= data.len() {
            let n = u32::from_be_bytes([data[p], data[p + 1], data[p + 2], data[p + 3]]) as usize;
            p += 4;
            if n == 0 || p + n > data.len() {
                break;
            }
            out.push(&data[p..p + n]);
            p += n;
        }
        Box::new(out.into_iter())
    }
}

/// SPS / PPS NAL units of an avcC record.
pub fn avcc_parameter_sets(avcc: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    if avcc.len() < 7 || avcc[0] != 1 {
        return out;
    }
    let mut p = 5;
    let nsps = (avcc[p] & 0x1f) as usize;
    p += 1;
    for _ in 0..nsps {
        if p + 2 > avcc.len() {
            return out;
        }
        let n = u16::from_be_bytes([avcc[p], avcc[p + 1]]) as usize;
        p += 2;
        if p + n > avcc.len() {
            return out;
        }
        out.push(avcc[p..p + n].to_vec());
        p += n;
    }
    if p >= avcc.len() {
        return out;
    }
    let npps = avcc[p] as usize;
    p += 1;
    for _ in 0..npps {
        if p + 2 > avcc.len() {
            return out;
        }
        let n = u16::from_be_bytes([avcc[p], avcc[p + 1]]) as usize;
        p += 2;
        if p + n > avcc.len() {
            return out;
        }
        out.push(avcc[p..p + n].to_vec());
        p += n;
    }
    out
}

/// Coded size of an H.264 SPS NAL unit (header byte included) as the
/// visible picture: macroblock size minus frame cropping.
pub fn h264_sps_dimensions(sps: &[u8]) -> Option<(u32, u32)> {
    struct Bits {
        d: Vec<u8>,
        pos: usize,
    }
    impl Bits {
        fn bit(&mut self) -> Option<u32> {
            let b = *self.d.get(self.pos / 8)?;
            let v = (b >> (7 - self.pos % 8)) & 1;
            self.pos += 1;
            Some(v as u32)
        }
        fn bits(&mut self, n: u32) -> Option<u32> {
            let mut v = 0;
            for _ in 0..n {
                v = (v << 1) | self.bit()?;
            }
            Some(v)
        }
        fn ue(&mut self) -> Option<u32> {
            let mut zeros = 0;
            while self.bit()? == 0 {
                zeros += 1;
                if zeros > 31 {
                    return None;
                }
            }
            Some(((1u64 << zeros) - 1 + self.bits(zeros)? as u64) as u32)
        }
        fn se(&mut self) -> Option<i32> {
            let k = self.ue()?;
            Some(if k & 1 == 1 { k.div_ceil(2) as i32 } else { -((k / 2) as i32) })
        }
    }
    if sps.first().map(|h| h & 0x1f) != Some(7) || sps.len() < 5 {
        return None;
    }
    // Remove emulation-prevention bytes (00 00 03 -> 00 00).
    let mut rbsp = Vec::with_capacity(sps.len());
    let mut zeros = 0;
    for &b in &sps[1..] {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        rbsp.push(b);
    }
    let mut r = Bits { d: rbsp, pos: 0 };
    let profile = r.bits(8)?;
    r.bits(16)?; // constraint flags + level_idc
    r.ue()?; // seq_parameter_set_id
    let mut chroma = 1;
    if matches!(profile, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135) {
        chroma = r.ue()?;
        if chroma == 3 {
            r.bit()?; // separate_colour_plane_flag
        }
        r.ue()?; // bit_depth_luma_minus8
        r.ue()?; // bit_depth_chroma_minus8
        r.bit()?; // qpprime_y_zero_transform_bypass_flag
        if r.bit()? == 1 {
            for i in 0..if chroma != 3 { 8 } else { 12 } {
                if r.bit()? == 1 {
                    let (mut last, mut next) = (8i32, 8i32);
                    for _ in 0..if i < 6 { 16 } else { 64 } {
                        if next != 0 {
                            next = (last + r.se()? + 256) % 256;
                        }
                        if next != 0 {
                            last = next;
                        }
                    }
                }
            }
        }
    }
    r.ue()?; // log2_max_frame_num_minus4
    match r.ue()? {
        0 => {
            r.ue()?;
        }
        1 => {
            r.bit()?;
            r.se()?;
            r.se()?;
            for _ in 0..r.ue()?.min(255) {
                r.se()?;
            }
        }
        _ => {}
    }
    r.ue()?; // max_num_ref_frames
    r.bit()?; // gaps_in_frame_num_value_allowed_flag
    let width_mbs = r.ue()?.checked_add(1)?;
    let height_units = r.ue()?.checked_add(1)?;
    let frame_mbs_only = r.bit()?;
    if frame_mbs_only == 0 {
        r.bit()?; // mb_adaptive_frame_field_flag
    }
    r.bit()?; // direct_8x8_inference_flag
    let (mut left, mut right, mut top, mut bottom) = (0, 0, 0, 0);
    if r.bit()? == 1 {
        left = r.ue()?;
        right = r.ue()?;
        top = r.ue()?;
        bottom = r.ue()?;
    }
    let crop_x = if chroma == 0 || chroma == 3 { 1 } else { 2 };
    let crop_y = (2 - frame_mbs_only) * if chroma == 1 { 2 } else { 1 };
    let w = (width_mbs * 16).checked_sub(crop_x * (left + right))?;
    let h = ((2 - frame_mbs_only) * height_units * 16).checked_sub(crop_y * (top + bottom))?;
    (w > 0 && h > 0 && w <= 16384 && h <= 16384).then_some((w, h))
}

/// An access unit as an Annex B byte stream, with the avcC parameter sets
/// in front of key frames (what OS decoders expect).
pub fn h264_to_annexb(data: &[u8], param_sets: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 64);
    if h264_is_key(data) {
        for ps in param_sets {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(ps);
        }
    }
    for n in h264_nals(data) {
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(n);
    }
    out
}

// ------------------------------------------------------------------- VP9

struct Vp9Decoder {
    dec: rusty_vp9::Vp9Decoder,
}

impl VideoDecoder for Vp9Decoder {
    fn decode(&mut self, data: &[u8], pts: f64) -> Vec<VideoFrame> {
        let mut out = Vec::new();
        if self.dec.push(data, Some((pts * 1e6).round() as i64)).is_err() {
            return out;
        }
        while let Ok(f) = self.dec.next_frame() {
            let p = f.pts.map(|t| t as f64 / 1e6).unwrap_or(pts);
            if f.planes.len() < 3 {
                continue;
            }
            let shift = f.bit_depth.saturating_sub(8);
            let conversion = crate::video_stats::clock();
            let rgba = yuv_to_rgba(
                &Planes { y: &f.planes[0], u: &f.planes[1], v: &f.planes[2], strides: [f.strides[0], f.strides[1], f.strides[2]], hbd: f.bit_depth > 8, shift },
                f.width as usize,
                f.height as usize,
                f.subsampling_x as usize,
                f.subsampling_y as usize,
                if f.height >= 720 { Matrix::Bt709 } else { Matrix::Bt601 },
                false,
            );
            out.push(VideoFrame { timing: crate::video_stats::FrameTiming::converted(conversion), pts: p, width: f.width, height: f.height, rgba: Arc::new(rgba) });
        }
        out
    }
    fn flush(&mut self) {
        self.dec = rusty_vp9::Vp9Decoder::new();
    }
}

#[derive(Clone, Copy)]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) enum Matrix {
    Bt601,
    Bt709,
    Bt2020,
}

pub(crate) struct Planes<'a> {
    pub y: &'a [u8],
    pub u: &'a [u8],
    pub v: &'a [u8],
    /// Bytes per row.
    pub strides: [usize; 3],
    /// Samples are little-endian u16.
    pub hbd: bool,
    /// Right shift to 8 bits.
    pub shift: u32,
}

#[derive(Clone, Copy)]
struct Coefficients {
    yo: i32,
    yk: i32,
    crr: i32,
    cbb: i32,
    cgr: i32,
    cgb: i32,
}

impl Coefficients {
    fn new(m: Matrix, full: bool) -> Self {
        let (kr, kb) = match m {
            Matrix::Bt709 => (0.2126f32, 0.0722f32),
            Matrix::Bt2020 => (0.2627, 0.0593),
            Matrix::Bt601 => (0.299, 0.114),
        };
        let kg = 1.0 - kr - kb;
        let (ys, cs, yo) = if full { (1.0f32, 1.0f32, 0i32) } else { (255.0 / 219.0, 255.0 / 224.0, 16) };
        let crr = (2.0 * (1.0 - kr) * cs * 1024.0) as i32;
        let cbb = (2.0 * (1.0 - kb) * cs * 1024.0) as i32;
        let cgr = (2.0 * (1.0 - kr) * kr / kg * cs * 1024.0) as i32;
        let cgb = (2.0 * (1.0 - kb) * kb / kg * cs * 1024.0) as i32;
        let yk = (ys * 1024.0) as i32;
        Self { yo, yk, crr, cbb, cgr, cgb }
    }

    #[inline]
    fn pixel(self, y: i32, u: i32, v: i32) -> [u8; 4] {
        let yy = (y - self.yo) * self.yk;
        let r = (yy + self.crr * v) >> 10;
        let g = (yy - self.cgr * v - self.cgb * u) >> 10;
        let b = (yy + self.cbb * u) >> 10;
        [r.clamp(0, 255) as u8, g.clamp(0, 255) as u8, b.clamp(0, 255) as u8, 255]
    }

    fn row_420(self, y: &[u8], u: &[u8], v: &[u8], dst: &mut [u8]) {
        #[cfg(target_arch = "x86_64")]
        let first = self.row_420_sse2(y, u, v, dst);
        #[cfg(target_arch = "aarch64")]
        let first = self.row_neon(y, Chroma::Planar(u, v), dst);
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        let first = 0;
        for x in first..y.len() {
            let pixel = self.pixel(y[x].into(), i32::from(u[x / 2]) - 128, i32::from(v[x / 2]) - 128);
            dst[4 * x..4 * x + 4].copy_from_slice(&pixel);
        }
    }

    // SSE2 is part of the x86-64 baseline. PMADDWD computes two terms
    // of the fixed-point dot product per lane without losing precision.
    #[cfg(target_arch = "x86_64")]
    fn row_420_sse2(self, y: &[u8], u: &[u8], v: &[u8], dst: &mut [u8]) -> usize {
        use std::arch::x86_64::*;
        // SAFETY: the chunks provide exactly 8 luma samples, 4 samples
        // of each chroma plane and space for the two 16-byte stores.
        unsafe {
            let zero = _mm_setzero_si128();
            let pair = |a: i32, b: i32| _mm_set1_epi32(i32::from(a as u16) | (b << 16));
            let red = pair(self.yk, self.crr);
            let blue = pair(self.yk, self.cbb);
            let green = pair(-self.cgb, -self.cgr);
            let luma = pair(self.yk, 0);
            let chroma = |src: &[u8]| {
                let four = _mm_cvtsi32_si128(i32::from_ne_bytes(src.try_into().unwrap()));
                let words = _mm_sub_epi16(_mm_unpacklo_epi8(four, zero), _mm_set1_epi16(128));
                _mm_unpacklo_epi16(words, words)
            };
            let bytes = |lo, hi| {
                let words = _mm_packs_epi32(_mm_srai_epi32(lo, 10), _mm_srai_epi32(hi, 10));
                _mm_packus_epi16(words, words)
            };
            let mut count = 0;
            for (((ys, us), vs), out) in y.chunks_exact(8).zip(u.chunks_exact(4)).zip(v.chunks_exact(4)).zip(dst.chunks_exact_mut(32)) {
                let eight = _mm_loadl_epi64(ys.as_ptr().cast());
                let y = _mm_sub_epi16(_mm_unpacklo_epi8(eight, zero), _mm_set1_epi16(self.yo as i16));
                let (u, v) = (chroma(us), chroma(vs));
                let r = bytes(_mm_madd_epi16(_mm_unpacklo_epi16(y, v), red), _mm_madd_epi16(_mm_unpackhi_epi16(y, v), red));
                let b = bytes(_mm_madd_epi16(_mm_unpacklo_epi16(y, u), blue), _mm_madd_epi16(_mm_unpackhi_epi16(y, u), blue));
                let g = bytes(
                    _mm_add_epi32(_mm_madd_epi16(_mm_unpacklo_epi16(y, zero), luma), _mm_madd_epi16(_mm_unpacklo_epi16(u, v), green)),
                    _mm_add_epi32(_mm_madd_epi16(_mm_unpackhi_epi16(y, zero), luma), _mm_madd_epi16(_mm_unpackhi_epi16(u, v), green)),
                );
                let rg = _mm_unpacklo_epi8(r, g);
                let ba = _mm_unpacklo_epi8(b, _mm_set1_epi8(-1));
                _mm_storeu_si128(out.as_mut_ptr().cast(), _mm_unpacklo_epi16(rg, ba));
                _mm_storeu_si128(out.as_mut_ptr().add(16).cast(), _mm_unpackhi_epi16(rg, ba));
                count += 8;
            }
            count
        }
    }
}

impl Coefficients {
    /// One row of semi-planar 4:2:0 (`uv` holds interleaved chroma pairs,
    /// U first unless `swap`), without a separate de-interleave pass.
    fn row_semi_planar(self, y: &[u8], uv: &[u8], swap: bool, dst: &mut [u8]) {
        #[cfg(target_arch = "aarch64")]
        let first = self.row_neon(y, Chroma::Interleaved(uv, swap), dst);
        #[cfg(not(target_arch = "aarch64"))]
        let first = 0;
        for x in first..y.len() {
            let (a, b) = (uv[2 * (x / 2)], uv[2 * (x / 2) + 1]);
            let (u, v) = if swap { (b, a) } else { (a, b) };
            let pixel = self.pixel(y[x].into(), i32::from(u) - 128, i32::from(v) - 128);
            dst[4 * x..4 * x + 4].copy_from_slice(&pixel);
        }
    }

    /// NEON conversion of 16 pixels per step with the same fixed-point
    /// arithmetic as `pixel`; returns how many pixels were written.
    #[cfg(target_arch = "aarch64")]
    fn row_neon(self, y: &[u8], chroma: Chroma, dst: &mut [u8]) -> usize {
        use std::arch::aarch64::*;
        let (yk, crr, cbb, cgr, cgb) = (self.yk as i16, self.crr as i16, self.cbb as i16, self.cgr as i16, self.cgb as i16);
        // Eight pixels: luma minus offset, chroma already centred and widened.
        // SAFETY: NEON is part of the aarch64 baseline; the callers below
        // only pass vectors read from in-bounds slices.
        unsafe {
            let convert = |y: int16x8_t, u: int16x8_t, v: int16x8_t| -> uint8x8x4_t {
                let channel = |lo: int32x4_t, hi: int32x4_t| {
                    let f = |a: int32x4_t| vqmovun_s32(vshrq_n_s32::<10>(a));
                    vqmovn_u16(vcombine_u16(f(lo), f(hi)))
                };
                let (yl, yh) = (vmull_n_s16(vget_low_s16(y), yk), vmull_n_s16(vget_high_s16(y), yk));
                let r = channel(vmlal_n_s16(yl, vget_low_s16(v), crr), vmlal_n_s16(yh, vget_high_s16(v), crr));
                let b = channel(vmlal_n_s16(yl, vget_low_s16(u), cbb), vmlal_n_s16(yh, vget_high_s16(u), cbb));
                let gl = vmlsl_n_s16(vmlsl_n_s16(yl, vget_low_s16(v), cgr), vget_low_s16(u), cgb);
                let gh = vmlsl_n_s16(vmlsl_n_s16(yh, vget_high_s16(v), cgr), vget_high_s16(u), cgb);
                let g = channel(gl, gh);
                uint8x8x4_t(r, g, b, vdup_n_u8(255))
            };
            let yo = vdupq_n_s16(self.yo as i16);
            let centre = vdupq_n_s16(128);
            let mut x = 0;
            while x + 16 <= y.len() && dst.len() >= 4 * (x + 16) {
                let (cu, cv) = match chroma {
                    Chroma::Planar(u, v) => {
                        if u.len() < x / 2 + 8 || v.len() < x / 2 + 8 {
                            break;
                        }
                        (vld1_u8(u.as_ptr().add(x / 2)), vld1_u8(v.as_ptr().add(x / 2)))
                    }
                    Chroma::Interleaved(uv, swap) => {
                        if uv.len() < 2 * (x / 2 + 8) {
                            break;
                        }
                        let p = vld2_u8(uv.as_ptr().add(x));
                        if swap { (p.1, p.0) } else { (p.0, p.1) }
                    }
                };
                let cu = vsubq_s16(vreinterpretq_s16_u16(vmovl_u8(cu)), centre);
                let cv = vsubq_s16(vreinterpretq_s16_u16(vmovl_u8(cv)), centre);
                let (u2, v2) = (vzipq_s16(cu, cu), vzipq_s16(cv, cv));
                let luma = vld1q_u8(y.as_ptr().add(x));
                let y_lo = vsubq_s16(vreinterpretq_s16_u16(vmovl_u8(vget_low_u8(luma))), yo);
                let y_hi = vsubq_s16(vreinterpretq_s16_u16(vmovl_u8(vget_high_u8(luma))), yo);
                vst4_u8(dst.as_mut_ptr().add(4 * x), convert(y_lo, u2.0, v2.0));
                vst4_u8(dst.as_mut_ptr().add(4 * x + 32), convert(y_hi, u2.1, v2.1));
                x += 16;
            }
            x
        }
    }
}

/// Chroma source of a row for the NEON converter.
#[cfg(target_arch = "aarch64")]
enum Chroma<'a> {
    Planar(&'a [u8], &'a [u8]),
    /// Interleaved pairs; true when V comes first.
    Interleaved(&'a [u8], bool),
}

/// Planar YUV → RGBA (integer arithmetic).
pub(crate) fn yuv_to_rgba(p: &Planes, w: usize, h: usize, ssx: usize, ssy: usize, m: Matrix, full: bool) -> Vec<u8> {
    let coeff = Coefficients::new(m, full);
    let get = |plane: &[u8], stride: usize, x: usize, y: usize| -> i32 {
        if p.hbd {
            let i = y * stride + x * 2;
            match plane.get(i..i + 2) {
                Some(b) => (u16::from_le_bytes([b[0], b[1]]) >> p.shift) as i32,
                None => 128,
            }
        } else {
            plane.get(y * stride + x).copied().unwrap_or(128) as i32
        }
    };
    let mut rgba = vec![255u8; w * h * 4];
    for y in 0..h {
        let cy = y >> ssy;
        if !p.hbd && ssx == 1 && ssy == 1 {
            let cw = w.div_ceil(2);
            let row = |plane: usize, y: usize, width: usize| {
                let start = y * p.strides[plane];
                [p.y, p.u, p.v][plane].get(start..start + width)
            };
            if let (Some(ys), Some(us), Some(vs)) = (row(0, y, w), row(1, cy, cw), row(2, cy, cw)) {
                coeff.row_420(ys, us, vs, &mut rgba[y * w * 4..(y + 1) * w * 4]);
                continue;
            }
        }
        for x in 0..w {
            let cx = x >> ssx;
            let yy = get(p.y, p.strides[0], x, y);
            let u = get(p.u, p.strides[1], cx, cy) - 128;
            let v = get(p.v, p.strides[2], cx, cy) - 128;
            let o = (y * w + x) * 4;
            rgba[o..o + 4].copy_from_slice(&coeff.pixel(yy, u, v));
        }
    }
    rgba
}

/// NV12 (Y plane + interleaved UV) → RGBA.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn nv12_to_rgba(data: &[u8], stride: usize, w: usize, h: usize, uv_offset: usize, m: Matrix) -> Vec<u8> {
    // De-interleave the chroma into U and V planes, then reuse the planar path.
    let cw = w.div_ceil(2);
    let ch = h.div_ceil(2);
    let mut u = vec![128u8; cw * ch];
    let mut v = vec![128u8; cw * ch];
    for y in 0..ch {
        for x in 0..cw {
            let i = uv_offset + y * stride + x * 2;
            if let Some(b) = data.get(i..i + 2) {
                u[y * cw + x] = b[0];
                v[y * cw + x] = b[1];
            }
        }
    }
    yuv_to_rgba(&Planes { y: data, u: &u, v: &v, strides: [stride, cw, cw], hbd: false, shift: 0 }, w, h, 1, 1, m, false)
}

/// Semi-planar 4:2:0 (NV12, or NV21 with `swap_uv`) → RGBA, reading the
/// interleaved chroma rows directly. `y` and `uv` start at the top-left
/// visible sample of their planes; strides are in bytes.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn semi_planar_to_rgba_rows(y: &[u8], y_stride: usize, uv: &[u8], uv_stride: usize, w: usize, h: usize, m: Matrix, full: bool, swap_uv: bool) -> Option<Vec<u8>> {
    let coeff = Coefficients::new(m, full);
    let cw2 = w.div_ceil(2) * 2;
    let mut rgba = vec![255u8; w * h * 4];
    for row in 0..h {
        let ys = y.get(row * y_stride..row * y_stride + w)?;
        let cs = uv.get((row / 2) * uv_stride..(row / 2) * uv_stride + cw2)?;
        coeff.row_semi_planar(ys, cs, swap_uv, &mut rgba[row * w * 4..(row + 1) * w * 4]);
    }
    Some(rgba)
}

/// A streaming AV1 decoder.
pub struct Av1Decoder {
    ctx: Option<Dav1dContext>,
}

// The context is only used from the thread that owns the decoder.
unsafe impl Send for Av1Decoder {}

impl Av1Decoder {
    pub fn new() -> Option<Av1Decoder> {
        // SAFETY: dav1d C-ABI calls with pointers to live locals.
        unsafe {
            let mut s = MaybeUninit::<Dav1dSettings>::uninit();
            dav1d_default_settings(NonNull::new(s.as_mut_ptr())?);
            let mut s = s.assume_init();
            let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).min(4);
            s.n_threads = threads as i32;
            s.max_frame_delay = 1;
            let mut ctx: Option<Dav1dContext> = None;
            if dav1d_open(Some(NonNull::from(&mut ctx)), Some(NonNull::from(&mut s))).0 < 0 {
                return None;
            }
            ctx?;
            Some(Av1Decoder { ctx })
        }
    }

    /// Decode one temporal unit (a container frame); returns the pictures
    /// that came out (usually one).
    pub fn decode(&mut self, data: &[u8], pts: f64) -> Vec<VideoFrame> {
        let mut out = Vec::new();
        let Some(c) = self.ctx else { return out };
        if data.is_empty() {
            return out;
        }
        // SAFETY: as in `new`; the data buffer is created by dav1d and
        // every picture is unreferenced after conversion.
        unsafe {
            let mut d = Dav1dData::default();
            let ptr = dav1d_data_create(Some(NonNull::from(&mut d)), data.len());
            if ptr.is_null() {
                return out;
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
            d.m.timestamp = (pts * 1e6).round() as i64;
            for _ in 0..64 {
                if d.sz > 0 {
                    let r = dav1d_send_data(Some(c), Some(NonNull::from(&mut d))).0;
                    if r < 0 && r != -EAGAIN {
                        break;
                    }
                }
                let mut pic = Dav1dPicture::default();
                let r = dav1d_get_picture(Some(c), Some(NonNull::from(&mut pic))).0;
                if r == 0 {
                    if let Some(f) = convert(&pic) {
                        out.push(f);
                    }
                    dav1d_picture_unref(Some(NonNull::from(&mut pic)));
                    continue;
                }
                if r != -EAGAIN || d.sz == 0 {
                    break;
                }
            }
            if d.sz > 0 {
                dav1d_data_unref(Some(NonNull::from(&mut d)));
            }
        }
        out
    }

    /// Drop decoder state (seek).
    pub fn flush(&mut self) {
        if let Some(c) = self.ctx {
            // SAFETY: live context.
            unsafe { dav1d_flush(c) };
        }
    }
}

impl Drop for Av1Decoder {
    fn drop(&mut self) {
        if self.ctx.is_some() {
            // SAFETY: closed once.
            unsafe { dav1d_close(Some(NonNull::from(&mut self.ctx))) };
        }
    }
}

/// YUV picture → RGBA (integer BT.601 / BT.709 / BT.2020, limited or full
/// range; high bit depth is reduced to 8 bits).
unsafe fn convert(pic: &Dav1dPicture) -> Option<VideoFrame> {
    let conversion = crate::video_stats::clock();
    let w = pic.p.w as usize;
    let h = pic.p.h as usize;
    if w == 0 || h == 0 || w * h > 8192 * 8192 {
        return None;
    }
    let hbd = pic.p.bpc > 8;
    let shift = pic.p.bpc.saturating_sub(8) as u32;
    let layout = pic.p.layout;
    let (full, mtrx) = match pic.seq_hdr {
        // SAFETY: the sequence header lives as long as the picture.
        Some(sh) => unsafe {
            let sh = sh.as_ref();
            (sh.color_range != 0, sh.mtrx)
        },
        None => (false, DAV1D_MC_BT709),
    };
    let matrix = match mtrx {
        DAV1D_MC_BT709 => Matrix::Bt709,
        DAV1D_MC_BT2020_NCL | DAV1D_MC_BT2020_CL => Matrix::Bt2020,
        _ => Matrix::Bt601,
    };
    let coeff = Coefficients::new(matrix, full);
    let py = pic.data[0]?.as_ptr() as *const u8;
    let (pu, pv) = if layout == DAV1D_PIXEL_LAYOUT_I400 { (py, py) } else { (pic.data[1]?.as_ptr() as *const u8, pic.data[2]?.as_ptr() as *const u8) };
    let ystride = pic.stride[0] as isize;
    let cstride = pic.stride[1] as isize;
    let (sx, sy) = match layout {
        DAV1D_PIXEL_LAYOUT_I420 => (1, 1),
        DAV1D_PIXEL_LAYOUT_I422 => (1, 0),
        _ => (0, 0),
    };
    let mut rgba = vec![255u8; w * h * 4];
    let sample = |base: *const u8, stride: isize, x: usize, y: usize| -> i32 {
        // SAFETY: (x, y) is inside the plane dav1d allocated.
        unsafe {
            let row = base.offset(y as isize * stride);
            if hbd {
                ((row as *const u16).add(x).read_unaligned() >> shift) as i32
            } else {
                *row.add(x) as i32
            }
        }
    };
    for y in 0..h {
        let cy = y >> sy;
        let o_row = y * w * 4;
        if layout == DAV1D_PIXEL_LAYOUT_I420 && !hbd {
            // SAFETY: dav1d owns these visible rows until picture_unref. Use
            // each signed stride separately, and expose only the visible width.
            let cw = w.div_ceil(2);
            unsafe {
                let ys = std::slice::from_raw_parts(py.offset(y as isize * ystride), w);
                let us = std::slice::from_raw_parts(pu.offset(cy as isize * cstride), cw);
                let vs = std::slice::from_raw_parts(pv.offset(cy as isize * cstride), cw);
                coeff.row_420(ys, us, vs, &mut rgba[o_row..o_row + w * 4]);
            }
            continue;
        }
        for x in 0..w {
            let yy = sample(py, ystride, x, y);
            let (u, v) = if layout == DAV1D_PIXEL_LAYOUT_I400 {
                (0, 0)
            } else {
                let cx = x >> sx;
                (sample(pu, cstride, cx, cy) - 128, sample(pv, cstride, cx, cy) - 128)
            };
            let o = o_row + x * 4;
            rgba[o..o + 4].copy_from_slice(&coeff.pixel(yy, u, v));
        }
    }
    Some(VideoFrame { timing: crate::video_stats::FrameTiming::converted(conversion), pts: pic.m.timestamp as f64 / 1e6, width: w as u32, height: h as u32, rgba: Arc::new(rgba) })
}

#[cfg(test)]
#[test]
fn block_conversion_matches_scalar_for_every_tail_length() {
    for width in 1..65 {
        let ys: Vec<_> = (0..width).map(|i| (i * 67) as u8).collect();
        let us: Vec<_> = (0..(width + 1) / 2).map(|i| (i * 41) as u8).collect();
        let vs: Vec<_> = us.iter().map(|v| 255 - v).collect();
        for m in [Matrix::Bt601, Matrix::Bt709, Matrix::Bt2020] {
            for full in [false, true] {
                let coeff = Coefficients::new(m, full);
                let mut out = vec![0; width * 4];
                coeff.row_420(&ys, &us, &vs, &mut out);
                for x in 0..width {
                    assert_eq!(out[x * 4..x * 4 + 4], coeff.pixel(ys[x].into(), i32::from(us[x / 2]) - 128, i32::from(vs[x / 2]) - 128));
                }
            }
        }
    }
}

#[cfg(test)]
#[test]
fn length_prefixed_samples_with_start_code_like_lengths_are_not_annexb() {
    // A 300-byte slice NAL: length field 00 00 01 2c.
    let mut avcc = vec![0, 0, 1, 0x2c, 0x41];
    avcc.resize(4 + 300, 0x9a);
    assert_eq!(h264_nals(&avcc).map(<[u8]>::len).collect::<Vec<_>>(), vec![300]);
    // A 1-byte access unit delimiter followed by an IDR slice.
    let avcc = [0, 0, 0, 1, 0x09, 0, 0, 0, 2, 0x65, 0x88];
    assert_eq!(h264_nals(&avcc).collect::<Vec<_>>(), vec![&[0x09][..], &[0x65, 0x88][..]]);
    assert!(h264_is_key(&avcc));
    // Real Annex B still splits on start codes.
    let annexb = [0, 0, 0, 1, 0x67, 0x42, 0, 0, 1, 0x65, 0x88];
    assert_eq!(h264_nals(&annexb).collect::<Vec<_>>(), vec![&[0x67, 0x42][..], &[0x65, 0x88][..]]);
}

#[cfg(test)]
#[test]
fn semi_planar_rows_match_the_scalar_pixel_path() {
    // Odd and even widths, odd height, padded strides, NV12 and NV21, with
    // pseudo-random samples covering the clamped extremes.
    let mut seed = 0x1234_5678u32;
    let mut next = move || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 24) as u8
    };
    for (w, h) in [(37usize, 5usize), (64, 4), (1, 1), (50, 3), (33, 2)] {
        let (ys, uvs) = (w + 7, w.div_ceil(2) * 2 + 6);
        let y: Vec<u8> = (0..ys * h).map(|_| next()).collect();
        let uv: Vec<u8> = (0..uvs * h.div_ceil(2)).map(|_| next()).collect();
        for m in [Matrix::Bt601, Matrix::Bt709, Matrix::Bt2020] {
            for full in [false, true] {
                for swap in [false, true] {
                    let out = semi_planar_to_rgba_rows(&y, ys, &uv, uvs, w, h, m, full, swap).unwrap();
                    let coeff = Coefficients::new(m, full);
                    for row in 0..h {
                        for x in 0..w {
                            let (a, b) = (uv[(row / 2) * uvs + 2 * (x / 2)], uv[(row / 2) * uvs + 2 * (x / 2) + 1]);
                            let (u, v) = if swap { (b, a) } else { (a, b) };
                            let want = coeff.pixel(y[row * ys + x].into(), i32::from(u) - 128, i32::from(v) - 128);
                            assert_eq!(out[(row * w + x) * 4..(row * w + x) * 4 + 4], want, "{w}x{h} {row},{x} swap {swap} full {full}");
                        }
                    }
                }
            }
        }
    }
    assert!(semi_planar_to_rgba_rows(&[0; 4], 2, &[0; 2], 2, 2, 4, Matrix::Bt601, false, false).is_none());
}
