//! Compression Streams: incremental compression and decompression for
//! `CompressionStream` / `DecompressionStream` (deflate, deflate-raw, gzip,
//! brotli). Each stream owns a native codec; chunks are processed as they
//! are written, so output is available before the stream is closed.

use crate::host::{arg, object_from};
use rabbithole_js::{JsResult, Realm, Value};
use std::cell::RefCell;
use std::io::Write;

const GZIP: u8 = 0;
const DEFLATE: u8 = 1;
const DEFLATE_RAW: u8 = 2;
const BROTLI: u8 = 3;

enum Codec {
    Gzip(flate2::write::GzEncoder<Vec<u8>>),
    Zlib(flate2::write::ZlibEncoder<Vec<u8>>),
    Raw(flate2::write::DeflateEncoder<Vec<u8>>),
    Brotli(BrotliStoredEncoder),
    Inflate(Inflater),
    Unbrotli(Box<brotli_decompressor::DecompressorWriter<Vec<u8>>>, bool),
}

/// `__rhNative.codecNew(format, compress)`: a codec handle.
pub(crate) fn codec_new(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let format = match realm.to_rust_string(arg(args, 0))?.as_str() {
        "gzip" => GZIP,
        "deflate" => DEFLATE,
        "deflate-raw" => DEFLATE_RAW,
        "brotli" => BROTLI,
        f => return Err(realm.throw_type_error(&format!("Unsupported compression format: '{f}'"))),
    };
    let level = flate2::Compression::default();
    let codec = if realm.to_boolean(&arg(args, 1)) {
        match format {
            GZIP => Codec::Gzip(flate2::write::GzEncoder::new(Vec::new(), level)),
            DEFLATE => Codec::Zlib(flate2::write::ZlibEncoder::new(Vec::new(), level)),
            DEFLATE_RAW => Codec::Raw(flate2::write::DeflateEncoder::new(Vec::new(), level)),
            _ => Codec::Brotli(BrotliStoredEncoder::default()),
        }
    } else if format == BROTLI {
        Codec::Unbrotli(Box::new(brotli_decompressor::DecompressorWriter::new(Vec::new(), 4096)), false)
    } else {
        Codec::Inflate(Inflater::new(format))
    };
    let o = realm.new_object();
    realm.set_host_data(o, Box::new(RefCell::new(codec)), rabbithole_js::Holds::Nothing);
    Ok(Value::Object(o))
}

fn codec_of(realm: &mut Realm, v: &Value) -> JsResult<rabbithole_js::ObjectId> {
    match v.as_object() {
        Some(o) if realm.host_data::<RefCell<Codec>>(o).is_some() => Ok(o),
        _ => Err(realm.throw_type_error("codec expected")),
    }
}

/// `__rhNative.codecPush(codec, bytes)` and `codecFinish(codec)`:
/// `{ output: ArrayBuffer, error: string | null }`. Output produced before
/// an error is returned with it.
pub(crate) fn codec_push(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let o = codec_of(realm, &arg(args, 0))?;
    let (data, _) = crate::fetch::body_bytes_from_value(realm, &arg(args, 1))?;
    let (out, err) = {
        let cell = realm.host_data::<RefCell<Codec>>(o).expect("codec");
        let mut codec = cell.borrow_mut();
        codec.push(&data)
    };
    result(realm, out, err)
}

pub(crate) fn codec_finish(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let o = codec_of(realm, &arg(args, 0))?;
    let (out, err) = {
        let cell = realm.host_data::<RefCell<Codec>>(o).expect("codec");
        let mut codec = cell.borrow_mut();
        codec.finish()
    };
    result(realm, out, err)
}

fn result(realm: &mut Realm, out: Vec<u8>, err: Option<String>) -> JsResult<Value> {
    let output = crate::fetch::make_array_buffer(realm, out);
    let error = err.map(|e| Value::str(&e)).unwrap_or(Value::Null);
    Ok(object_from(realm, vec![("output", output), ("error", error)]))
}

impl Codec {
    fn push(&mut self, data: &[u8]) -> (Vec<u8>, Option<String>) {
        fn take<W: Write>(e: &mut W, inner: impl FnOnce(&mut W) -> &mut Vec<u8>, data: &[u8]) -> (Vec<u8>, Option<String>) {
            let err = e.write_all(data).err().map(|e| format!("Failed to compress data: {e}"));
            (std::mem::take(inner(e)), err)
        }
        match self {
            Codec::Gzip(e) => take(e, |e| e.get_mut(), data),
            Codec::Zlib(e) => take(e, |e| e.get_mut(), data),
            Codec::Raw(e) => take(e, |e| e.get_mut(), data),
            Codec::Brotli(e) => (e.push(data), None),
            Codec::Inflate(d) => d.push(data),
            Codec::Unbrotli(d, ended) => {
                let mut rest = data;
                let mut err = None;
                while !rest.is_empty() {
                    if *ended {
                        err = Some("Junk found after the end of the compressed data.".to_string());
                        break;
                    }
                    match d.write(rest) {
                        Ok(n) => {
                            // The writer stops at the end of the stream.
                            if n < rest.len() {
                                *ended = true;
                            }
                            rest = &rest[n..];
                        }
                        Err(_) => {
                            err = Some("The compressed data is invalid.".to_string());
                            break;
                        }
                    }
                }
                (std::mem::take(d.get_mut()), err)
            }
        }
    }

    fn finish(&mut self) -> (Vec<u8>, Option<String>) {
        fn fin<W>(e: &mut W, try_finish: impl FnOnce(&mut W) -> std::io::Result<()>, inner: impl FnOnce(&mut W) -> &mut Vec<u8>) -> (Vec<u8>, Option<String>) {
            let err = try_finish(e).err().map(|e| format!("Failed to compress data: {e}"));
            (std::mem::take(inner(e)), err)
        }
        match self {
            Codec::Gzip(e) => fin(e, |e| e.try_finish(), |e| e.get_mut()),
            Codec::Zlib(e) => fin(e, |e| e.try_finish(), |e| e.get_mut()),
            Codec::Raw(e) => fin(e, |e| e.try_finish(), |e| e.get_mut()),
            Codec::Brotli(e) => (e.finish(), None),
            Codec::Inflate(d) => d.finish(),
            Codec::Unbrotli(d, ended) => {
                let err = if *ended { None } else { d.close().err().map(|_| "The compressed data is truncated.".to_string()) };
                (std::mem::take(d.get_mut()), err)
            }
        }
    }
}

// ------------------------------------------------------------ inflation

#[derive(PartialEq)]
enum GzipPhase {
    Header,
    Body,
    Trailer,
    Done,
}

/// Incremental DEFLATE decoder for zlib, raw DEFLATE and (single member)
/// gzip data, which detects the end of the stream, truncation and junk
/// after the end.
struct Inflater {
    d: flate2::Decompress,
    gzip: bool,
    phase: GzipPhase,
    pending: Vec<u8>,
    crc: flate2::Crc,
}

impl Inflater {
    fn new(format: u8) -> Inflater {
        Inflater {
            d: flate2::Decompress::new(format == DEFLATE),
            gzip: format == GZIP,
            phase: if format == GZIP { GzipPhase::Header } else { GzipPhase::Body },
            pending: Vec::new(),
            crc: flate2::Crc::new(),
        }
    }

    fn push(&mut self, data: &[u8]) -> (Vec<u8>, Option<String>) {
        let mut out = Vec::new();
        let err = self.run(data, &mut out).err();
        (out, err)
    }

    fn run(&mut self, data: &[u8], out: &mut Vec<u8>) -> Result<(), String> {
        let mut input = data;
        loop {
            match self.phase {
                GzipPhase::Header => {
                    self.pending.extend_from_slice(input);
                    input = &[];
                    match gzip_header_len(&self.pending)? {
                        Some(n) => {
                            let rest = self.pending.split_off(n);
                            self.pending.clear();
                            self.phase = GzipPhase::Body;
                            return self.run(&rest, out);
                        }
                        None => return Ok(()),
                    }
                }
                GzipPhase::Body => {
                    let start = out.len();
                    let (consumed, ended) = self.inflate(input, out)?;
                    if self.gzip {
                        self.crc.update(&out[start..]);
                    }
                    input = &input[consumed..];
                    if !ended {
                        return Ok(());
                    }
                    self.phase = if self.gzip { GzipPhase::Trailer } else { GzipPhase::Done };
                }
                GzipPhase::Trailer => {
                    let need = 8 - self.pending.len();
                    let n = need.min(input.len());
                    self.pending.extend_from_slice(&input[..n]);
                    input = &input[n..];
                    if self.pending.len() < 8 {
                        return Ok(());
                    }
                    let t = &self.pending;
                    let crc = u32::from_le_bytes([t[0], t[1], t[2], t[3]]);
                    let size = u32::from_le_bytes([t[4], t[5], t[6], t[7]]);
                    if crc != self.crc.sum() || size != self.crc.amount() {
                        return Err("The gzip data failed its integrity check.".to_string());
                    }
                    self.phase = GzipPhase::Done;
                }
                GzipPhase::Done => {
                    if input.is_empty() {
                        return Ok(());
                    }
                    return Err("Junk found after the end of the compressed data.".to_string());
                }
            }
        }
    }

    /// Inflate `input` into `out`: (bytes consumed, end of stream reached).
    fn inflate(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<(usize, bool), String> {
        let start_in = self.d.total_in();
        loop {
            let consumed = (self.d.total_in() - start_in) as usize;
            if out.capacity() - out.len() < 16 * 1024 {
                out.reserve(64 * 1024);
            }
            let before = (self.d.total_in(), out.len());
            let status = self.d.decompress_vec(&input[consumed..], out, flate2::FlushDecompress::None)
                .map_err(|e| format!("The compressed data is invalid: {e}"))?;
            let consumed = (self.d.total_in() - start_in) as usize;
            match status {
                flate2::Status::StreamEnd => return Ok((consumed, true)),
                _ if consumed == input.len() && out.len() < out.capacity() => return Ok((consumed, false)),
                _ if (self.d.total_in(), out.len()) == before => return Ok((consumed, false)),
                _ => {}
            }
        }
    }

    fn finish(&mut self) -> (Vec<u8>, Option<String>) {
        if self.phase == GzipPhase::Done {
            (Vec::new(), None)
        } else {
            (Vec::new(), Some("The compressed data is truncated.".to_string()))
        }
    }
}

/// The length of a complete gzip member header at the start of `b`, or
/// `None` when more bytes are needed.
fn gzip_header_len(b: &[u8]) -> Result<Option<usize>, String> {
    if b.len() >= 2 && (b[0] != 0x1f || b[1] != 0x8b) {
        return Err("The data is not in gzip format.".to_string());
    }
    if b.len() >= 3 && b[2] != 8 {
        return Err("Unsupported gzip compression method.".to_string());
    }
    if b.len() < 10 {
        return Ok(None);
    }
    let flags = b[3];
    let mut i = 10;
    if flags & 4 != 0 {
        if b.len() < i + 2 {
            return Ok(None);
        }
        i += 2 + u16::from_le_bytes([b[i], b[i + 1]]) as usize;
    }
    for bit in [8u8, 16] {
        if flags & bit != 0 {
            match b.get(i..).and_then(|s| s.iter().position(|&c| c == 0)) {
                Some(p) => i += p + 1,
                None => return Ok(None),
            }
        }
    }
    if flags & 2 != 0 {
        i += 2;
    }
    Ok((b.len() >= i).then_some(i))
}

// ------------------------------------------------------- brotli (stored)

/// A Brotli encoder that emits uncompressed meta-blocks (RFC 7932 §9.2):
/// valid Brotli streams without an entropy coder.
#[derive(Default)]
struct BrotliStoredEncoder {
    started: bool,
}

/// Brotli bit writer (least significant bit first).
struct Bits {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl Bits {
    fn new() -> Bits {
        Bits { out: Vec::new(), acc: 0, n: 0 }
    }
    fn put(&mut self, value: u64, bits: u32) {
        self.acc |= value << self.n;
        self.n += bits;
        while self.n >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.n -= 8;
        }
    }
    fn align(&mut self) {
        if self.n > 0 {
            self.out.push(self.acc as u8);
            self.acc = 0;
            self.n = 0;
        }
    }
}

impl BrotliStoredEncoder {
    fn header(&mut self, w: &mut Bits) {
        if !self.started {
            // WBITS = 16 (a single 0 bit).
            w.put(0, 1);
            self.started = true;
        }
    }

    fn push(&mut self, data: &[u8]) -> Vec<u8> {
        let mut w = Bits::new();
        self.header(&mut w);
        for block in data.chunks(1 << 24) {
            // ISLAST = 0, MNIBBLES, MLEN - 1, ISUNCOMPRESSED = 1, padding.
            let len = block.len() as u64 - 1;
            let nibbles = if len < 1 << 16 { 4 } else if len < 1 << 20 { 5 } else { 6 };
            w.put(0, 1);
            w.put(nibbles - 4, 2);
            w.put(len, nibbles as u32 * 4);
            w.put(1, 1);
            w.align();
            w.out.extend_from_slice(block);
        }
        // Bits pending before the next meta-block stay in the writer
        // only within this call: every block ends byte-aligned, and the
        // header bit is completed by the next block or the last one.
        if w.n > 0 && data.is_empty() {
            // Only the stream header was written: keep it for later.
            self.started = false;
            return Vec::new();
        }
        w.out
    }

    fn finish(&mut self) -> Vec<u8> {
        let mut w = Bits::new();
        self.header(&mut w);
        // ISLAST = 1, ISLASTEMPTY = 1.
        w.put(1, 1);
        w.put(1, 1);
        w.align();
        w.out
    }
}
