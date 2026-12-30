//! H.264 for the isolated Android renderer, decoded by the browser process
//! (see docs/multiprocess.md, "H.264 across processes").
//!
//! The isolated renderer has no platform codec. It keeps demuxing MP4 and MSE
//! and hands every access unit to a decoder that forwards it to the browser,
//! which owns `AMediaCodec`. Pictures come back as compact YUV (only the
//! visible rectangle, 4:2:0, 1.5 bytes per pixel) and are converted to RGBA
//! here, in the renderer, so the player, A/V sync and the video layer path
//! are the same as with a local decoder.
//!
//! - Browser: [`probe`] and [`BrowserDecoder`] (Android only).
//! - Renderer: [`use_remote_decoder`] installs the opener built on the IPC
//!   link; [`picture_to_frame`] checks and converts what came back.
//! - [`set_thread_owner`]: the tab a player belongs to, inherited by its
//!   media and video threads, so the browser can bind each decoder to a tab.

use crate::video::{semi_planar_to_rgba_rows, yuv_to_rgba, Matrix, Planes};
pub use crate::video::{VideoDecoder, VideoFrame};
use std::cell::Cell;
use std::sync::{Arc, OnceLock};

/// Largest picture side the browser decodes for a renderer.
pub const MAX_SIDE: u32 = 4096;
/// Largest picture area (pixels) the browser decodes for a renderer.
pub const MAX_AREA: u64 = 4096 * 2304;
/// Largest codec configuration (avcC) a renderer may send.
pub const MAX_CONFIG: usize = 64 * 1024;
/// Largest access unit a renderer may send.
pub const MAX_UNIT: usize = 4 << 20;
/// Most pictures in one answer to a renderer.
pub const MAX_PICTURES: usize = 8;
/// Access units a browser decoder may hold back (no free input buffer)
/// before it reports the stream as failed.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
const MAX_BACKLOG: usize = 32;
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
const MAX_BACKLOG_BYTES: usize = 16 << 20;

/// A decoded picture on its way from the browser to a renderer: the visible
/// rectangle only. Luma rows are `stride = width rounded up to even` bytes;
/// then either interleaved chroma (`planar == false`, NV12: `height / 2`
/// rounded up rows of `stride` bytes) or U then V planes (`planar == true`,
/// I420: rows of `stride / 2` bytes). Both layouts take
/// [`picture_len`] bytes.
#[derive(Clone, PartialEq)]
pub struct YuvPicture {
    pub pts_us: i64,
    pub width: u32,
    pub height: u32,
    pub planar: bool,
    /// 0 BT.601, 1 BT.709, 2 BT.2020.
    pub matrix: u8,
    pub full_range: bool,
    pub data: Vec<u8>,
}

impl std::fmt::Debug for YuvPicture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let sum = self.data.iter().fold(0u32, |a, &b| a.wrapping_mul(31).wrapping_add(b as u32));
        write!(f, "YuvPicture({}x{} @ {} us, planar {}, matrix {}, full {}, {} bytes, sum {sum:08x})", self.width, self.height, self.pts_us, self.planar, self.matrix, self.full_range, self.data.len())
    }
}

/// Bytes of a `width` x `height` compact picture, or None when the size is
/// outside what the browser decodes for a renderer.
pub fn picture_len(width: u32, height: u32) -> Option<usize> {
    if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE || u64::from(width) * u64::from(height) > MAX_AREA {
        return None;
    }
    let (w, h) = (width as usize, height as usize);
    let stride = w.div_ceil(2) * 2;
    Some(stride * (h + h.div_ceil(2)))
}

/// Is a coded size from a stream's SPS one the browser decodes?
pub fn size_allowed(width: u32, height: u32) -> bool {
    picture_len(width, height).is_some()
}

/// The coded size an avcC record announces (its first SPS).
pub fn config_size(avcc: &[u8]) -> Option<(u32, u32)> {
    crate::video::avcc_parameter_sets(avcc)
        .iter()
        .find(|p| p.first().is_some_and(|b| b & 0x1f == 7))
        .and_then(|sps| crate::video::h264_sps_dimensions(sps))
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn matrix_code(m: Matrix) -> u8 {
    match m {
        Matrix::Bt601 => 0,
        Matrix::Bt709 => 1,
        Matrix::Bt2020 => 2,
    }
}

fn matrix_from(code: u8) -> Option<Matrix> {
    match code {
        0 => Some(Matrix::Bt601),
        1 => Some(Matrix::Bt709),
        2 => Some(Matrix::Bt2020),
        _ => None,
    }
}

/// Copy the visible `crop` of a decoder output buffer (NV12 or I420 with the
/// given stride and slice height) into a compact picture.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn compact(data: &[u8], stride: usize, slice_height: usize, crop: (usize, usize, usize, usize), planar: bool) -> Option<Vec<u8>> {
    let (cl, ct, w, h) = crop;
    let len = picture_len(u32::try_from(w).ok()?, u32::try_from(h).ok()?)?;
    if stride < cl + w || slice_height < ct + h {
        return None;
    }
    let out_stride = w.div_ceil(2) * 2;
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let mut out = vec![0u8; len];
    for r in 0..h {
        let src = data.get((ct + r) * stride + cl..)?;
        let n = out_stride.min(stride - cl).min(src.len());
        if n < w {
            return None;
        }
        out[r * out_stride..r * out_stride + n].copy_from_slice(&src[..n]);
    }
    let base = out_stride * h;
    if planar {
        let (cstride, cslice) = (stride / 2, slice_height.div_ceil(2));
        let (u_base, v_base) = (stride * slice_height, stride * slice_height + cstride * cslice);
        for (plane, src_base) in [(0usize, u_base), (1, v_base)] {
            for r in 0..ch {
                let src = data.get(src_base + (ct / 2 + r) * cstride + cl / 2..)?.get(..cw)?;
                let at = base + plane * cw * ch + r * cw;
                out[at..at + cw].copy_from_slice(src);
            }
        }
    } else {
        let uv_base = stride * slice_height;
        for r in 0..ch {
            let src = data.get(uv_base + (ct / 2 + r) * stride + (cl & !1)..)?.get(..cw * 2)?;
            let at = base + r * out_stride;
            out[at..at + cw * 2].copy_from_slice(src);
        }
    }
    Some(out)
}

/// The RGBA frame of a picture the browser sent, or None when its size,
/// length or colour description is wrong.
pub fn picture_to_frame(p: &YuvPicture) -> Option<VideoFrame> {
    let len = picture_len(p.width, p.height)?;
    let m = matrix_from(p.matrix)?;
    if p.data.len() != len {
        return None;
    }
    let conversion = crate::video_stats::clock();
    let (w, h) = (p.width as usize, p.height as usize);
    let stride = w.div_ceil(2) * 2;
    let rgba = if p.planar {
        planar_to_rgba(&p.data, stride, h, (0, 0, w, h), m, p.full_range)
    } else {
        semi_planar_to_rgba(&p.data, stride, h, (0, 0, w, h), m, p.full_range, false)
    }?;
    Some(VideoFrame { timing: crate::video_stats::FrameTiming::converted(conversion), pts: p.pts_us as f64 / 1e6, width: p.width, height: p.height, rgba: Arc::new(rgba) })
}

/// A `w`x`h` picture cropped at (`cl`, `ct`) out of an NV12 / NV21 buffer
/// with the given stride and slice height, as RGBA. Chroma is read in place.
pub(crate) fn semi_planar_to_rgba(data: &[u8], stride: usize, slice_height: usize, crop: (usize, usize, usize, usize), m: Matrix, full: bool, swap_uv: bool) -> Option<Vec<u8>> {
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
pub(crate) fn planar_to_rgba(data: &[u8], stride: usize, slice_height: usize, crop: (usize, usize, usize, usize), m: Matrix, full: bool) -> Option<Vec<u8>> {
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

// ------------------------------------------------------------- the browser

/// Can this device decode H.264? The browser's own probe (once per process),
/// which it passes to its renderers at start-up.
#[cfg(target_os = "android")]
pub fn probe() -> bool {
    crate::android_codec::local_h264_available()
}

/// A browser-side `AMediaCodec` decoder for one renderer stream. Everything
/// it is given comes from an untrusted renderer: the configuration and the
/// coded size are checked before the codec is created, the backlog of units
/// the codec has not taken is bounded, and pictures outside the size limits
/// are dropped.
#[cfg(target_os = "android")]
pub struct BrowserDecoder {
    inner: crate::android_codec::AndroidH264Decoder,
    width: u32,
    height: u32,
}

#[cfg(target_os = "android")]
impl BrowserDecoder {
    pub fn open(avcc: &[u8]) -> Option<BrowserDecoder> {
        if avcc.len() > MAX_CONFIG {
            return None;
        }
        let (width, height) = config_size(avcc).filter(|&(w, h)| size_allowed(w, h))?;
        let inner = crate::android_codec::AndroidH264Decoder::new_compact(avcc)?;
        Some(BrowserDecoder { inner, width, height })
    }

    /// The coded size the configuration announced.
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Err: the codec stopped taking input (the backlog is full).
    pub fn decode(&mut self, data: &[u8], pts_us: i64) -> Result<Vec<YuvPicture>, ()> {
        if data.len() > MAX_UNIT {
            return Err(());
        }
        let pictures = self.inner.decode_yuv(data, pts_us as f64 / 1e6);
        let (count, bytes) = self.inner.backlog();
        if count > MAX_BACKLOG || bytes > MAX_BACKLOG_BYTES {
            return Err(());
        }
        Ok(checked(pictures))
    }

    pub fn end_of_stream(&mut self) -> Vec<YuvPicture> {
        checked(self.inner.end_yuv())
    }

    pub fn flush(&mut self) {
        self.inner.flush_codec();
    }
}

#[cfg(target_os = "android")]
fn checked(pictures: Vec<YuvPicture>) -> Vec<YuvPicture> {
    pictures.into_iter().filter(|p| picture_len(p.width, p.height) == Some(p.data.len())).collect()
}

// ------------------------------------------------------------ the renderer

/// Opens a decoder in the browser for an avcC record.
pub type OpenRemote = Box<dyn Fn(&[u8]) -> Option<Box<dyn VideoDecoder>> + Send + Sync>;

struct Remote {
    available: bool,
    open: OpenRemote,
}

static REMOTE: OnceLock<Remote> = OnceLock::new();

/// Called once in the isolated renderer: H.264 is decoded by the browser
/// (`available` is the browser's probe). Later calls are ignored.
pub fn use_remote_decoder(available: bool, open: OpenRemote) {
    let _ = REMOTE.set(Remote { available, open });
}

/// Decoders the browser runs for one renderer at a time.
pub const MAX_STREAMS: usize = 4;

rabbithole_tls::thread_local! {
    static BUSY: Cell<bool> = const { Cell::new(false) };
}

/// The decoder this thread asked for was refused only because all are in use.
pub fn set_busy() {
    BUSY.with(|b| b.set(true));
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn take_busy() -> bool {
    BUSY.with(|b| b.replace(false))
}

/// The browser's capability, when this process uses the browser's decoder.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn capability() -> Option<bool> {
    REMOTE.get().map(|r| r.available)
}

/// Some(decoder or None) when this process uses the browser's decoder.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn open_remote(config: &[u8]) -> Option<Option<Box<dyn VideoDecoder>>> {
    REMOTE.get().map(|r| if r.available { (r.open)(config) } else { None })
}

rabbithole_tls::thread_local! {
    static OWNER: Cell<Option<(u64, u64)>> = const { Cell::new(None) };
}

/// The tab (and epoch) whose content runs on this thread.
pub fn set_thread_owner(tab: u64, epoch: u64) {
    OWNER.with(|o| o.set(Some((tab, epoch))));
}

/// The tab this thread works for, if any.
pub fn thread_owner() -> Option<(u64, u64)> {
    OWNER.with(|o| o.get())
}

/// Carry a captured owner over to a new media thread.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn inherit(owner: Option<(u64, u64)>) {
    OWNER.with(|o| o.set(owner));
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

    fn white(rgba: &[u8]) -> bool {
        rgba.chunks(4).all(|p| p[0] > 250 && p[1] > 250 && p[2] > 250)
    }

    #[test]
    fn nv12_with_padding_and_crop_converts_to_white() {
        let d = gray_nv12(66, 42, 80, 48);
        let rgba = semi_planar_to_rgba(&d, 80, 48, (0, 0, 66, 42), Matrix::Bt709, false, false).unwrap();
        assert_eq!(rgba.len(), 66 * 42 * 4);
        assert!(white(&rgba));
        assert!(semi_planar_to_rgba(&d[..100], 80, 48, (0, 0, 66, 42), Matrix::Bt709, false, false).is_none());
    }

    #[test]
    fn i420_with_padding_converts_to_white() {
        let (w, h, stride, slice) = (64, 48, 64, 48);
        let mut d = vec![128u8; stride * slice * 3 / 2];
        d[..stride * slice].fill(235);
        let rgba = planar_to_rgba(&d, stride, slice, (0, 0, w, h), Matrix::Bt601, false).unwrap();
        assert!(white(&rgba));
    }

    #[test]
    fn picture_sizes_are_bounded() {
        assert_eq!(picture_len(64, 48), Some(64 * 48 + 64 * 24));
        // Odd sizes round the stride and the chroma rows up.
        assert_eq!(picture_len(65, 47), Some(66 * 47 + 66 * 24));
        assert_eq!(picture_len(0, 10), None);
        assert_eq!(picture_len(10, 0), None);
        assert_eq!(picture_len(MAX_SIDE + 1, 2), None);
        assert_eq!(picture_len(MAX_SIDE, MAX_SIDE), None, "above the area limit");
        assert!(picture_len(3840, 2160).is_some());
    }

    /// A padded decoder buffer whose visible rectangle is bright and whose
    /// padding is dark: compaction keeps only the rectangle.
    #[test]
    fn compaction_keeps_the_visible_rectangle() {
        for planar in [false, true] {
            let (w, h, stride, slice, cl, ct) = (33usize, 21usize, 64usize, 32usize, 4usize, 2usize);
            let mut d = vec![16u8; stride * slice * 3 / 2];
            for y in ct..ct + h {
                for x in cl..cl + w {
                    d[y * stride + x] = 235;
                }
            }
            for b in &mut d[stride * slice..] {
                *b = 128;
            }
            let data = compact(&d, stride, slice, (cl, ct, w, h), planar).unwrap();
            assert_eq!(Some(data.len()), picture_len(w as u32, h as u32));
            let p = YuvPicture { pts_us: 40_000, width: w as u32, height: h as u32, planar, matrix: 1, full_range: false, data };
            let frame = picture_to_frame(&p).unwrap();
            assert_eq!((frame.width, frame.height), (33, 21));
            assert!((frame.pts - 0.04).abs() < 1e-9);
            assert!(white(&frame.rgba), "planar {planar}");
            // A buffer too short for the crop is refused.
            assert!(compact(&d[..stride * slice], stride, slice, (cl, ct, w, h), planar).is_none());
            assert!(compact(&d, cl + w - 1, slice, (cl, ct, w, h), planar).is_none());
        }
    }

    #[test]
    fn malformed_pictures_are_refused() {
        let good = YuvPicture { pts_us: 0, width: 4, height: 2, planar: false, matrix: 0, full_range: false, data: vec![128; picture_len(4, 2).unwrap()] };
        assert!(picture_to_frame(&good).is_some());
        let mut short = good.clone();
        short.data.pop();
        assert!(picture_to_frame(&short).is_none());
        let mut long = good.clone();
        long.data.push(0);
        assert!(picture_to_frame(&long).is_none());
        let mut matrix = good.clone();
        matrix.matrix = 3;
        assert!(picture_to_frame(&matrix).is_none());
        let mut huge = good.clone();
        huge.width = MAX_SIDE + 2;
        assert!(picture_to_frame(&huge).is_none());
        let mut empty = good;
        empty.height = 0;
        assert!(picture_to_frame(&empty).is_none());
    }

    #[test]
    fn config_size_reads_the_first_sps() {
        let avcc = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/green-h264-frag.mp4")).unwrap();
        // The avcC box of the fixture.
        let at = avcc.windows(4).position(|w| w == b"avcC").unwrap();
        let len = u32::from_be_bytes(avcc[at - 4..at].try_into().unwrap()) as usize;
        assert_eq!(config_size(&avcc[at + 4..at - 4 + len]), Some((64, 48)));
        assert_eq!(config_size(&[]), None);
        assert_eq!(config_size(&[1, 0x42, 0, 0x1e, 0xff, 0xe1, 0xff, 0xff]), None);
    }

    #[test]
    fn owners_are_per_thread() {
        set_thread_owner(3, 4);
        assert_eq!(thread_owner(), Some((3, 4)));
        let owner = thread_owner();
        std::thread::spawn(move || {
            assert_eq!(thread_owner(), None);
            inherit(owner);
            assert_eq!(thread_owner(), Some((3, 4)));
        })
        .join()
        .unwrap();
    }
}
