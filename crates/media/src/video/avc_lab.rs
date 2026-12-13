//! Opt-in experiment for protected Windows renderers. Only progressive
//! 8-bit 4:2:0 AVC in MP4 with one parameter-set pair per configuration.
//! A configuration change requires a new decoder via the player.
use super::{yuv_to_rgba, Matrix, Planes, VideoDecoder, VideoFrame};
use crate::video_stats::{self, FrameTiming};
use rust_h264::decoder::{ChromaFormat, Frame, OrderedDecoder};
use rust_h264::nal::{parse_avcc, parse_avcc_config, parse_sps_info, AvccConfig, NalUnitType, SpsInfo};
use std::sync::Arc;

const CONFIG_LIMIT: usize = 4096;
pub(super) const PACKET_LIMIT: usize = 2 * 1024 * 1024;
const MAX_NALS: usize = 64;
const MAX_REORDER: u32 = 4;
const MAX_REFERENCES: u32 = 6;

pub(super) struct Avc {
    config: Vec<u8>,
    format: SpsInfo,
    inner: Option<OrderedDecoder>,
    failed: bool,
    waiting_for_idr: bool,
    last_pts: Option<f64>,
    // The file reader can supply decode timestamps in packet order (MP4
    // without composition offsets). The decoder returns display order.
    // Keep one bounded display slot per access unit, including at EOF.
    pending_times: Vec<f64>,
}

// Both RFC 6381 and avcC carry profile_idc, constraint flags and level_idc.
// Check the in-band description even if the page supplied a playable MIME type.
fn profile_supported(profile: u8, flags: u8, level: u8) -> bool {
    matches!(profile, 66 | 77 | 100) && flags & 3 == 0 && matches!(level, 10..=13 | 20..=22 | 30..=32 | 40..=42)
}

pub(super) fn accepts_codec_string(identifier: &str) -> bool {
    let Some((tag, value)) = identifier.trim().split_once('.') else { return false };
    if !tag.eq_ignore_ascii_case("avc1") || value.len() != 6 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let Ok(bytes) = u32::from_str_radix(value, 16) else { return false };
    let [_, profile, flags, level] = bytes.to_be_bytes();
    profile_supported(profile, flags, level)
}

// Reject incomplete records and extra parameter sets before the permissive
// parser can accept a valid prefix. High profile may carry an avcC extension.
fn parameters(data: &[u8]) -> Option<AvccConfig<'_>> {
    if data.len() > CONFIG_LIMIT
        || data.get(4..6)? != [0xff, 0xe1]
        || data[0] != 1
        || !profile_supported(data[1], data[2], data[3])
    {
        return None;
    }
    fn take_record<'a>(input: &mut &'a [u8], kind: u8) -> Option<&'a [u8]> {
        let n = usize::from(u16::from_be_bytes(input.get(..2)?.try_into().ok()?));
        let record = input.get(2..2 + n)?;
        if n < 2 || record[0] & 0x9f != kind || record[0] & 0x60 == 0 {
            return None;
        }
        *input = &input[2 + n..];
        Some(record)
    }
    let mut rest = &data[6..];
    let sps = take_record(&mut rest, 7)?;
    if sps.get(1..4)? != &data[1..4] {
        return None;
    }
    rest = rest.strip_prefix(&[1])?;
    take_record(&mut rest, 8)?;
    if !(rest.is_empty() || (data[1] == 100 && rest == [0xfd, 0xf8, 0xf8, 0])) {
        return None;
    }
    let cfg = parse_avcc_config(data).ok()?;
    (cfg.sps_nals.len() == 1 && cfg.pps_nals.len() == 1 && cfg.length_size == 4).then_some(cfg)
}

fn supported(s: &SpsInfo) -> bool {
    matches!(s.profile, 66 | 77 | 100)
        && s.width > 0
        && s.height > 0
        && s.width % 2 == 0
        && s.height % 2 == 0
        && (s.width..=1920).contains(&s.coded_width)
        && (s.height..=1088).contains(&s.coded_height)
        && s.chroma_format == 1
        && s.bit_depth_luma == 8
        && s.bit_depth_chroma == 8
        && s.progressive
        && s.chroma_location == 0
        && matches!(s.matrix, 1 | 2 | 5 | 6)
        && matches!(s.transfer, 1 | 2 | 6 | 13)
        && s.reference_frames <= MAX_REFERENCES
        && s.max_reorder_frames.is_some_and(|depth| depth <= MAX_REORDER)
}

pub(super) fn supports_config(data: &[u8]) -> bool {
    let Some(cfg) = parameters(data) else { return false };
    parse_sps_info(&cfg.sps_nals[0]).is_ok_and(|s| supported(&s))
}

// Validate the complete sample, including the last NAL, before feeding
// any slice. Do not let an in-band SPS change the validated allocation size.
fn packet(data: &[u8]) -> Option<(usize, bool)> {
    if data.is_empty() || data.len() > PACKET_LIMIT {
        return None;
    }
    let mut bytes = data;
    let mut count = 0;
    let mut idr = None;
    while !bytes.is_empty() {
        count += 1;
        if count > MAX_NALS {
            return None;
        }
        let len = u32::from_be_bytes(bytes.get(..4)?.try_into().ok()?) as usize;
        let end = 4usize.checked_add(len)?;
        let nal = bytes.get(4..end)?;
        if len < 2 || nal[0] & 0x80 != 0 {
            return None;
        }
        match nal[0] & 31 {
            kind @ (1 | 5) => {
                let key = kind == 5;
                // The first slice starts at macroblock zero (ue(v) = 1 bit).
                if (nal[1] & 0x80 != 0) != idr.is_none() || idr.is_some_and(|k| k != key) || (key && nal[0] & 0x60 == 0) {
                    return None;
                }
                idr = Some(key);
            }
            6 | 9 | 12 if nal[0] & 0x60 == 0 => (),
            _ => return None,
        }
        bytes = &bytes[end..];
    }
    Some((count, idr?))
}

impl Avc {
    pub(super) fn new(data: &[u8]) -> Option<Self> {
        let cfg = parameters(data)?;
        let format = parse_sps_info(cfg.sps_nals.first()?).ok()?;
        if !supported(&format) {
            return None;
        }
        let mut inner = OrderedDecoder::with_max_depth(format.max_reorder_frames? as usize);
        for nal in cfg.sps_nals.iter().chain(&cfg.pps_nals) {
            if !inner.decode_nal(nal).ok()?.is_empty() {
                return None;
            }
        }
        Some(Self {
            config: data.to_vec(),
            format,
            inner: Some(inner),
            failed: false,
            waiting_for_idr: true,
            last_pts: None,
            pending_times: Vec::new(),
        })
    }

    fn feed(&mut self, data: &[u8], pts: f64) -> Option<Vec<VideoFrame>> {
        if !pts.is_finite() {
            return None;
        }
        let (count, idr) = packet(data)?;
        if self.waiting_for_idr && !idr {
            return Some(Vec::new());
        }
        let inner = self.inner.as_mut()?;
        let nals = parse_avcc(data, 4);
        if nals.len() != count {
            return None;
        }
        if self.pending_times.len() >= MAX_REORDER as usize + 2 {
            return None;
        }
        let at = self.pending_times.partition_point(|t| *t <= pts);
        self.pending_times.insert(at, pts);
        let mut frames = Vec::new();
        for nal in &nals {
            if !matches!(nal.nal_unit_type, NalUnitType::Slice | NalUnitType::SliceIdr) {
                continue;
            }
            frames.extend(inner.decode_nal(nal).ok()?);
            if frames.len() > MAX_REORDER as usize + 2 {
                return None;
            }
        }
        self.waiting_for_idr = false;
        self.convert(frames)
    }

    fn convert(&mut self, frames: Vec<Frame>) -> Option<Vec<VideoFrame>> {
        let mut out = Vec::with_capacity(frames.len());
        if frames.len() > self.pending_times.len() {
            return None;
        }
        for frame in frames {
            let pts = self.pending_times.remove(0);
            if !pts.is_finite() || self.last_pts.is_some_and(|t| pts < t) {
                return None;
            }
            out.push(convert_frame(&self.format, frame, pts)?);
            self.last_pts = Some(pts);
        }
        Some(out)
    }
}

impl VideoDecoder for Avc {
    fn failed(&self) -> bool {
        self.failed
    }

    fn decode(&mut self, data: &[u8], pts: f64) -> Vec<VideoFrame> {
        // An MSE stream may resume after endOfStream. Rebuild only on
        // clean drain, never by retrying an unsupported packet.
        if self.failed {
            return Vec::new();
        }
        if self.inner.is_none() {
            self.flush();
        }
        self.feed(data, pts).unwrap_or_else(|| {
            self.inner = None;
            self.failed = true;
            Vec::new()
        })
    }

    fn end_of_stream(&mut self) -> Vec<VideoFrame> {
        let Some(mut inner) = self.inner.take() else { return Vec::new() };
        match self.convert(inner.flush()) {
            Some(frames) if self.pending_times.is_empty() => frames,
            _ => {
                self.failed = true;
                Vec::new()
            }
        }
    }

    fn flush(&mut self) {
        self.inner = None;
        self.failed = true;
        if let Some(clean) = Self::new(&self.config) {
            *self = clean;
        }
    }
}

fn convert_frame(format: &SpsInfo, frame: Frame, pts: f64) -> Option<VideoFrame> {
    if (frame.width, frame.height) != (format.width, format.height)
        || frame.bit_depth != 8
        || frame.chroma_format != ChromaFormat::Yuv420
    {
        return None;
    }
    let width = frame.width as usize;
    let height = frame.height as usize;
    let luma_len = width.checked_mul(height)?;
    let chroma_len = (width / 2).checked_mul(height / 2)?;
    let rgba_len = luma_len.checked_mul(4)?;
    if frame.y.len() != luma_len || frame.u.len() != chroma_len || frame.v.len() != chroma_len {
        return None;
    }
    let planes =
        Planes { y: &frame.y, u: &frame.u, v: &frame.v, strides: [width, width / 2, width / 2], hbd: false, shift: 0 };
    let matrix = match format.matrix {
        1 => Matrix::Bt709,
        2 if format.height > 576 => Matrix::Bt709,
        _ => Matrix::Bt601,
    };
    let start = video_stats::clock();
    let rgba = yuv_to_rgba(&planes, width, height, 1, 1, matrix, format.full_range);
    if rgba.len() != rgba_len {
        return None;
    }
    Some(VideoFrame {
        pts,
        timing: FrameTiming::converted(start),
        width: frame.width,
        height: frame.height,
        rgba: Arc::new(rgba),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mse::{SourceBufferState, TrackBuffer};

    const GREEN: &[u8] = include_bytes!("../../tests/fixtures/green-h264-frag.mp4");
    const BLUE: &[u8] = include_bytes!("../../tests/fixtures/blue-h264-bframes-frag.mp4");

    fn track(bytes: &[u8]) -> TrackBuffer {
        let mut source = SourceBufferState::new("video/mp4").unwrap();
        source.append(bytes).unwrap();
        source.tracks.pop().unwrap()
    }

    #[test]
    fn only_advertise_supported_avc1_identifiers() {
        for id in ["avc1.42E01E", "AVC1.4d401f", "avc1.64002A"] {
            assert!(accepts_codec_string(id), "{id}");
        }
        for id in [
            "avc3.42001e",
            "avc1.6e001e",
            "avc1.640033",
            "avc1",
            "avc1.",
            "avc1.42031e",
            "avc1.42001",
            "avc1.64002x",
            "avc1.64001f.",
        ] {
            assert!(!accepts_codec_string(id), "{id}");
        }
    }

    #[test]
    fn clean_drain_can_resume_but_a_failed_sample_requires_reset() {
        let t = track(GREEN);
        let mut d = Avc::new(&t.info.codec_private).unwrap();
        for _ in 0..2 {
            let n: usize = t.frames.iter().map(|f| d.decode(&f.data, f.pts).len()).sum();
            assert_eq!(n + d.end_of_stream().len(), t.frames.len());
            assert!(!d.failed());
        }
        d.decode(&[], 0.0);
        assert!(d.failed());
        assert!(d.decode(&t.frames[0].data, 0.0).is_empty() && d.failed());
        d.flush();
        assert!(!d.failed());
    }

    #[test]
    fn decode_pixels_and_timestamps_after_seek() {
        for (bytes, width, height, count, rgb) in [(GREEN, 64, 48, 5, [0, 127, 0]), (BLUE, 66, 42, 12, [0, 0, 254])] {
            let t = track(bytes);
            let mut decoder = Avc::new(&t.info.codec_private).unwrap();
            let mut times: Vec<_> = t.frames.iter().map(|f| f.pts).collect();
            times.sort_by(f64::total_cmp);
            decoder.decode(&t.frames[0].data, t.frames[0].pts);
            for _ in 0..2 {
                decoder.flush();
                let mut out = Vec::new();
                for f in &t.frames {
                    out.extend(decoder.decode(&f.data, f.pts));
                }
                let tail = decoder.end_of_stream();
                assert!(!tail.is_empty());
                out.extend(tail);
                assert!(decoder.end_of_stream().is_empty());
                assert_eq!(out.len(), count);
                assert_eq!(out.iter().map(|f| f.pts).collect::<Vec<_>>(), times);
                for frame in out {
                    assert_eq!((frame.width, frame.height), (width, height));
                    assert_eq!(frame.rgba.len(), (width * height * 4) as usize);
                    for px in frame.rgba.chunks_exact(4) {
                        assert_eq!(px[3], 255);
                        for (a, b) in px[..3].iter().zip(rgb) {
                            assert!(a.abs_diff(b) <= 5);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn file_reader_decode_timestamps_still_present_all_b_pictures() {
        let t = track(BLUE);
        let mut d = Avc::new(&t.info.codec_private).unwrap();
        let mut output = Vec::new();
        for f in &t.frames {
            output.extend(d.decode(&f.data, f.dts));
        }
        output.extend(d.end_of_stream());
        assert_eq!(output.iter().map(|f| f.pts).collect::<Vec<_>>(), t.frames.iter().map(|f| f.dts).collect::<Vec<_>>());
        assert!(d.pending_times.is_empty());
    }

    #[test]
    fn only_complete_bounded_records_and_samples() {
        let t = track(GREEN);
        let cfg = &t.info.codec_private;
        for i in 0..cfg.len() {
            assert!(Avc::new(&cfg[..i]).is_none());
        }
        let mut extra = cfg.to_vec();
        extra.push(1);
        assert!(Avc::new(&extra).is_none());
        let mut s = parse_sps_info(&parameters(cfg).unwrap().sps_nals[0]).unwrap();
        s.coded_width = u32::MAX;
        assert!(!supported(&s));
        let sample = &t.frames[0].data;
        assert!(packet(sample).is_some());
        assert!(packet(&sample[..sample.len() - 1]).is_none());
        assert!(packet(&[0, 0, 0, 2, 0x67, 0x80]).is_none());
        assert!(packet(&[0, 0, 0, 2, 0x65, 0x80, 0]).is_none());
        assert!(packet(&[0, 0, 0, 2, 0x65, 0x80].repeat(MAX_NALS + 1)).is_none());
        let mut d = Avc::new(cfg).unwrap();
        d.decode(sample, f64::NAN);
        assert!(d.inner.is_none());
        assert!(d.end_of_stream().is_empty());
        d.flush();
        assert!(d.inner.is_some());
    }
}
