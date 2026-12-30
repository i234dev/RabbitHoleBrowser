//! H.264 decoding brokered by the browser for the isolated Android renderer
//! (see docs/multiprocess.md, "H.264 across processes"). The renderer sends
//! the codec configuration and access units of one stream; the browser runs
//! the platform decoder and answers with compact YUV pictures. Decoding
//! bounds every length before it allocates: a configuration, an access unit,
//! the pictures of one answer and each picture's size.

use super::{Decode, Encode, Reader, WireError, Writer};

/// Largest picture side the browser decodes for a renderer.
pub const MAX_SIDE: u32 = 4096;
/// Largest picture area (pixels).
pub const MAX_AREA: u64 = 4096 * 2304;
/// Largest codec configuration (avcC record).
pub const MAX_CONFIG: usize = 64 * 1024;
/// Largest access unit.
pub const MAX_UNIT: usize = 4 << 20;
/// Most pictures in one answer.
pub const MAX_PICTURES: usize = 8;
/// Most picture bytes in one answer (below the channel's message limit).
pub const MAX_REPLY_BYTES: usize = 40 << 20;

/// Renderer to browser. `tab` and `epoch` name the tab the decoder belongs
/// to; the browser checks them against the tabs of the process when the
/// decoder opens and against the decoder's owner on every later request.
#[derive(Debug, PartialEq)]
pub enum AvcRequest {
    /// Create decoder `decoder` (a number the renderer picks, unique in the
    /// process) for this avcC record. The answer is `AvcReply::Opened`.
    Open { tab: u64, epoch: u64, decoder: u32, config: Vec<u8> },
    /// One access unit as stored in the container (length-prefixed NAL
    /// units). The answer is `AvcReply::Pictures` with the same `seq`.
    Decode { tab: u64, epoch: u64, decoder: u32, seq: u64, pts_us: i64, data: Vec<u8> },
    /// End of the coded stream: return the pictures held for reordering.
    /// The answer is `AvcReply::Pictures` with the same `seq`.
    End { tab: u64, epoch: u64, decoder: u32, seq: u64 },
    /// Drop decoder state (a seek). No answer.
    Flush { tab: u64, epoch: u64, decoder: u32 },
    /// The renderer is done with the decoder. No answer.
    Close { tab: u64, epoch: u64, decoder: u32 },
}

/// Browser to renderer.
#[derive(Debug, PartialEq)]
pub enum AvcReply {
    /// `busy`: refused because the decoders are all in use, so a later try can do.
    Opened { decoder: u32, ok: bool, busy: bool },
    /// The pictures that came out (display order). `failed`: the decoder is
    /// gone or stopped working; the renderer stops using it.
    Pictures { decoder: u32, seq: u64, pictures: Vec<AvcPicture>, failed: bool },
}

/// The visible rectangle of a decoded picture, 4:2:0: luma rows of
/// `width` rounded up to even bytes, then interleaved chroma (NV12) or the
/// U and V planes (I420). See [`picture_len`].
#[derive(Clone, PartialEq)]
pub struct AvcPicture {
    pub pts_us: i64,
    pub width: u32,
    pub height: u32,
    pub planar: bool,
    /// 0 BT.601, 1 BT.709, 2 BT.2020.
    pub matrix: u8,
    pub full_range: bool,
    pub data: Vec<u8>,
}

impl std::fmt::Debug for AvcPicture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let sum = self.data.iter().fold(0u32, |a, &b| a.wrapping_mul(31).wrapping_add(b as u32));
        write!(f, "AvcPicture({}x{} @ {} us, planar {}, matrix {}, full {}, {} bytes, sum {sum:08x})", self.width, self.height, self.pts_us, self.planar, self.matrix, self.full_range, self.data.len())
    }
}

/// Bytes of a `width` x `height` picture, or None outside the limits.
pub fn picture_len(width: u32, height: u32) -> Option<usize> {
    if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE || u64::from(width) * u64::from(height) > MAX_AREA {
        return None;
    }
    let (w, h) = (width as usize, height as usize);
    Some(w.div_ceil(2) * 2 * (h + h.div_ceil(2)))
}

fn bounded_bytes(r: &mut Reader, limit: usize) -> Result<Vec<u8>, WireError> {
    let n = r.len(1)?;
    if n > limit {
        return Err(WireError::Length(n as u64));
    }
    Ok(r.take(n)?.to_vec())
}

impl Encode for AvcRequest {
    fn encode(&self, w: &mut Writer) {
        match self {
            AvcRequest::Open { tab, epoch, decoder, config } => { w.tag(0); tab.encode(w); epoch.encode(w); decoder.encode(w); w.byte_vec(config); }
            AvcRequest::Decode { tab, epoch, decoder, seq, pts_us, data } => {
                w.tag(1);
                tab.encode(w);
                epoch.encode(w);
                decoder.encode(w);
                seq.encode(w);
                pts_us.encode(w);
                w.byte_vec(data);
            }
            AvcRequest::End { tab, epoch, decoder, seq } => { w.tag(2); tab.encode(w); epoch.encode(w); decoder.encode(w); seq.encode(w); }
            AvcRequest::Flush { tab, epoch, decoder } => { w.tag(3); tab.encode(w); epoch.encode(w); decoder.encode(w); }
            AvcRequest::Close { tab, epoch, decoder } => { w.tag(4); tab.encode(w); epoch.encode(w); decoder.encode(w); }
        }
    }
}

impl Decode for AvcRequest {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(match r.tag()? {
            0 => AvcRequest::Open { tab: u64::decode(r)?, epoch: u64::decode(r)?, decoder: u32::decode(r)?, config: bounded_bytes(r, MAX_CONFIG)? },
            1 => AvcRequest::Decode {
                tab: u64::decode(r)?,
                epoch: u64::decode(r)?,
                decoder: u32::decode(r)?,
                seq: u64::decode(r)?,
                pts_us: i64::decode(r)?,
                data: bounded_bytes(r, MAX_UNIT)?,
            },
            2 => AvcRequest::End { tab: u64::decode(r)?, epoch: u64::decode(r)?, decoder: u32::decode(r)?, seq: u64::decode(r)? },
            3 => AvcRequest::Flush { tab: u64::decode(r)?, epoch: u64::decode(r)?, decoder: u32::decode(r)? },
            4 => AvcRequest::Close { tab: u64::decode(r)?, epoch: u64::decode(r)?, decoder: u32::decode(r)? },
            t => return Err(WireError::Tag("AvcRequest", t)),
        })
    }
}

impl Encode for AvcPicture {
    fn encode(&self, w: &mut Writer) {
        self.pts_us.encode(w);
        self.width.encode(w);
        self.height.encode(w);
        self.planar.encode(w);
        self.matrix.encode(w);
        self.full_range.encode(w);
        w.byte_vec(&self.data);
    }
}

impl Decode for AvcPicture {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        let pts_us = i64::decode(r)?;
        let width = u32::decode(r)?;
        let height = u32::decode(r)?;
        let planar = bool::decode(r)?;
        let matrix = u8::decode(r)?;
        if matrix > 2 {
            return Err(WireError::Invalid("colour matrix"));
        }
        let full_range = bool::decode(r)?;
        let expected = picture_len(width, height).ok_or(WireError::Invalid("picture size"))?;
        let n = r.len(1)?;
        if n != expected {
            return Err(WireError::Length(n as u64));
        }
        let data = r.take(n)?.to_vec();
        Ok(AvcPicture { pts_us, width, height, planar, matrix, full_range, data })
    }
}

impl Encode for AvcReply {
    fn encode(&self, w: &mut Writer) {
        match self {
            AvcReply::Opened { decoder, ok, busy } => { w.tag(0); decoder.encode(w); ok.encode(w); busy.encode(w); }
            AvcReply::Pictures { decoder, seq, pictures, failed } => { w.tag(1); decoder.encode(w); seq.encode(w); pictures.encode(w); failed.encode(w); }
        }
    }
}

impl Decode for AvcReply {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(match r.tag()? {
            0 => AvcReply::Opened { decoder: u32::decode(r)?, ok: bool::decode(r)?, busy: bool::decode(r)? },
            1 => {
                let decoder = u32::decode(r)?;
                let seq = u64::decode(r)?;
                let n = r.len(1)?;
                if n > MAX_PICTURES {
                    return Err(WireError::Length(n as u64));
                }
                let mut pictures = Vec::with_capacity(n);
                let mut bytes = 0usize;
                for _ in 0..n {
                    let p = AvcPicture::decode(r)?;
                    bytes += p.data.len();
                    if bytes > MAX_REPLY_BYTES {
                        return Err(WireError::Length(bytes as u64));
                    }
                    pictures.push(p);
                }
                AvcReply::Pictures { decoder, seq, pictures, failed: bool::decode(r)? }
            }
            t => return Err(WireError::Tag("AvcReply", t)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::wire::{from_bytes, to_bytes};
    use super::super::{ToBrowser, ToRenderer};
    use super::*;

    fn same<T: Encode + Decode + std::fmt::Debug>(v: &T) {
        let bytes = to_bytes(v);
        assert_eq!(format!("{:?}", from_bytes::<T>(&bytes).unwrap()), format!("{v:?}"));
        for n in 0..bytes.len() {
            assert!(from_bytes::<T>(&bytes[..n]).is_err(), "truncated at {n}");
        }
    }

    fn picture(width: u32, height: u32) -> AvcPicture {
        let len = picture_len(width, height).unwrap();
        AvcPicture { pts_us: 33_366, width, height, planar: false, matrix: 1, full_range: false, data: (0..len).map(|i| i as u8).collect() }
    }

    #[test]
    fn avc_messages_round_trip() {
        for m in [
            AvcRequest::Open { tab: 1, epoch: 2, decoder: 3, config: vec![1, 0x64, 0, 0x1f] },
            AvcRequest::Decode { tab: 1, epoch: 2, decoder: 3, seq: 4, pts_us: -5, data: vec![0, 0, 0, 1, 0x65] },
            AvcRequest::Decode { tab: 1, epoch: 2, decoder: 3, seq: 5, pts_us: 0, data: Vec::new() },
            AvcRequest::End { tab: 1, epoch: 2, decoder: 3, seq: 6 },
            AvcRequest::Flush { tab: 1, epoch: 2, decoder: 3 },
            AvcRequest::Close { tab: 1, epoch: 2, decoder: 3 },
        ] {
            same(&m);
            same(&ToBrowser::Avc(m));
        }
        for m in [
            AvcReply::Opened { decoder: 3, ok: true, busy: false },
            AvcReply::Opened { decoder: 3, ok: false, busy: true },
            AvcReply::Pictures { decoder: 3, seq: 4, pictures: vec![picture(64, 48), AvcPicture { planar: true, ..picture(33, 21) }], failed: false },
            AvcReply::Pictures { decoder: 3, seq: 4, pictures: Vec::new(), failed: true },
        ] {
            same(&m);
            same(&ToRenderer::Avc(m));
        }
        let back: AvcReply = from_bytes(&to_bytes(&AvcReply::Pictures { decoder: 1, seq: 1, pictures: vec![picture(4, 2)], failed: false })).unwrap();
        let AvcReply::Pictures { pictures, .. } = back else { panic!() };
        assert_eq!(pictures[0], picture(4, 2), "the pixels survive");
    }

    #[test]
    fn oversized_or_malformed_avc_messages_are_refused() {
        // An access unit or a configuration above its cap.
        let big = AvcRequest::Decode { tab: 1, epoch: 1, decoder: 1, seq: 1, pts_us: 0, data: vec![0; MAX_UNIT + 1] };
        assert!(from_bytes::<AvcRequest>(&to_bytes(&big)).is_err());
        let ok = AvcRequest::Decode { tab: 1, epoch: 1, decoder: 1, seq: 1, pts_us: 0, data: vec![0; MAX_UNIT] };
        assert!(from_bytes::<AvcRequest>(&to_bytes(&ok)).is_ok());
        let config = AvcRequest::Open { tab: 1, epoch: 1, decoder: 1, config: vec![0; MAX_CONFIG + 1] };
        assert!(from_bytes::<AvcRequest>(&to_bytes(&config)).is_err());
        // A huge announced length in a tiny message allocates nothing.
        let mut w = Writer::new();
        w.tag(1);
        for _ in 0..3 { w.u64(1); }
        w.u32(1);
        w.u64(1);
        w.u64(0);
        w.u64(u64::MAX);
        assert!(from_bytes::<AvcRequest>(&w.buf).is_err());
        // Unknown tags.
        let mut w = Writer::new();
        w.tag(9);
        assert!(from_bytes::<AvcRequest>(&w.buf).is_err());
        assert!(from_bytes::<AvcReply>(&w.buf).is_err());
        // A picture whose bytes do not match its size, a size above the
        // limits, an unknown colour matrix, or too many pictures.
        let wrong_len = |p: AvcPicture, data_len: usize| {
            let mut w = Writer::new();
            p.pts_us.encode(&mut w);
            p.width.encode(&mut w);
            p.height.encode(&mut w);
            p.planar.encode(&mut w);
            p.matrix.encode(&mut w);
            p.full_range.encode(&mut w);
            w.byte_vec(&vec![0; data_len]);
            from_bytes::<AvcPicture>(&w.buf)
        };
        let len = picture_len(64, 48).unwrap();
        assert!(wrong_len(picture(64, 48), len).is_ok());
        assert!(wrong_len(picture(64, 48), len - 1).is_err());
        assert!(wrong_len(picture(64, 48), len + 1).is_err());
        assert!(wrong_len(AvcPicture { width: MAX_SIDE + 2, ..picture(64, 48) }, len).is_err());
        assert!(wrong_len(AvcPicture { width: 0, ..picture(64, 48) }, 0).is_err());
        assert!(wrong_len(AvcPicture { matrix: 3, ..picture(64, 48) }, len).is_err());
        let many = AvcReply::Pictures { decoder: 1, seq: 1, pictures: vec![picture(2, 2); MAX_PICTURES + 1], failed: false };
        assert!(from_bytes::<AvcReply>(&to_bytes(&many)).is_err());
        let limit = AvcReply::Pictures { decoder: 1, seq: 1, pictures: vec![picture(2, 2); MAX_PICTURES], failed: false };
        assert!(from_bytes::<AvcReply>(&to_bytes(&limit)).is_ok());
        // Too many picture bytes in one answer.
        let huge = AvcReply::Pictures { decoder: 1, seq: 1, pictures: vec![picture(4096, 2304); 3], failed: false };
        assert!(from_bytes::<AvcReply>(&to_bytes(&huge)).is_err());
    }
}
