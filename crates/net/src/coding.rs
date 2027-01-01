//! HTTP content codings (`Content-Encoding`): gzip, deflate (zlib or raw),
//! br and zstd, decoded as browsers do.
//!
//! Browsers are lenient where servers are commonly sloppy, and pages rely
//! on it: bytes after the end of a brotli stream or of the last gzip member
//! are ignored, gzip members and zstd frames may be concatenated (zstd
//! skippable frames are skipped), a stream cut short yields what was
//! decoded, and every `Content-Encoding` field line counts (a CDN that
//! appends its own line stacks its coding on the origin's).

use std::io::{self, BufRead, Read};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// How many codings one response may carry (`identity` does not count).
const MAX_CODINGS: usize = 5;

/// How many gzip members or zstd frames in a row may decode to nothing.
const MAX_EMPTY_MEMBERS: usize = 1024;

/// The largest zstd window of an HTTP response (RFC 9659).
const MAX_ZSTD_WINDOW: u64 = 8 << 20;

/// How much the decoders of a response may read, all together, before the
/// last one gives any output.
const MAX_SILENT_INPUT: u64 = 64 << 20;

/// The most that one read of a decoded body gives.
const MAX_READ: usize = 1 << 20;

/// Every coding named by the response's `Content-Encoding` field lines,
/// lowercased, in the order they were applied (`identity` dropped). The list
/// ends one past `MAX_CODINGS`.
pub fn content_codings(headers: &[(String, String)]) -> Vec<String> {
    headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("content-encoding"))
        .flat_map(|(_, v)| v.split(','))
        .map(|c| c.trim_matches([' ', '\t']).to_ascii_lowercase())
        .filter(|c| !c.is_empty() && c != "identity")
        .take(MAX_CODINGS + 1)
        .collect()
}

/// Wrap a body reader with the decoders for its `Content-Encoding`
/// (applied in reverse order). Unknown codings pass the bytes through; a
/// response with more than `MAX_CODINGS` is an error.
pub fn decode_content(headers: &[(String, String)], body: Box<dyn Read + Send>) -> io::Result<Box<dyn Read + Send>> {
    let codings = content_codings(headers);
    if codings.len() > MAX_CODINGS {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("more than {MAX_CODINGS} content codings")));
    }
    let silent = Arc::new(AtomicU64::new(0));
    let mut decoded = false;
    let mut r = body;
    for coding in codings.into_iter().rev() {
        r = match coding.as_str() {
            "gzip" | "x-gzip" | "deflate" | "br" | "zstd" => {
                decoded = true;
                let inner = Box::new(Coded { inner: r, silent: silent.clone() });
                Box::new(LazyDecoder { coding, inner: Some(inner), dec: None })
            }
            _ => r,
        };
    }
    Ok(if decoded { Box::new(Decoded { inner: r, silent }) } else { r })
}

/// The input of one decoder, counted until the response gives output.
struct Coded {
    inner: Box<dyn Read + Send>,
    silent: Arc<AtomicU64>,
}

impl Read for Coded {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        if self.silent.fetch_add(n as u64, Ordering::Relaxed) + n as u64 > MAX_SILENT_INPUT {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "too much coded input without output"));
        }
        Ok(n)
    }
}

/// The output of the last decoder.
struct Decoded {
    inner: Box<dyn Read + Send>,
    silent: Arc<AtomicU64>,
}

impl Read for Decoded {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let most = buf.len().min(MAX_READ);
        let n = self.inner.read(&mut buf[..most])?;
        if n > 0 {
            self.silent.store(0, Ordering::Relaxed);
        }
        Ok(n)
    }
}

/// The coded bytes of one decoder, buffered. [`Src::peek`] looks ahead in the
/// same buffer, however the input is split.
struct Src {
    inner: Box<dyn Read + Send>,
    buf: Box<[u8]>,
    pos: usize,
    end: usize,
}

impl Src {
    fn new(inner: Box<dyn Read + Send>) -> Src {
        Src { inner, buf: vec![0; 16 * 1024].into(), pos: 0, end: 0 }
    }

    /// The next bytes, at least `n` of them (far fewer than the buffer
    /// holds) unless the input ends before. They stay unread.
    fn peek(&mut self, n: usize) -> io::Result<&[u8]> {
        if self.buf.len() - self.pos < n {
            self.buf.copy_within(self.pos..self.end, 0);
            self.end -= self.pos;
            self.pos = 0;
        }
        while self.end - self.pos < n {
            match self.inner.read(&mut self.buf[self.end..]) {
                Ok(0) => break,
                Ok(got) => self.end += got,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(&self.buf[self.pos..self.end])
    }
}

impl BufRead for Src {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.pos == self.end {
            self.pos = 0;
            self.end = 0;
            self.end = self.inner.read(&mut self.buf)?;
        }
        Ok(&self.buf[self.pos..self.end])
    }

    fn consume(&mut self, n: usize) {
        self.pos = (self.pos + n).min(self.end);
    }
}

impl Read for Src {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.pos == self.end && out.len() >= self.buf.len() {
            return self.inner.read(out);
        }
        let n = self.fill_buf()?.read(out)?;
        self.consume(n);
        Ok(n)
    }
}

/// Counts a member or frame that decoded to nothing.
fn count_empty(empty: &mut usize) -> io::Result<()> {
    *empty += 1;
    if *empty > MAX_EMPTY_MEMBERS {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("more than {MAX_EMPTY_MEMBERS} empty members in a row")));
    }
    Ok(())
}

/// Defers building the decoder until the first read, so empty bodies
/// (204, HEAD, redirects) labelled with a coding read as empty.
struct LazyDecoder {
    coding: String,
    inner: Option<Box<dyn Read + Send>>,
    dec: Option<Box<dyn Read + Send>>,
}

impl Read for LazyDecoder {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.dec.is_none() {
            let Some(inner) = self.inner.take() else { return Ok(0) };
            let mut br = Src::new(inner);
            let first = {
                let b = br.peek(2)?;
                if b.is_empty() {
                    return Ok(0);
                }
                b.to_vec()
            };
            self.dec = Some(match self.coding.as_str() {
                "gzip" | "x-gzip" => Box::new(GzipMembers { src: Some(br), dec: None, members: 0, empty: 0, done: false }),
                "deflate" => {
                    // RFC 9110 says zlib; some servers send raw deflate.
                    let zlib = first.len() >= 2 && first[0] & 0x0f == 8 && ((first[0] as u16) << 8 | first[1] as u16) % 31 == 0;
                    if zlib {
                        Box::new(Truncatable::new(flate2::bufread::ZlibDecoder::new(br)))
                    } else {
                        Box::new(Truncatable::new(flate2::bufread::DeflateDecoder::new(br)))
                    }
                }
                // The large window format is not the `br` coding (RFC 7932).
                "br" if first[0] & 0x7f == 0x11 => return Err(io::Error::new(io::ErrorKind::InvalidData, "brotli window too large")),
                "br" => Box::new(Brotli { dec: brotli_decompressor::Decompressor::new(br, 64 * 1024), done: false }),
                "zstd" => Box::new(ZstdFrames { src: Some(br), dec: None, frames: 0, produced: false, empty: 0, done: false }),
                _ => Box::new(br),
            });
        }
        self.dec.as_mut().unwrap().read(buf)
    }
}

/// A truncated body ends with what was decoded (browsers show a cut-off
/// page rather than nothing).
struct Truncatable<R> {
    inner: R,
    produced: bool,
    done: bool,
    truncated: bool,
}

impl<R: Read> Truncatable<R> {
    fn new(inner: R) -> Self {
        Truncatable { inner, produced: false, done: false, truncated: false }
    }
}

impl<R: Read> Read for Truncatable<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.done {
            return Ok(0);
        }
        match self.inner.read(buf) {
            Ok(0) => {
                self.done = true;
                Ok(0)
            }
            Ok(n) => {
                self.produced = true;
                Ok(n)
            }
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof && self.produced => {
                self.done = true;
                self.truncated = true;
                Ok(0)
            }
            Err(e) => Err(e),
        }
    }
}

/// Brotli: the stream's own end is the body's end; anything after it is
/// ignored, and reads after the end keep returning 0.
struct Brotli {
    dec: brotli_decompressor::Decompressor<Src>,
    done: bool,
}

impl Read for Brotli {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.done || buf.is_empty() {
            return Ok(0);
        }
        match self.dec.read(buf) {
            Ok(0) => {
                self.done = true;
                Ok(0)
            }
            Ok(n) => Ok(n),
            Err(e) if e.kind() == io::ErrorKind::InvalidData => Err(io::Error::new(io::ErrorKind::InvalidData, "invalid brotli data")),
            Err(e) => Err(e),
        }
    }
}

const GZIP_MAGIC: [u8; 2] = [0x1f, 0x8b];
const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];

/// The window that the zstd frame at the start of `src` asks for (RFC 8878
/// §3.1.1.1), which is its content size when it is a single segment. `None`:
/// no complete frame header, which the decoder reports.
fn zstd_window(src: &mut Src) -> io::Result<Option<u64>> {
    let head = src.peek(5)?;
    if head.len() < 5 || !head.starts_with(&ZSTD_MAGIC) {
        return Ok(None);
    }
    let descriptor = head[4];
    let single_segment = descriptor & 0x20 != 0;
    let dictionary = [0, 1, 2, 4][usize::from(descriptor & 3)];
    let content_size = match descriptor >> 6 {
        0 => usize::from(single_segment),
        flag => 1 << flag,
    };
    let at = if single_segment { 5 + dictionary } else { 5 };
    let len = if single_segment { at + content_size } else { 6 };
    let head = src.peek(len)?;
    if head.len() < len {
        return Ok(None);
    }
    Ok(Some(if single_segment {
        let size = head[at..len].iter().rev().fold(0, |n, b| n << 8 | u64::from(*b));
        if content_size == 2 { size + 256 } else { size }
    } else {
        let base = 1u64 << (10 + (head[at] >> 3));
        base + base / 8 * u64::from(head[at] & 7)
    }))
}

/// gzip: concatenated members are decoded in turn; bytes after the last
/// member that do not start another one are ignored.
struct GzipMembers {
    src: Option<Src>,
    dec: Option<Truncatable<flate2::bufread::GzDecoder<Src>>>,
    members: usize,
    /// Members in a row without output.
    empty: usize,
    done: bool,
}

impl Read for GzipMembers {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.done || buf.is_empty() {
                return Ok(0);
            }
            if self.dec.is_none() {
                let Some(src) = self.src.as_mut() else { return Ok(0) };
                let next = src.peek(2)?;
                if self.members > 0 && !next.starts_with(&GZIP_MAGIC) {
                    // Trailing bytes (padding, garbage): the body ended.
                    self.done = true;
                    return Ok(0);
                }
                self.members += 1;
                self.dec = self.src.take().map(|src| Truncatable::new(flate2::bufread::GzDecoder::new(src)));
            }
            let dec = self.dec.as_mut().unwrap();
            match dec.read(buf) {
                Ok(0) => {
                    let dec = self.dec.take().unwrap();
                    if dec.truncated {
                        self.done = true;
                        return Ok(0);
                    }
                    if !dec.produced {
                        count_empty(&mut self.empty)?;
                    }
                    self.src = Some(dec.inner.into_inner());
                }
                Ok(n) => {
                    self.empty = 0;
                    return Ok(n);
                }
                Err(_) if self.members > 1 && !dec.produced => {
                    // A later "member" that is not one: ignore the rest.
                    self.done = true;
                    return Ok(0);
                }
                Err(e) => return Err(e),
            }
        }
    }
}

/// zstd: frames are decoded in turn and skippable frames are skipped.
struct ZstdFrames {
    src: Option<Src>,
    dec: Option<ruzstd::decoding::StreamingDecoder<Src, ruzstd::decoding::FrameDecoder>>,
    frames: usize,
    /// Whether the current frame gave any output.
    produced: bool,
    /// Frames in a row without output, skippable ones included.
    empty: usize,
    done: bool,
}

impl Read for ZstdFrames {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.done || buf.is_empty() {
                return Ok(0);
            }
            if self.dec.is_none() {
                let Some(src) = self.src.as_mut() else { return Ok(0) };
                let head = src.peek(8)?;
                if head.is_empty() || self.frames > 0 && !head.starts_with(&ZSTD_MAGIC) && !(head.len() >= 4 && head[0] & 0xf0 == 0x50 && head[1..4] == [0x2a, 0x4d, 0x18]) {
                    // End of input, or trailing bytes after the last frame.
                    self.done = true;
                    return Ok(0);
                }
                if head.len() >= 8 && head[0] & 0xf0 == 0x50 && head[1..4] == [0x2a, 0x4d, 0x18] {
                    // Skippable frame: magic, 4-byte length, payload.
                    let len = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as u64;
                    count_empty(&mut self.empty)?;
                    io::copy(&mut src.take(8 + len), &mut io::sink())?;
                    continue;
                }
                if zstd_window(src)?.is_some_and(|window| window > MAX_ZSTD_WINDOW) {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "zstd window too large"));
                }
                let Some(src) = self.src.take() else { return Ok(0) };
                match ruzstd::decoding::StreamingDecoder::new(src) {
                    Ok(d) => {
                        self.frames += 1;
                        self.produced = false;
                        self.dec = Some(d);
                    }
                    Err(e) => return Err(io::Error::new(io::ErrorKind::InvalidData, format!("zstd: {e}"))),
                }
            }
            match self.dec.as_mut().unwrap().read(buf) {
                Ok(0) => {
                    let d = self.dec.take().unwrap();
                    if !self.produced {
                        count_empty(&mut self.empty)?;
                    }
                    self.src = Some(d.into_inner());
                }
                Ok(n) => {
                    self.empty = 0;
                    self.produced = true;
                    return Ok(n);
                }
                Err(e) => return Err(e),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn h(lines: &[&str]) -> Vec<(String, String)> {
        lines.iter().map(|v| ("content-encoding".to_string(), v.to_string())).collect()
    }

    /// Decode with small reads, then check further reads stay at 0.
    fn decode(headers: &[(String, String)], body: Vec<u8>) -> io::Result<Vec<u8>> {
        let mut r = decode_content(headers, Box::new(io::Cursor::new(body)))?;
        let mut out = Vec::new();
        let mut buf = [0u8; 7];
        loop {
            let n = r.read(&mut buf)?;
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        for _ in 0..3 {
            assert_eq!(r.read(&mut buf)?, 0, "read after the end");
        }
        Ok(out)
    }

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    fn zlib(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    fn zstd(data: &[u8]) -> Vec<u8> {
        ruzstd::encoding::compress_to_vec(data, ruzstd::encoding::CompressionLevel::Fastest)
    }

    // "hello\n" as a brotli stream (window 22, one metablock).
    const BR_HELLO: &[u8] = b"\x8f\x02\x80hello\n\x03";

    #[test]
    fn brotli_ignores_bytes_after_the_stream() {
        assert_eq!(decode(&h(&["br"]), BR_HELLO.to_vec()).unwrap(), b"hello\n");
        let mut extra = BR_HELLO.to_vec();
        extra.extend_from_slice(b"goodbye\n");
        assert_eq!(decode(&h(&["br"]), extra).unwrap(), b"hello\n");
        // Empty streams (any window size) and empty bodies.
        assert_eq!(decode(&h(&["br"]), vec![0x3b]).unwrap(), b"");
        assert_eq!(decode(&h(&["br"]), vec![0x06]).unwrap(), b"");
        assert_eq!(decode(&h(&["br"]), vec![]).unwrap(), b"");
        // Not brotli at all is still an error.
        assert!(decode(&h(&["br"]), b"<html>plain text, mislabelled</html>".to_vec()).is_err());
    }

    #[test]
    fn gzip_members_trailing_bytes_and_truncation() {
        let text = b"0123456789abcdef".repeat(300);
        let mut two = gzip(&text[..1000]);
        two.extend(gzip(&text[1000..]));
        assert_eq!(decode(&h(&["gzip"]), two.clone()).unwrap(), text);
        let mut padded = two.clone();
        padded.extend_from_slice(&[0u8; 9]);
        assert_eq!(decode(&h(&["x-gzip"]), padded).unwrap(), text);
        let mut garbage = gzip(&text);
        garbage.extend_from_slice(b"\x1fjunk");
        assert_eq!(decode(&h(&["gzip"]), garbage).unwrap(), text);
        // Cut off inside the deflate data: what was decoded is kept.
        let mut x = 1u32;
        let text: Vec<u8> = (0..20_000)
            .map(|_| {
                x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                b'a' + (x >> 16) as u8 % 26
            })
            .collect();
        let full = gzip(&text);
        let cut = decode(&h(&["gzip"]), full[..full.len() / 2].to_vec()).unwrap();
        assert!(!cut.is_empty() && text.starts_with(&cut), "{}", cut.len());
        assert!(decode(&h(&["gzip"]), b"not gzip".to_vec()).is_err());
    }

    #[test]
    fn zstd_frames_skippable_frames_and_trailing_bytes() {
        let text = b"zstandard frames ".repeat(200);
        let mut body = zstd(&text[..1500]);
        body.extend_from_slice(&[0x5a, 0x2a, 0x4d, 0x18, 3, 0, 0, 0, 1, 2, 3]);
        body.extend(zstd(&text[1500..]));
        assert_eq!(decode(&h(&["zstd"]), body.clone()).unwrap(), text);
        body.extend_from_slice(b"\0\0trailing");
        assert_eq!(decode(&h(&["zstd"]), body).unwrap(), text);
    }

    #[test]
    fn every_content_encoding_line_counts() {
        let text = b"stacked codings ".repeat(50);
        // deflate applied first, then gzip (a second field line).
        let body = gzip(&zlib(&text));
        assert_eq!(decode(&h(&["deflate", "GZIP"]), body.clone()).unwrap(), text);
        assert_eq!(decode(&h(&["deflate, identity", " gzip "]), body).unwrap(), text);
        assert_eq!(content_codings(&h(&["identity"])), Vec::<String>::new());
        // Unknown codings pass the bytes through.
        assert_eq!(decode(&h(&["x-unknown"]), b"raw".to_vec()).unwrap(), b"raw");
    }

    /// A body that arrives one byte per read.
    struct Bytewise(io::Cursor<Vec<u8>>);

    impl Read for Bytewise {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = buf.len().min(1);
            self.0.read(&mut buf[..n])
        }
    }

    const SKIPPABLE: [u8; 8] = [0x50, 0x2a, 0x4d, 0x18, 0, 0, 0, 0];

    #[test]
    fn members_are_decoded_however_the_input_is_split() {
        let text = b"members in small reads ".repeat(40);
        let gz: Vec<u8> = text.chunks(100).flat_map(|part| [gzip(part), gzip(b"")].concat()).collect();
        let zs: Vec<u8> = text.chunks(100).flat_map(|part| [&SKIPPABLE[..], &zstd(part)].concat()).collect();
        for (coding, body) in [("gzip", gz), ("zstd", zs), ("deflate", zlib(&text))] {
            let mut r = decode_content(&h(&[coding]), Box::new(Bytewise(io::Cursor::new(body)))).unwrap();
            let mut out = Vec::new();
            r.read_to_end(&mut out).unwrap();
            assert_eq!(out, text, "{coding}");
        }
    }

    #[test]
    fn empty_members_in_a_row_are_limited() {
        for (coding, empty, full) in [("gzip", gzip(b""), gzip(b"text")), ("zstd", SKIPPABLE.to_vec(), zstd(b"text"))] {
            let allowed = [empty.repeat(MAX_EMPTY_MEMBERS), full.clone()].concat();
            // Output starts the count again.
            assert_eq!(decode(&h(&[coding]), allowed.repeat(2)).unwrap(), b"texttext", "{coding}");
            let refused = [empty.repeat(MAX_EMPTY_MEMBERS + 1), full].concat();
            assert_eq!(decode(&h(&[coding]), refused).unwrap_err().kind(), io::ErrorKind::InvalidData, "{coding}");
        }
    }

    /// A zstd frame of one raw block with `text`, after the header fields.
    fn raw_zstd(fields: &[u8], text: &[u8]) -> Vec<u8> {
        let block = ((text.len() as u32) << 3 | 1).to_le_bytes();
        [&ZSTD_MAGIC, fields, &block[..3], text].concat()
    }

    #[test]
    fn zstd_windows_are_at_most_8_mib() {
        // Window descriptor: exponent from 1 KiB, then eighths.
        for window in [0x00, 0x60, 0x67, 0x68] {
            assert_eq!(decode(&h(&["zstd"]), raw_zstd(&[0x00, window], b"text")).unwrap(), b"text", "{window:#x}");
        }
        for window in [0x69, 0x70, 0xf0, 0xff] {
            let frame = raw_zstd(&[0x00, window], b"text");
            assert_eq!(decode(&h(&["zstd"]), frame.clone()).unwrap_err().kind(), io::ErrorKind::InvalidData, "{window:#x}");
            // Every frame of a body is held to it.
            assert!(decode(&h(&["zstd"]), [zstd(b"first"), frame].concat()).is_err(), "{window:#x}");
        }
        // A single segment needs its content size, in 1, 2, 4 or 8 bytes.
        for fields in [vec![0x20, 4], vec![0xa0, 4, 0, 0, 0], vec![0xa0, 0, 0, 0x80, 0], vec![0xe0, 4, 0, 0, 0, 0, 0, 0, 0]] {
            assert_eq!(decode(&h(&["zstd"]), raw_zstd(&fields, b"text")).unwrap(), b"text", "{fields:?}");
        }
        assert_eq!(decode(&h(&["zstd"]), raw_zstd(&[0x60, 44, 0], &[b'a'; 300])).unwrap(), [b'a'; 300]);
        for fields in [vec![0xa0, 1, 0, 0x80, 0], vec![0xe0, 0, 0, 0, 0, 1, 0, 0, 0]] {
            assert!(decode(&h(&["zstd"]), raw_zstd(&fields, b"text")).is_err(), "{fields:?}");
        }
    }

    #[test]
    fn brotli_streams_have_a_standard_window() {
        // BR_HELLO again, its window in the six bits after the large window mark.
        for window in [24u64, 30] {
            let bits = 0x11 | window << 8 | 5 << 17 | 1 << 33;
            let body = [&bits.to_le_bytes()[..5], &BR_HELLO[3..]].concat();
            assert_eq!(decode(&h(&["br"]), body).unwrap_err().kind(), io::ErrorKind::InvalidData, "{window}");
        }
    }

    #[test]
    fn input_without_output_is_limited() {
        // Deflate blocks that store nothing, then the last one with text.
        let body = |empty: u64| [[0, 0, 0, 0xff, 0xff].repeat(empty as usize / 5 + 1), vec![1, 4, 0, 0xfb, 0xff], b"text".to_vec()].concat();
        assert_eq!(decode(&h(&["deflate"]), body(MAX_SILENT_INPUT / 2)).unwrap(), b"text");
        assert_eq!(decode(&h(&["deflate"]), body(MAX_SILENT_INPUT)).unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(decode(&h(&["deflate, gzip"]), gzip(&body(MAX_SILENT_INPUT / 2))).unwrap(), b"text");
    }

    #[test]
    fn a_response_carries_at_most_five_codings() {
        let layered = |n: usize| (0..n).fold(b"layers".to_vec(), |body, _| gzip(&body));
        assert_eq!(decode(&h(&["gzip, gzip", "identity", "gzip, gzip, gzip"]), layered(5)).unwrap(), b"layers");
        for refused in [h(&["gzip, gzip, gzip, gzip, gzip, gzip"]), h(&["gzip"; 6])] {
            assert_eq!(decode(&refused, layered(6)).unwrap_err().kind(), io::ErrorKind::InvalidData);
        }
    }
}
