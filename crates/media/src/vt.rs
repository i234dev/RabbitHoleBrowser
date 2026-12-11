//! H.264 decoding through macOS VideoToolbox (`VTDecompressionSession`;
//! hardware accelerated where the machine has a decoder, software
//! otherwise: VideoToolbox is always present on macOS). The C API is
//! declared by hand and linked as frameworks.
//!
//! VideoToolbox takes length-prefixed (AVCC) access units as stored in
//! MP4 / Matroska, so no Annex B conversion is done (an Annex B input is
//! rewritten to 4-byte lengths). It emits pictures in decode order: a small
//! reorder buffer sorted by presentation time restores presentation order.

use crate::video::{avcc_parameter_sets, h264_nals, yuv_to_rgba, Matrix, Planes, VideoDecoder, VideoFrame};
use std::ffi::c_void;
use std::sync::{Arc, Mutex, OnceLock};

type OSStatus = i32;
type CFTypeRef = *const c_void;

#[repr(C)]
#[derive(Clone, Copy)]
struct CMTime {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}

const CM_TIME_VALID: u32 = 1;
const CM_TIME_INVALID: CMTime = CMTime { value: 0, timescale: 0, flags: 0, epoch: 0 };
/// Presentation times are handed to VideoToolbox in nanoseconds.
const TIMESCALE: i32 = 1_000_000_000;

#[repr(C)]
struct CMSampleTimingInfo {
    duration: CMTime,
    presentation_time_stamp: CMTime,
    decode_time_stamp: CMTime,
}

#[repr(C)]
struct DecompressionOutputCallbackRecord {
    callback: extern "C" fn(*mut c_void, *mut c_void, OSStatus, u32, CFTypeRef, CMTime, CMTime),
    refcon: *mut c_void,
}

/// Opaque CoreFoundation callback tables (only their addresses are used).
#[repr(C)]
struct CFCallbacks {
    _opaque: [u8; 0],
}

const K_CF_NUMBER_SINT32_TYPE: isize = 3;
const K_CM_BLOCK_BUFFER_ASSURE_MEMORY_NOW: u32 = 1;
const K_CV_PIXEL_BUFFER_LOCK_READ_ONLY: u64 = 1;
const PIXEL_FORMAT_420V: u32 = u32::from_be_bytes(*b"420v");
const PIXEL_FORMAT_420F: u32 = u32::from_be_bytes(*b"420f");
const CODEC_TYPE_H264: u32 = u32::from_be_bytes(*b"avc1");
/// `kVTInvalidSessionErr` / `kVTVideoDecoderMalfunctionErr`: the session
/// died (system sleep, decoder crash) and must be recreated.
const VT_INVALID_SESSION: OSStatus = -12903;
const VT_DECODER_MALFUNCTION: OSStatus = -12911;

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFTypeDictionaryKeyCallBacks: CFCallbacks;
    static kCFTypeDictionaryValueCallBacks: CFCallbacks;
    static kCFBooleanTrue: CFTypeRef;
    fn CFRelease(cf: CFTypeRef);
    fn CFEqual(a: CFTypeRef, b: CFTypeRef) -> u8;
    fn CFNumberCreate(allocator: CFTypeRef, the_type: isize, value: *const c_void) -> CFTypeRef;
    fn CFDictionaryCreate(allocator: CFTypeRef, keys: *const CFTypeRef, values: *const CFTypeRef, count: isize, key_callbacks: *const CFCallbacks, value_callbacks: *const CFCallbacks) -> CFTypeRef;
}

#[link(name = "CoreMedia", kind = "framework")]
extern "C" {
    fn CMVideoFormatDescriptionCreateFromH264ParameterSets(allocator: CFTypeRef, count: usize, pointers: *const *const u8, sizes: *const usize, nal_unit_header_length: i32, out: *mut CFTypeRef) -> OSStatus;
    fn CMBlockBufferCreateWithMemoryBlock(allocator: CFTypeRef, memory_block: *mut c_void, block_length: usize, block_allocator: CFTypeRef, custom_source: *const c_void, offset: usize, data_length: usize, flags: u32, out: *mut CFTypeRef) -> OSStatus;
    fn CMBlockBufferReplaceDataBytes(source: *const c_void, block: CFTypeRef, offset: usize, length: usize) -> OSStatus;
    fn CMSampleBufferCreate(
        allocator: CFTypeRef,
        data_buffer: CFTypeRef,
        data_ready: u8,
        make_data_ready: *const c_void,
        make_data_ready_refcon: *mut c_void,
        format: CFTypeRef,
        num_samples: isize,
        num_timing: isize,
        timing: *const CMSampleTimingInfo,
        num_sizes: isize,
        sizes: *const usize,
        out: *mut CFTypeRef,
    ) -> OSStatus;
}

#[link(name = "CoreVideo", kind = "framework")]
extern "C" {
    static kCVPixelBufferPixelFormatTypeKey: CFTypeRef;
    static kCVImageBufferYCbCrMatrixKey: CFTypeRef;
    static kCVImageBufferYCbCrMatrix_ITU_R_709_2: CFTypeRef;
    static kCVImageBufferYCbCrMatrix_ITU_R_601_4: CFTypeRef;
    static kCVImageBufferYCbCrMatrix_ITU_R_2020: CFTypeRef;
    fn CVPixelBufferRetain(pb: CFTypeRef) -> CFTypeRef;
    fn CVPixelBufferRelease(pb: CFTypeRef);
    fn CVPixelBufferLockBaseAddress(pb: CFTypeRef, flags: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(pb: CFTypeRef, flags: u64) -> i32;
    fn CVPixelBufferGetWidth(pb: CFTypeRef) -> usize;
    fn CVPixelBufferGetHeight(pb: CFTypeRef) -> usize;
    fn CVPixelBufferGetPixelFormatType(pb: CFTypeRef) -> u32;
    fn CVPixelBufferGetPlaneCount(pb: CFTypeRef) -> usize;
    fn CVPixelBufferGetBaseAddressOfPlane(pb: CFTypeRef, plane: usize) -> *const u8;
    fn CVPixelBufferGetBytesPerRowOfPlane(pb: CFTypeRef, plane: usize) -> usize;
    fn CVPixelBufferGetHeightOfPlane(pb: CFTypeRef, plane: usize) -> usize;
    fn CVBufferGetAttachment(buffer: CFTypeRef, key: CFTypeRef, mode: *mut u32) -> CFTypeRef;
}

#[link(name = "VideoToolbox", kind = "framework")]
extern "C" {
    static kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder: CFTypeRef;
    static kVTDecompressionPropertyKey_UsingHardwareAcceleratedVideoDecoder: CFTypeRef;
    fn VTDecompressionSessionCreate(allocator: CFTypeRef, format: CFTypeRef, decoder_spec: CFTypeRef, dest_attributes: CFTypeRef, callback: *const DecompressionOutputCallbackRecord, out: *mut CFTypeRef) -> OSStatus;
    fn VTDecompressionSessionDecodeFrame(session: CFTypeRef, sample: CFTypeRef, flags: u32, frame_refcon: *mut c_void, info_flags: *mut u32) -> OSStatus;
    fn VTDecompressionSessionWaitForAsynchronousFrames(session: CFTypeRef) -> OSStatus;
    fn VTDecompressionSessionFinishDelayedFrames(session: CFTypeRef) -> OSStatus;
    fn VTDecompressionSessionCanAcceptFormatDescription(session: CFTypeRef, format: CFTypeRef) -> u8;
    fn VTDecompressionSessionInvalidate(session: CFTypeRef);
    fn VTSessionCopyProperty(session: CFTypeRef, key: CFTypeRef, allocator: CFTypeRef, out: *mut c_void) -> OSStatus;
    fn VTIsHardwareDecodeSupported(codec_type: u32) -> u8;
}

/// A picture VideoToolbox finished: the retained pixel buffer and its time.
struct Raw {
    pb: CFTypeRef,
    pts: f64,
}

/// State shared with the output callback (its `refcon`).
struct Shared {
    pending: Mutex<Vec<Raw>>,
}

extern "C" fn on_output(refcon: *mut c_void, _frame: *mut c_void, status: OSStatus, _flags: u32, image: CFTypeRef, pts: CMTime, _duration: CMTime) {
    if status != 0 || image.is_null() || refcon.is_null() {
        return;
    }
    // SAFETY: `refcon` is the `Shared` boxed by the decoder, which
    // invalidates the session before freeing it; `image` is a live pixel
    // buffer for the duration of the callback and is retained here.
    unsafe {
        let shared = &*(refcon as *const Shared);
        let t = if pts.flags & CM_TIME_VALID != 0 && pts.timescale != 0 { pts.value as f64 / pts.timescale as f64 } else { 0.0 };
        CVPixelBufferRetain(image);
        if let Ok(mut q) = shared.pending.lock() {
            q.push(Raw { pb: image, pts: t });
        } else {
            CVPixelBufferRelease(image);
        }
    }
}

// ------------------------------------------------------------ SPS parsing

/// What the decoder needs from a sequence parameter set.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct SpsInfo {
    profile_idc: u8,
    /// `pic_order_cnt_type == 2`: output order equals decode order.
    poc_type: u32,
    /// `max_num_reorder_frames` from the VUI bitstream restriction.
    max_reorder: Option<u32>,
    /// Visible rectangle inside the coded picture: left, top, width, height.
    crop: (usize, usize, usize, usize),
}

impl SpsInfo {
    /// Pictures to hold back so presentation order can be restored.
    fn reorder_depth(&self) -> usize {
        if let Some(n) = self.max_reorder {
            return n as usize;
        }
        // No VUI: baseline has no B-frames, POC type 2 forbids reordering;
        // anything else gets a safe default.
        if self.profile_idc == 66 || self.poc_type == 2 {
            0
        } else {
            4
        }
    }
}

struct Bits<'a> {
    d: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn bit(&mut self) -> Option<u32> {
        let b = *self.d.get(self.pos / 8)?;
        let v = (b >> (7 - self.pos % 8)) & 1;
        self.pos += 1;
        Some(v as u32)
    }

    fn bits(&mut self, n: u32) -> Option<u32> {
        let mut v = 0u32;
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

    fn skip_scaling_list(&mut self, size: usize) -> Option<()> {
        let (mut last, mut next) = (8i32, 8i32);
        for _ in 0..size {
            if next != 0 {
                next = (last + self.se()? + 256) % 256;
            }
            if next != 0 {
                last = next;
            }
        }
        Some(())
    }

    fn skip_hrd(&mut self) -> Option<()> {
        let cpb_cnt = self.ue()? + 1;
        self.bits(8)?;
        for _ in 0..cpb_cnt {
            self.ue()?;
            self.ue()?;
            self.bit()?;
        }
        self.bits(20)?;
        Some(())
    }
}

/// Parse an SPS NAL unit (with its header byte).
fn parse_sps(nal: &[u8]) -> Option<SpsInfo> {
    if nal.len() < 4 || nal[0] & 0x1f != 7 {
        return None;
    }
    // Remove emulation prevention bytes.
    let mut rbsp = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &b in &nal[1..] {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        rbsp.push(b);
    }
    let mut r = Bits { d: &rbsp, pos: 0 };
    let profile_idc = r.bits(8)? as u8;
    r.bits(16)?; // constraint flags, level
    r.ue()?; // sps id
    let mut chroma_format = 1;
    if matches!(profile_idc, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135) {
        chroma_format = r.ue()?;
        let mut separate = 0;
        if chroma_format == 3 {
            separate = r.bit()?;
        }
        r.ue()?; // luma bit depth
        r.ue()?; // chroma bit depth
        r.bit()?; // qpprime y zero transform bypass
        if r.bit()? == 1 {
            let lists = if chroma_format != 3 { 8 } else { 12 };
            for i in 0..lists {
                if r.bit()? == 1 {
                    r.skip_scaling_list(if i < 6 { 16 } else { 64 })?;
                }
            }
        }
        if separate == 1 {
            chroma_format = 0;
        }
    }
    r.ue()?; // log2_max_frame_num_minus4
    let poc_type = r.ue()?;
    if poc_type == 0 {
        r.ue()?;
    } else if poc_type == 1 {
        r.bit()?;
        r.se()?;
        r.se()?;
        for _ in 0..r.ue()? {
            r.se()?;
        }
    }
    r.ue()?; // max_num_ref_frames
    r.bit()?; // gaps allowed
    let mbs_w = r.ue()? as usize + 1;
    let map_h = r.ue()? as usize + 1;
    let frame_mbs_only = r.bit()?;
    if frame_mbs_only == 0 {
        r.bit()?;
    }
    r.bit()?; // direct 8x8 inference
    let coded_w = mbs_w * 16;
    let coded_h = map_h * 16 * (2 - frame_mbs_only as usize);
    let mut crop = (0, 0, coded_w, coded_h);
    if r.bit()? == 1 {
        let (l, rt, t, b) = (r.ue()? as usize, r.ue()? as usize, r.ue()? as usize, r.ue()? as usize);
        let sub_w = if chroma_format == 1 || chroma_format == 2 { 2 } else { 1 };
        let sub_h = if chroma_format == 1 { 2 } else { 1 };
        let ux = sub_w;
        let uy = sub_h * (2 - frame_mbs_only as usize);
        let (cl, cr, ct, cb) = (l * ux, rt * ux, t * uy, b * uy);
        if cl + cr < coded_w && ct + cb < coded_h {
            crop = (cl, ct, coded_w - cl - cr, coded_h - ct - cb);
        }
    }
    let mut info = SpsInfo { profile_idc, poc_type, max_reorder: None, crop };
    // VUI: only the bitstream restriction matters; a truncated VUI keeps
    // the defaults.
    let _ = (|| -> Option<()> {
        if r.bit()? == 0 {
            return Some(());
        }
        if r.bit()? == 1 && r.bits(8)? == 255 {
            r.bits(32)?;
        }
        if r.bit()? == 1 {
            r.bit()?;
        }
        if r.bit()? == 1 {
            r.bits(4)?;
            if r.bit()? == 1 {
                r.bits(24)?;
            }
        }
        if r.bit()? == 1 {
            r.ue()?;
            r.ue()?;
        }
        if r.bit()? == 1 {
            r.bits(32)?;
            r.bits(32)?;
            r.bit()?;
        }
        let nal_hrd = r.bit()?;
        if nal_hrd == 1 {
            r.skip_hrd()?;
        }
        let vcl_hrd = r.bit()?;
        if vcl_hrd == 1 {
            r.skip_hrd()?;
        }
        if nal_hrd == 1 || vcl_hrd == 1 {
            r.bit()?;
        }
        r.bit()?; // pic_struct_present
        if r.bit()? == 1 {
            r.bit()?;
            for _ in 0..4 {
                r.ue()?;
            }
            info.max_reorder = Some(r.ue()?);
        }
        Some(())
    })();
    Some(info)
}

// ----------------------------------------------------------------- helpers

/// Owned CoreFoundation object, released on drop.
struct Cf(CFTypeRef);

impl Cf {
    fn new(p: CFTypeRef) -> Option<Cf> {
        if p.is_null() {
            None
        } else {
            Some(Cf(p))
        }
    }
}

impl Drop for Cf {
    fn drop(&mut self) {
        // SAFETY: `self.0` is an owned, non-null CF object released once.
        unsafe { CFRelease(self.0) }
    }
}

fn cm_time(secs: f64) -> CMTime {
    let s = if secs.is_finite() { secs } else { 0.0 };
    CMTime { value: (s * TIMESCALE as f64).round() as i64, timescale: TIMESCALE, flags: CM_TIME_VALID, epoch: 0 }
}

/// Is VideoToolbox's hardware H.264 decoder present on this machine?
#[allow(dead_code)]
pub fn hardware_decode_supported() -> bool {
    // SAFETY: plain query.
    unsafe { VTIsHardwareDecodeSupported(CODEC_TYPE_H264) != 0 }
}

/// Is H.264 decoding available? A session is created from a fixed embedded
/// parameter set (the 64x48 constrained baseline test clip) once.
pub fn h264_available() -> bool {
    static OK: OnceLock<bool> = OnceLock::new();
    const AVCC: [u8; 39] = [
        0x01, 0x42, 0xc0, 0x0a, 0xff, 0xe1, 0x00, 0x17, 0x67, 0x42, 0xc0, 0x0a, 0xd9, 0x04, 0x7b, 0x01, 0x10, 0x00, 0x00, 0x03, 0x00, 0x10, 0x00, 0x00, 0x03, 0x01, 0x40, 0xf1, 0x22, 0x64, 0x80, 0x01, 0x00, 0x05, 0x68, 0xcb, 0x83, 0xcb, 0x20,
    ];
    *OK.get_or_init(|| VtH264Decoder::new(&AVCC).is_some())
}

/// An H.264 decoder backed by a VideoToolbox decompression session.
pub struct VtH264Decoder {
    shared: Box<Shared>,
    session: Option<Cf>,
    format: Option<Cf>,
    /// Current SPS and PPS NAL units (SPS first).
    param_sets: Vec<Vec<u8>>,
    /// Length-prefix size of the samples.
    nal_len: usize,
    sps: SpsInfo,
    /// Pictures awaiting presentation order, sorted by pts.
    held: Vec<VideoFrame>,
}

// SAFETY: the CF objects are only used through `&mut self`; VideoToolbox
// sessions and format descriptions may be used from any one thread at a time.
unsafe impl Send for VtH264Decoder {}

impl VtH264Decoder {
    /// A decoder for samples described by the avcC record `avcc`. With an
    /// empty or missing record (in-band parameter sets) the session is
    /// created from the first SPS / PPS in the stream.
    pub fn new(avcc: &[u8]) -> Option<VtH264Decoder> {
        let nal_len = if avcc.len() >= 5 && avcc[0] == 1 { (avcc[4] & 3) as usize + 1 } else { 4 };
        let mut d = VtH264Decoder { shared: Box::new(Shared { pending: Mutex::new(Vec::new()) }), session: None, format: None, param_sets: Vec::new(), nal_len, sps: SpsInfo::default(), held: Vec::new() };
        let sets = avcc_parameter_sets(avcc);
        if !sets.is_empty() && !d.set_parameter_sets(sets) {
            return None;
        }
        Some(d)
    }

    /// Is the session decoding in hardware? (`None` without a session.)
    #[allow(dead_code)]
    pub fn hardware_accelerated(&self) -> Option<bool> {
        let session = self.session.as_ref()?;
        let mut v: CFTypeRef = std::ptr::null();
        // SAFETY: documented property query on a live session; the copied
        // value is released.
        unsafe {
            if VTSessionCopyProperty(session.0, kVTDecompressionPropertyKey_UsingHardwareAcceleratedVideoDecoder, std::ptr::null(), &mut v as *mut CFTypeRef as *mut c_void) != 0 {
                return None;
            }
            let on = !v.is_null() && CFEqual(v, kCFBooleanTrue) != 0;
            if !v.is_null() {
                CFRelease(v);
            }
            Some(on)
        }
    }

    /// Make `sets` (SPS and PPS NAL units) the active parameter sets:
    /// a new format description, kept in the running session when it can
    /// accept it and in a fresh session otherwise. False if VideoToolbox
    /// refuses; the previous state is then untouched.
    fn set_parameter_sets(&mut self, mut sets: Vec<Vec<u8>>) -> bool {
        // SPS first, then PPS, as the format description wants them.
        sets.retain(|s| matches!(s.first().map(|h| h & 0x1f), Some(7 | 8)));
        sets.sort_by_key(|s| s[0] & 0x1f != 7);
        let Some(sps) = sets.iter().find(|s| s[0] & 0x1f == 7) else { return false };
        if !sets.iter().any(|s| s[0] & 0x1f == 8) {
            return false;
        }
        let info = parse_sps(sps).unwrap_or_default();
        let ptrs: Vec<*const u8> = sets.iter().map(|s| s.as_ptr()).collect();
        let sizes: Vec<usize> = sets.iter().map(|s| s.len()).collect();
        let mut fd: CFTypeRef = std::ptr::null();
        // SAFETY: pointers and sizes describe live NAL buffers; the result
        // is an owned format description.
        let st = unsafe { CMVideoFormatDescriptionCreateFromH264ParameterSets(std::ptr::null(), sets.len(), ptrs.as_ptr(), sizes.as_ptr(), self.nal_len as i32, &mut fd) };
        let Some(fd) = (if st == 0 { Cf::new(fd) } else { None }) else { return false };
        let reuse = match &self.session {
            // SAFETY: live session and format description.
            Some(s) => unsafe { VTDecompressionSessionCanAcceptFormatDescription(s.0, fd.0) != 0 },
            None => false,
        };
        if !reuse {
            let Some(session) = self.create_session(&fd) else { return false };
            self.invalidate();
            self.session = Some(session);
        }
        self.format = Some(fd);
        self.param_sets = sets;
        self.sps = info;
        true
    }

    /// A session for `format` delivering '420v' pictures to `self.shared`.
    fn create_session(&self, format: &Cf) -> Option<Cf> {
        // SAFETY: CF dictionary construction from live keys and values; the
        // callback record points at the boxed `Shared`, which outlives the
        // session (see `invalidate` and `Drop`).
        unsafe {
            let pixel_format = Cf::new(CFNumberCreate(std::ptr::null(), K_CF_NUMBER_SINT32_TYPE, &(PIXEL_FORMAT_420V as i32) as *const i32 as *const c_void))?;
            let keys = [kCVPixelBufferPixelFormatTypeKey];
            let values = [pixel_format.0];
            let attrs = Cf::new(CFDictionaryCreate(std::ptr::null(), keys.as_ptr(), values.as_ptr(), 1, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks))?;
            let spec_keys = [kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder];
            let spec_values = [kCFBooleanTrue];
            let spec = Cf::new(CFDictionaryCreate(std::ptr::null(), spec_keys.as_ptr(), spec_values.as_ptr(), 1, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks))?;
            let record = DecompressionOutputCallbackRecord { callback: on_output, refcon: &*self.shared as *const Shared as *mut c_void };
            let mut session: CFTypeRef = std::ptr::null();
            if VTDecompressionSessionCreate(std::ptr::null(), format.0, spec.0, attrs.0, &record, &mut session) != 0 {
                return None;
            }
            Cf::new(session)
        }
    }

    /// Tear the session down and drop pictures it still owns.
    fn invalidate(&mut self) {
        if let Some(s) = self.session.take() {
            // SAFETY: live session; invalidated exactly once, then released
            // by `Cf::drop`. No callback runs after the call returns.
            unsafe {
                VTDecompressionSessionWaitForAsynchronousFrames(s.0);
                VTDecompressionSessionInvalidate(s.0);
            }
        }
        self.clear_pending();
    }

    fn clear_pending(&self) {
        if let Ok(mut q) = self.shared.pending.lock() {
            for r in q.drain(..) {
                // SAFETY: retained in `on_output`, released once here.
                unsafe { CVPixelBufferRelease(r.pb) };
            }
        }
    }

    /// Present every held picture, in order.
    fn take_held(&mut self) -> Vec<VideoFrame> {
        std::mem::take(&mut self.held)
    }

    /// Submit one length-prefixed access unit; the pictures it completes are
    /// queued in `shared.pending`. False when the session has to be rebuilt.
    fn submit(&self, data: &[u8], pts: f64) -> Result<(), OSStatus> {
        let (Some(session), Some(format)) = (&self.session, &self.format) else { return Err(VT_INVALID_SESSION) };
        // SAFETY: every CF object created here is released before return;
        // the block buffer owns a copy of `data`.
        unsafe {
            let mut bb: CFTypeRef = std::ptr::null();
            let st = CMBlockBufferCreateWithMemoryBlock(std::ptr::null(), std::ptr::null_mut(), data.len(), std::ptr::null(), std::ptr::null(), 0, data.len(), K_CM_BLOCK_BUFFER_ASSURE_MEMORY_NOW, &mut bb);
            let Some(bb) = (if st == 0 { Cf::new(bb) } else { None }) else { return Err(st) };
            let st = CMBlockBufferReplaceDataBytes(data.as_ptr() as *const c_void, bb.0, 0, data.len());
            if st != 0 {
                return Err(st);
            }
            let timing = CMSampleTimingInfo { duration: CM_TIME_INVALID, presentation_time_stamp: cm_time(pts), decode_time_stamp: CM_TIME_INVALID };
            let size = data.len();
            let mut sb: CFTypeRef = std::ptr::null();
            let st = CMSampleBufferCreate(std::ptr::null(), bb.0, 1, std::ptr::null(), std::ptr::null_mut(), format.0, 1, 1, &timing, 1, &size, &mut sb);
            let Some(sb) = (if st == 0 { Cf::new(sb) } else { None }) else { return Err(st) };
            let mut info = 0u32;
            // Flags 0: synchronous decoding.
            let st = VTDecompressionSessionDecodeFrame(session.0, sb.0, 0, std::ptr::null_mut(), &mut info);
            VTDecompressionSessionWaitForAsynchronousFrames(session.0);
            if st == VT_INVALID_SESSION || st == VT_DECODER_MALFUNCTION {
                return Err(st);
            }
        }
        Ok(())
    }

    /// Convert and release every picture the callback queued.
    fn collect(&mut self) {
        let raws: Vec<Raw> = match self.shared.pending.lock() {
            Ok(mut q) => std::mem::take(&mut *q),
            Err(_) => return,
        };
        for r in raws {
            let conversion = crate::video_stats::clock();
            // SAFETY: `r.pb` is a retained pixel buffer, released below.
            let converted = unsafe { self.convert(r.pb) };
            unsafe { CVPixelBufferRelease(r.pb) };
            if let Some((w, h, rgba)) = converted {
                self.held.push(VideoFrame { timing: crate::video_stats::FrameTiming::converted(conversion), pts: r.pts, width: w as u32, height: h as u32, rgba: Arc::new(rgba) });
            }
        }
        self.held.sort_by(|a, b| a.pts.total_cmp(&b.pts));
    }

    /// NV12 pixel buffer (video or full range) → RGBA, cropped to the
    /// SPS's visible rectangle when VideoToolbox returned the coded size.
    ///
    /// The matrix comes from the buffer's `YCbCrMatrix` attachment; without
    /// one, BT.709 for HD pictures (width >= 1280 or height > 576) and
    /// BT.601 for SD.
    unsafe fn convert(&self, pb: CFTypeRef) -> Option<(usize, usize, Vec<u8>)> {
        let fmt = CVPixelBufferGetPixelFormatType(pb);
        if (fmt != PIXEL_FORMAT_420V && fmt != PIXEL_FORMAT_420F) || CVPixelBufferGetPlaneCount(pb) < 2 {
            return None;
        }
        let (bw, bh) = (CVPixelBufferGetWidth(pb), CVPixelBufferGetHeight(pb));
        let (cl, ct, vw, vh) = {
            let (l, t, w, h) = self.sps.crop;
            if w > 0 && h > 0 && (bw, bh) != (w, h) && bw >= l + w && bh >= t + h {
                (l, t, w, h)
            } else {
                (0, 0, bw, bh)
            }
        };
        let matrix = {
            let mut mode = 0u32;
            let a = CVBufferGetAttachment(pb, kCVImageBufferYCbCrMatrixKey, &mut mode);
            if !a.is_null() && CFEqual(a, kCVImageBufferYCbCrMatrix_ITU_R_709_2) != 0 {
                Matrix::Bt709
            } else if !a.is_null() && CFEqual(a, kCVImageBufferYCbCrMatrix_ITU_R_601_4) != 0 {
                Matrix::Bt601
            } else if !a.is_null() && CFEqual(a, kCVImageBufferYCbCrMatrix_ITU_R_2020) != 0 {
                Matrix::Bt2020
            } else if vw >= 1280 || vh > 576 {
                Matrix::Bt709
            } else {
                Matrix::Bt601
            }
        };
        if CVPixelBufferLockBaseAddress(pb, K_CV_PIXEL_BUFFER_LOCK_READ_ONLY) != 0 {
            return None;
        }
        let y_base = CVPixelBufferGetBaseAddressOfPlane(pb, 0);
        let uv_base = CVPixelBufferGetBaseAddressOfPlane(pb, 1);
        let (y_stride, uv_stride) = (CVPixelBufferGetBytesPerRowOfPlane(pb, 0), CVPixelBufferGetBytesPerRowOfPlane(pb, 1));
        let (y_rows, uv_rows) = (CVPixelBufferGetHeightOfPlane(pb, 0), CVPixelBufferGetHeightOfPlane(pb, 1));
        let rgba = if y_base.is_null() || uv_base.is_null() || vw == 0 || vh == 0 || y_rows < ct + vh || uv_rows < (ct + vh).div_ceil(2) {
            None
        } else {
            let y = std::slice::from_raw_parts(y_base, y_stride * y_rows);
            let uv = std::slice::from_raw_parts(uv_base, uv_stride * uv_rows);
            Some(nv12_planes_to_rgba(&y[ct * y_stride + cl..], y_stride, &uv[(ct / 2) * uv_stride + (cl & !1)..], uv_stride, vw, vh, matrix, fmt == PIXEL_FORMAT_420F))
        };
        CVPixelBufferUnlockBaseAddress(pb, K_CV_PIXEL_BUFFER_LOCK_READ_ONLY);
        rgba.map(|r| (vw, vh, r))
    }

    /// Rewrite an Annex B access unit with 4-byte lengths.
    fn annexb_to_avcc(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len() + 16);
        for n in h264_nals(data) {
            out.extend_from_slice(&(n.len() as u32).to_be_bytes());
            out.extend_from_slice(n);
        }
        out
    }

    /// NAL units of a length-prefixed access unit.
    fn nals(&self, data: &[u8]) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let mut p = 0;
        while p + self.nal_len <= data.len() {
            let n = data[p..p + self.nal_len].iter().fold(0usize, |a, &b| (a << 8) | b as usize);
            p += self.nal_len;
            if n == 0 || p + n > data.len() {
                break;
            }
            out.push((p, p + n));
            p += n;
        }
        out
    }
}

/// Does `data` parse exactly as length-prefixed NAL units: lengths chain to
/// the end of the buffer, no NAL is empty, forbidden_zero_bit is clear?
fn is_length_prefixed(data: &[u8], nal_len: usize) -> bool {
    let mut p = 0;
    while p < data.len() {
        if p + nal_len > data.len() {
            return false;
        }
        let n = data[p..p + nal_len].iter().fold(0usize, |a, &b| (a << 8) | b as usize);
        p += nal_len;
        if n == 0 || p + n > data.len() || data[p] & 0x80 != 0 {
            return false;
        }
        p += n;
    }
    !data.is_empty()
}

/// Is `data` an Annex B access unit? A start code alone is not proof: a
/// length-prefixed sample whose first NAL is 256..=511 bytes long (or one
/// byte, with 4-byte lengths) also begins with `00 00 01` / `00 00 00 01`,
/// so a sample that parses as length-prefixed is taken as such.
fn is_annexb(data: &[u8], nal_len: usize) -> bool {
    (data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1])) && !is_length_prefixed(data, nal_len)
}

/// NV12 with separate Y and interleaved-UV planes (each with its own
/// stride) → RGBA, through the shared planar converter.
#[allow(clippy::too_many_arguments)]
fn nv12_planes_to_rgba(y: &[u8], y_stride: usize, uv: &[u8], uv_stride: usize, w: usize, h: usize, m: Matrix, full: bool) -> Vec<u8> {
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let mut u = vec![128u8; cw * ch];
    let mut v = vec![128u8; cw * ch];
    for row in 0..ch {
        let Some(src) = uv.get(row * uv_stride..) else { break };
        let n = cw.min(src.len() / 2);
        for (x, p) in src[..n * 2].chunks_exact(2).enumerate() {
            u[row * cw + x] = p[0];
            v[row * cw + x] = p[1];
        }
    }
    yuv_to_rgba(&Planes { y, u: &u, v: &v, strides: [y_stride, cw, cw], hbd: false, shift: 0 }, w, h, 1, 1, m, full)
}

impl VideoDecoder for VtH264Decoder {
    fn decode(&mut self, data: &[u8], pts: f64) -> Vec<VideoFrame> {
        let mut out = Vec::new();
        let converted;
        let data = if is_annexb(data, self.nal_len) {
            converted = Self::annexb_to_avcc(data);
            self.nal_len = 4;
            &converted[..]
        } else {
            data
        };
        let nals = self.nals(data);
        let (mut idr, mut sps, mut pps) = (false, Vec::new(), Vec::new());
        for &(s, e) in &nals {
            match data[s] & 0x1f {
                5 => idr = true,
                7 => sps.push(data[s..e].to_vec()),
                8 => pps.push(data[s..e].to_vec()),
                _ => {}
            }
        }
        // In-band parameter sets: first ones create the session, changed
        // ones replace the format description.
        if !sps.is_empty() || !pps.is_empty() {
            let current = |kind: u8| self.param_sets.iter().filter(|s| s[0] & 0x1f == kind).cloned().collect::<Vec<_>>();
            let new_sps = if sps.is_empty() { current(7) } else { sps };
            let new_pps = if pps.is_empty() { current(8) } else { pps };
            let mut all = new_sps;
            all.extend(new_pps);
            let mut sorted = self.param_sets.clone();
            sorted.sort_by_key(|s| s[0] & 0x1f != 7);
            if all != sorted {
                // A new sequence: everything before it precedes it.
                out.extend(self.take_held());
                if !self.set_parameter_sets(all) {
                    return out;
                }
            }
        }
        if self.session.is_none() || nals.is_empty() {
            return out;
        }
        // An IDR picture ends the previous sequence's reordering.
        if idr {
            out.extend(self.take_held());
        }
        if self.submit(data, pts).is_err() {
            // The session died: rebuild it from the parameter sets and
            // retry once (the next key frame resynchronizes anyway).
            let sets = self.param_sets.clone();
            self.invalidate();
            self.format = None;
            if self.set_parameter_sets(sets) {
                let _ = self.submit(data, pts);
            }
        }
        self.collect();
        let depth = self.sps.reorder_depth();
        while self.held.len() > depth {
            out.push(self.held.remove(0));
        }
        out
    }

    fn end_of_stream(&mut self) -> Vec<VideoFrame> {
        if let Some(s) = &self.session {
            // SAFETY: live session.
            unsafe {
                VTDecompressionSessionFinishDelayedFrames(s.0);
                VTDecompressionSessionWaitForAsynchronousFrames(s.0);
            }
        }
        self.collect();
        self.take_held()
    }

    fn flush(&mut self) {
        if let Some(s) = &self.session {
            // SAFETY: live session.
            unsafe {
                VTDecompressionSessionFinishDelayedFrames(s.0);
                VTDecompressionSessionWaitForAsynchronousFrames(s.0);
            }
        }
        self.clear_pending();
        self.held.clear();
    }
}

impl Drop for VtH264Decoder {
    fn drop(&mut self) {
        self.invalidate();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sps_of_the_fixtures() {
        // Constrained baseline 64x48, VUI with zero reordering.
        let green = [0x67, 0x42, 0xc0, 0x0a, 0xd9, 0x04, 0x7b, 0x01, 0x10, 0x00, 0x00, 0x03, 0x00, 0x10, 0x00, 0x00, 0x03, 0x01, 0x40, 0xf1, 0x22, 0x64, 0x80];
        let i = parse_sps(&green).unwrap();
        assert_eq!((i.profile_idc, i.max_reorder), (66, Some(0)));
        assert_eq!(i.reorder_depth(), 0);
        // High, 80x48 coded, cropped to 66x42, VUI present.
        let blue = [0x67, 0x64, 0x00, 0x0a, 0xac, 0xd1, 0x05, 0x7e, 0x22, 0x4c, 0x04, 0x40, 0x00, 0x00, 0x03, 0x00, 0x40, 0x00, 0x00, 0x05, 0x03, 0xc4, 0x89, 0x44, 0x80];
        let i = parse_sps(&blue).unwrap();
        assert_eq!(i.profile_idc, 100);
        assert_eq!(i.crop, (0, 0, 66, 42));
    }

    #[test]
    fn length_prefixed_samples_are_not_annexb() {
        // One 300-byte NAL: the length field is 00 00 01 2c.
        let mut long = 300u32.to_be_bytes().to_vec();
        long.push(0x65);
        long.extend(std::iter::repeat(0x11).take(299));
        assert_eq!(&long[..4], &[0, 0, 1, 0x2c]);
        assert!(is_length_prefixed(&long, 4));
        assert!(!is_annexb(&long, 4));
        // A one-byte NAL: the length field is 00 00 00 01.
        let one = [0, 0, 0, 1, 0x09];
        assert!(is_length_prefixed(&one, 4));
        assert!(!is_annexb(&one, 4));
        // Genuine Annex B stays Annex B.
        let annexb = [0, 0, 0, 1, 0x65, 0x88, 0x84, 0, 0, 1, 0x41, 0x9a];
        assert!(!is_length_prefixed(&annexb, 4));
        assert!(is_annexb(&annexb, 4));
        assert!(is_annexb(&[0, 0, 1, 0x65, 0x88], 4));
        // The rewrite of a one-byte-NAL sample keeps it a single NAL.
        assert_eq!(VtH264Decoder::annexb_to_avcc(&[0, 0, 0, 1, 0x65, 0x88]), vec![0, 0, 0, 2, 0x65, 0x88]);
    }

    #[test]
    fn probe_and_session() {
        assert!(h264_available());
        let d = VtH264Decoder::new(&[]).unwrap();
        assert!(d.session.is_none());
        let green = [
            0x01, 0x42, 0xc0, 0x0a, 0xff, 0xe1, 0x00, 0x17, 0x67, 0x42, 0xc0, 0x0a, 0xd9, 0x04, 0x7b, 0x01, 0x10, 0x00, 0x00, 0x03, 0x00, 0x10, 0x00, 0x00, 0x03, 0x01, 0x40, 0xf1, 0x22, 0x64, 0x80, 0x01, 0x00, 0x05, 0x68, 0xcb, 0x83, 0xcb, 0x20,
        ];
        let d = VtH264Decoder::new(&green).unwrap();
        println!("hardware decode supported: {}, session hardware accelerated: {:?}", hardware_decode_supported(), d.hardware_accelerated());
    }

    #[test]
    fn hardware_flag_after_decoding() {
        let bytes = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/blue-h264-bframes-frag.mp4")).unwrap();
        let mut sb = crate::mse::SourceBufferState::new("video/mp4; codecs=\"avc1.64000a\"").unwrap();
        sb.append(&bytes).unwrap();
        let t = &sb.tracks[0];
        let mut d = VtH264Decoder::new(&t.info.codec_private).unwrap();
        for f in &t.frames {
            d.decode(&f.data, f.pts);
        }
        println!("after decoding: hardware accelerated: {:?}", d.hardware_accelerated());
    }
}
