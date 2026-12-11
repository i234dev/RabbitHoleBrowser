//! Binary codec used on the IPC channel between the browser and renderer
//! processes: little-endian integers, length-prefixed strings and byte
//! vectors, tagged enums. No serde: the engine types do not derive it, and a
//! codec written here keeps decoding of hostile input easy to audit.
//!
//! Rules for every `Decode` impl:
//! - never panic, whatever the input (truncated, random, huge lengths);
//! - check each length against [`Reader::remaining`] and a cap before
//!   allocating;
//! - reject unknown enum tags with [`WireError::Tag`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Duration;

/// Largest string, byte vector or sequence accepted (elements, not bytes).
pub const MAX_LEN: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireError {
    /// The input ended early.
    Eof,
    /// A length above [`MAX_LEN`] or above what is left.
    Length(u64),
    /// Unknown enum tag (type name, tag).
    Tag(&'static str, u32),
    /// Invalid UTF-8 or another invalid value (what).
    Invalid(&'static str),
}

impl std::fmt::Display for WireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WireError::Eof => f.write_str("truncated message"),
            WireError::Length(n) => write!(f, "bad length {n}"),
            WireError::Tag(t, n) => write!(f, "unknown {t} tag {n}"),
            WireError::Invalid(what) => write!(f, "invalid {what}"),
        }
    }
}

/// Output buffer.
#[derive(Default)]
pub struct Writer {
    pub buf: Vec<u8>,
}

impl Writer {
    pub fn new() -> Writer { Writer::default() }
    pub fn bytes(&mut self, b: &[u8]) { self.buf.extend_from_slice(b); }
    pub fn u8(&mut self, v: u8) { self.buf.push(v); }
    pub fn u32(&mut self, v: u32) { self.bytes(&v.to_le_bytes()); }
    pub fn u64(&mut self, v: u64) { self.bytes(&v.to_le_bytes()); }
    /// A length or count.
    pub fn len(&mut self, n: usize) { self.u64(n as u64); }
    /// An enum tag.
    pub fn tag(&mut self, t: u32) { self.u32(t); }
    /// A byte vector in one copy (use instead of `Vec<u8>::encode` for bulk data).
    pub fn byte_vec(&mut self, b: &[u8]) { self.len(b.len()); self.bytes(b); }
    /// A `u32` vector in one pass (pixels).
    pub fn u32_vec(&mut self, v: &[u32]) {
        self.len(v.len());
        self.buf.reserve(v.len() * 4);
        for x in v { self.buf.extend_from_slice(&x.to_le_bytes()); }
    }
}

/// Input cursor over one received message.
pub struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Reader<'a> { Reader { data, pos: 0 } }
    pub fn remaining(&self) -> usize { self.data.len() - self.pos }
    pub fn is_empty(&self) -> bool { self.remaining() == 0 }
    pub fn take(&mut self, n: usize) -> Result<&'a [u8], WireError> {
        if n > self.remaining() { return Err(WireError::Eof); }
        let s = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }
    pub fn u8(&mut self) -> Result<u8, WireError> { Ok(self.take(1)?[0]) }
    pub fn u32(&mut self) -> Result<u32, WireError> { Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap())) }
    pub fn u64(&mut self) -> Result<u64, WireError> { Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap())) }
    pub fn tag(&mut self) -> Result<u32, WireError> { self.u32() }
    /// Counterpart of [`Writer::byte_vec`].
    pub fn byte_vec(&mut self) -> Result<Vec<u8>, WireError> {
        let n = self.len(1)?;
        Ok(self.take(n)?.to_vec())
    }
    /// Counterpart of [`Writer::u32_vec`].
    pub fn u32_vec(&mut self) -> Result<Vec<u32>, WireError> {
        let n = self.len(4)?;
        let raw = self.take(n * 4)?;
        Ok(raw.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect())
    }
    /// A length or count of elements that take at least `min_size` bytes
    /// each (0 for zero-sized elements): checked against [`MAX_LEN`] and
    /// against the bytes left, so a hostile length cannot make us allocate.
    pub fn len(&mut self, min_size: usize) -> Result<usize, WireError> {
        let n = self.u64()?;
        if n > MAX_LEN as u64 || (min_size > 0 && n.saturating_mul(min_size as u64) > self.remaining() as u64) {
            return Err(WireError::Length(n));
        }
        Ok(n as usize)
    }
}

pub trait Encode {
    fn encode(&self, w: &mut Writer);
}

pub trait Decode: Sized {
    fn decode(r: &mut Reader) -> Result<Self, WireError>;
}

/// Encode a value into a fresh buffer.
pub fn to_bytes<T: Encode + ?Sized>(v: &T) -> Vec<u8> {
    let mut w = Writer::new();
    v.encode(&mut w);
    w.buf
}

/// Decode a whole buffer (trailing bytes are an error).
pub fn from_bytes<T: Decode>(data: &[u8]) -> Result<T, WireError> {
    let mut r = Reader::new(data);
    let v = T::decode(&mut r)?;
    if !r.is_empty() { return Err(WireError::Invalid("trailing bytes")); }
    Ok(v)
}

macro_rules! int {
    ($($t:ty),*) => {$(
        impl Encode for $t { fn encode(&self, w: &mut Writer) { w.bytes(&self.to_le_bytes()); } }
        impl Decode for $t {
            fn decode(r: &mut Reader) -> Result<Self, WireError> {
                Ok(<$t>::from_le_bytes(r.take(std::mem::size_of::<$t>())?.try_into().unwrap()))
            }
        }
    )*};
}
int!(u8, u16, u32, u64, i8, i16, i32, i64, f32, f64);

impl Encode for usize { fn encode(&self, w: &mut Writer) { w.u64(*self as u64); } }
impl Decode for usize {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        usize::try_from(r.u64()?).map_err(|_| WireError::Invalid("usize"))
    }
}
impl Encode for isize { fn encode(&self, w: &mut Writer) { (*self as i64).encode(w); } }
impl Decode for isize {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        isize::try_from(i64::decode(r)?).map_err(|_| WireError::Invalid("isize"))
    }
}

impl Encode for bool { fn encode(&self, w: &mut Writer) { w.u8(*self as u8); } }
impl Decode for bool {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        match r.u8()? { 0 => Ok(false), 1 => Ok(true), _ => Err(WireError::Invalid("bool")) }
    }
}

impl Encode for str {
    fn encode(&self, w: &mut Writer) { w.len(self.len()); w.bytes(self.as_bytes()); }
}
impl Encode for String { fn encode(&self, w: &mut Writer) { self.as_str().encode(w); } }
impl Decode for String {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        let n = r.len(1)?;
        String::from_utf8(r.take(n)?.to_vec()).map_err(|_| WireError::Invalid("utf-8"))
    }
}

impl Encode for PathBuf {
    /// Paths cross as UTF-8 (lossy): only paths the browser chose cross.
    fn encode(&self, w: &mut Writer) { self.to_string_lossy().encode(w); }
}
impl Decode for PathBuf { fn decode(r: &mut Reader) -> Result<Self, WireError> { Ok(PathBuf::from(String::decode(r)?)) } }

impl Encode for Duration {
    fn encode(&self, w: &mut Writer) { w.u64(self.as_secs()); w.u32(self.subsec_nanos()); }
}
impl Decode for Duration {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        let (s, n) = (r.u64()?, r.u32()?);
        if n >= 1_000_000_000 { return Err(WireError::Invalid("duration")); }
        Ok(Duration::new(s, n))
    }
}

impl<T: Encode> Encode for Option<T> {
    fn encode(&self, w: &mut Writer) {
        match self { None => w.u8(0), Some(v) => { w.u8(1); v.encode(w); } }
    }
}
impl<T: Decode> Decode for Option<T> {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        match r.u8()? { 0 => Ok(None), 1 => Ok(Some(T::decode(r)?)), _ => Err(WireError::Invalid("option")) }
    }
}

impl<T: Encode> Encode for [T] {
    fn encode(&self, w: &mut Writer) { w.len(self.len()); for v in self { v.encode(w); } }
}
impl<T: Encode> Encode for Vec<T> { fn encode(&self, w: &mut Writer) { self.as_slice().encode(w); } }
impl<T: Decode> Decode for Vec<T> {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        // Every element takes at least one byte, except zero-sized ones,
        // which no message carries.
        let n = r.len(1)?;
        let mut v = Vec::with_capacity(n.min(4096));
        for _ in 0..n { v.push(T::decode(r)?); }
        Ok(v)
    }
}

impl<T: Encode> Encode for BTreeSet<T> {
    fn encode(&self, w: &mut Writer) { w.len(self.len()); for v in self { v.encode(w); } }
}
impl<T: Decode + Ord> Decode for BTreeSet<T> {
    fn decode(r: &mut Reader) -> Result<Self, WireError> { Ok(Vec::<T>::decode(r)?.into_iter().collect()) }
}
impl<K: Encode, V: Encode> Encode for BTreeMap<K, V> {
    fn encode(&self, w: &mut Writer) { w.len(self.len()); for (k, v) in self { k.encode(w); v.encode(w); } }
}
impl<K: Decode + Ord, V: Decode> Decode for BTreeMap<K, V> {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        let n = r.len(1)?;
        let mut m = BTreeMap::new();
        for _ in 0..n { let k = K::decode(r)?; m.insert(k, V::decode(r)?); }
        Ok(m)
    }
}

macro_rules! tuple {
    ($($n:tt $t:ident),*) => {
        impl<$($t: Encode),*> Encode for ($($t,)*) { fn encode(&self, w: &mut Writer) { $(self.$n.encode(w);)* } }
        impl<$($t: Decode),*> Decode for ($($t,)*) { fn decode(r: &mut Reader) -> Result<Self, WireError> { Ok(($($t::decode(r)?,)*)) } }
    };
}
tuple!(0 A, 1 B);
tuple!(0 A, 1 B, 2 C);
tuple!(0 A, 1 B, 2 C, 3 D);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primitives_round_trip() {
        let v: (u64, String, Option<Vec<(bool, f32)>>) = (7, "héllo".into(), Some(vec![(true, 1.5), (false, -0.0)]));
        let back: (u64, String, Option<Vec<(bool, f32)>>) = from_bytes(&to_bytes(&v)).unwrap();
        assert_eq!(back, v);
    }

    #[test]
    fn hostile_lengths_are_rejected_without_allocating() {
        let mut w = Writer::new();
        w.u64(u64::MAX);
        assert!(matches!(from_bytes::<String>(&w.buf), Err(WireError::Length(_))));
        assert!(matches!(from_bytes::<Vec<u64>>(&w.buf), Err(WireError::Length(_))));
        let mut w = Writer::new();
        w.u64(1000);
        w.bytes(&[0; 10]);
        assert!(from_bytes::<Vec<u8>>(&w.buf).is_err());
    }

    #[test]
    fn truncated_input_is_an_error() {
        let bytes = to_bytes(&(1u32, String::from("abc")));
        for n in 0..bytes.len() {
            assert!(from_bytes::<(u32, String)>(&bytes[..n]).is_err());
        }
    }
}
