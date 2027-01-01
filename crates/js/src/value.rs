//! Core value types: UTF-16 strings, symbols, object ids and `Value`.

use std::cell::Cell;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

/// An immutable JavaScript string stored as UTF-16 code units.
///
/// Concatenation of long strings builds a rope (no copying); the flat
/// representation is produced lazily the first time the code units are
/// needed and then cached, so `s += "x"` loops stay linear.
///
/// The handle is one word: the string tag of [`Value`] over the pointer of
/// an `Rc<StrInner>`, so a string `Value` and a `JsStr` share their bits.
/// Short strings keep their code units in that same allocation.
#[repr(transparent)]
pub struct JsStr(std::num::NonZeroU64);

/// The shared allocation of a string: its contents and a lazily computed
/// hash (property names are hashed on every dictionary / shape lookup).
pub(crate) struct StrBox {
    hash: Cell<u32>,
    /// The thread's shared instance of its text (see [`JsStr::intern`]):
    /// two interned strings are equal only if they are the same instance.
    interned: Cell<bool>,
    s: StrInner,
}

/// What [`JsStr::census_info`] reports.
pub(crate) struct StrCensus<'a> {
    pub bytes: usize,
    pub kind: u8,
    pub interned: bool,
    pub len: usize,
    pub parts: Option<(&'a JsStr, &'a JsStr)>,
}

/// Interner entries and approximate table bytes (strings themselves are
/// counted where they are reachable from).
pub(crate) fn intern_table_stats() -> (usize, usize) {
    INTERNED.with(|m| {
        let m = m.borrow();
        (m.len(), m.capacity() * (std::mem::size_of::<(Box<str>, JsStr)>() + 1) + m.keys().map(|k| k.len()).sum::<usize>())
    })
}

/// Longest string whose code units live in the string's own allocation
/// (they fit in the space a rope needs anyway).
const INLINE_UNITS: usize = 20;

pub(crate) enum StrInner {
    Flat(Box<[u16]>),
    /// A short string: no separate allocation for the units.
    Inline { len: u8, units: [u16; INLINE_UNITS] },
    /// A concatenation, flattened on first read of its units; the parts
    /// are released then (`None` afterwards), so a string built by many
    /// `+=` does not keep every intermediate piece alive once used.
    Rope { parts: std::cell::UnsafeCell<Option<(JsStr, JsStr)>>, len: usize, flat: std::cell::OnceCell<Box<[u16]>> },
}

impl Clone for JsStr {
    #[inline(always)]
    fn clone(&self) -> JsStr {
        // SAFETY: the handle holds a strong reference.
        unsafe { Rc::increment_strong_count(self.ptr()) };
        JsStr(self.0)
    }
}

impl Drop for JsStr {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: the handle owns a strong reference.
        unsafe { Rc::decrement_strong_count(self.ptr()) };
    }
}

impl JsStr {
    #[inline(always)]
    fn ptr(&self) -> *const StrBox {
        (self.0.get() & PAYLOAD) as *const StrBox
    }
    #[inline(always)]
    fn inner(&self) -> &StrInner {
        // SAFETY: the handle holds a strong reference.
        unsafe { &(*self.ptr()).s }
    }
    /// The handle's word (identifies the string instance).
    #[inline(always)]
    pub fn bits(&self) -> u64 {
        self.0.get()
    }
    /// Is this the thread's interned instance of its text? Two interned
    /// strings with different handles have different contents.
    #[inline(always)]
    pub fn is_interned(&self) -> bool {
        // SAFETY: the handle holds a strong reference.
        unsafe { (*self.ptr()).interned.get() }
    }
    /// Hash of the code units (FxHash-style), computed once per string.
    #[inline]
    pub fn hash32(&self) -> u32 {
        // SAFETY: the handle holds a strong reference.
        let b = unsafe { &*self.ptr() };
        let h = b.hash.get();
        if h != 0 {
            return h;
        }
        let mut x: u64 = 0xcbf2_9ce4_8422_2325;
        for &u in self.as_units() {
            x = (x.rotate_left(5) ^ u as u64).wrapping_mul(FX_SEED);
        }
        let h = ((x >> 32) as u32 ^ x as u32) | 1;
        b.hash.set(h);
        h
    }
    fn from_inner(i: StrInner) -> JsStr {
        let p = Rc::into_raw(Rc::new(StrBox { hash: Cell::new(0), interned: Cell::new(false), s: i })) as u64;
        assert!(p & TAG_MASK == 0, "pointer beyond 48 bits");
        // SAFETY: the tag is non-zero.
        JsStr(unsafe { std::num::NonZeroU64::new_unchecked(TAG_STRING | p) })
    }
    fn into_rc(self) -> Rc<StrBox> {
        let s = std::mem::ManuallyDrop::new(self);
        // SAFETY: transfers the handle's strong reference.
        unsafe { Rc::from_raw(s.ptr()) }
    }
}

// Inline units must not make strings bigger than ropes already are.
const _: () = assert!(std::mem::size_of::<StrBox>() <= 56);

impl StrInner {
    /// The flat contents `units` (inline when short).
    #[inline]
    fn from_slice(units: &[u16]) -> StrInner {
        if units.len() <= INLINE_UNITS {
            let mut a = [0u16; INLINE_UNITS];
            a[..units.len()].copy_from_slice(units);
            return StrInner::Inline { len: units.len() as u8, units: a };
        }
        StrInner::Flat(units.into())
    }
    #[inline]
    fn from_vec(units: Vec<u16>) -> StrInner {
        if units.len() <= INLINE_UNITS {
            return StrInner::from_slice(&units);
        }
        StrInner::Flat(units.into())
    }
}

impl Drop for StrInner {
    fn drop(&mut self) {
        // Unlink deep ropes iteratively to avoid recursive drops. Only
        // children that are ropes themselves need it; the placeholder left
        // behind is created here (not taken from a thread-local: strings
        // can be dropped while thread-local storage is being torn down).
        let StrInner::Rope { parts, .. } = self else { return };
        let Some((left, right)) = parts.get_mut().take() else { return };
        // SAFETY: reading the children's parts (nothing mutates them here).
        let deep = |s: &JsStr| matches!(s.inner(), StrInner::Rope { parts, .. } if unsafe { (*parts.get()).is_some() });
        if !deep(&left) && !deep(&right) {
            return;
        }
        let mut stack = vec![left, right];
        while let Some(s) = stack.pop() {
            if let Ok(mut inner) = Rc::try_unwrap(s.into_rc()) {
                if let StrInner::Rope { parts, .. } = &mut inner.s {
                    if let Some((l, r)) = parts.get_mut().take() {
                        stack.push(l);
                        stack.push(r);
                    }
                }
            }
        }
    }
}

const ROPE_MIN: usize = 48;

/// Source text ("source-escaped" form). Rust strings cannot hold lone
/// surrogates, yet JavaScript source can (`eval` of any string) and string
/// literals can (`"\uD800"`). Source text and the strings the lexer builds
/// from it encode them losslessly with an escape character: U+10FFFF (a
/// noncharacter) followed by U+10F000 + (unit - 0xD800) is the lone code
/// unit, and U+10FFFF twice is U+10FFFF itself. Every other character is
/// itself. Raw Rust source is put in this form by [`escape_source`] (a
/// no-op unless it contains U+10FFFF); [`JsStr::from_source`] decodes it.
/// Ordinary strings ([`JsStr::new`]) are never decoded, so no real
/// character is ever taken for a surrogate.
pub const SOURCE_ESC: char = '\u{10FFFF}';

/// Append lone surrogate `unit` to source-escaped text.
pub fn push_lone_surrogate(out: &mut String, unit: u16) {
    out.push(SOURCE_ESC);
    out.push(char::from_u32(0x10F000 + (unit as u32 - 0xD800)).unwrap_or('\u{fffd}'));
}

/// Raw Rust source text in source-escaped form.
pub fn escape_source(src: &str) -> std::borrow::Cow<'_, str> {
    if !src.contains(SOURCE_ESC) {
        return std::borrow::Cow::Borrowed(src);
    }
    let mut out = String::with_capacity(src.len() + 8);
    for c in src.chars() {
        out.push(c);
        if c == SOURCE_ESC {
            out.push(SOURCE_ESC);
        }
    }
    std::borrow::Cow::Owned(out)
}

impl JsStr {
    pub fn new(s: &str) -> JsStr {
        // A UTF-8 string has at most as many UTF-16 units as bytes.
        if s.len() <= INLINE_UNITS {
            let mut a = [0u16; INLINE_UNITS];
            let mut n = 0;
            for u in s.encode_utf16() {
                a[n] = u;
                n += 1;
            }
            return JsStr::from_inner(StrInner::Inline { len: n as u8, units: a });
        }
        // One allocation, exact for ASCII (no growth, no shrink).
        let mut v = Vec::with_capacity(s.len());
        if s.is_ascii() {
            v.extend(s.bytes().map(u16::from));
        } else {
            v.extend(s.encode_utf16());
        }
        JsStr::from_inner(StrInner::Flat(v.into()))
    }

    /// A string from source-escaped text (see [`SOURCE_ESC`]): string
    /// literals, template strings, names and source slices.
    pub fn from_source(s: &str) -> JsStr {
        if !s.contains(SOURCE_ESC) {
            return JsStr::new(s);
        }
        let mut v: Vec<u16> = Vec::with_capacity(s.len());
        let mut it = s.chars();
        let mut buf = [0u16; 2];
        while let Some(c) = it.next() {
            if c == SOURCE_ESC {
                match it.next() {
                    Some(n) if ('\u{10F000}'..='\u{10F7FF}').contains(&n) => {
                        v.push((n as u32 - 0x10F000 + 0xD800) as u16);
                        continue;
                    }
                    Some(SOURCE_ESC) => {}
                    Some(n) => {
                        v.extend_from_slice(c.encode_utf16(&mut buf));
                        v.extend_from_slice(n.encode_utf16(&mut buf));
                        continue;
                    }
                    None => {}
                }
            }
            v.extend_from_slice(c.encode_utf16(&mut buf));
        }
        JsStr::from_inner(StrInner::from_vec(v))
    }

    /// [`JsStr::intern`] of source-escaped text.
    pub fn intern_source(s: &str) -> JsStr {
        if s.contains(SOURCE_ESC) {
            return JsStr::from_source(s);
        }
        JsStr::intern(s)
    }

    /// The text as source for the lexer (`eval`, `Function`): lossless,
    /// in source-escaped form (see [`SOURCE_ESC`]).
    pub fn to_source_string(&self) -> String {
        let mut out = String::with_capacity(self.len());
        for r in char::decode_utf16(self.as_units().iter().copied()) {
            match r {
                Ok(SOURCE_ESC) => {
                    out.push(SOURCE_ESC);
                    out.push(SOURCE_ESC);
                }
                Ok(c) => out.push(c),
                Err(e) => push_lone_surrogate(&mut out, e.unpaired_surrogate()),
            }
        }
        out
    }
    pub fn from_units(units: Vec<u16>) -> JsStr {
        JsStr::from_inner(StrInner::from_vec(units))
    }
    pub fn from_slice(units: &[u16]) -> JsStr {
        JsStr::from_inner(StrInner::from_slice(units))
    }
    /// One-code-unit string (Latin-1 range cached).
    pub fn from_unit(u: u16) -> JsStr {
        rabbithole_tls::thread_local! {
            static UNITS: Vec<JsStr> = (0..256u16).map(|u| JsStr::from_units(vec![u])).collect();
        }
        if u < 256 {
            return UNITS.with(|t| t[u as usize].clone());
        }
        JsStr::from_units(vec![u])
    }
    /// The code unit at `i` as a string (`s[i]`, `s.charAt(i)`).
    pub fn char_at(&self, i: usize) -> JsStr {
        JsStr::from_unit(self.as_units()[i])
    }
    /// Decimal string of an array index (small ones are cached).
    pub fn from_index(i: u32) -> JsStr {
        /// Slots of the direct-mapped cache of larger indices: bounded
        /// memory (a cache of every index below 65536 held ~5 MB of
        /// strings forever once a script had converted them all).
        const LARGE_SLOTS: usize = 4096;
        rabbithole_tls::thread_local! {
            static SMALL: Vec<JsStr> = (0..1024u32).map(|i| JsStr::new(&i.to_string())).collect();
            static LARGE: std::cell::RefCell<Vec<(u32, Option<JsStr>)>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        if i < 1024 {
            return SMALL.with(|t| t[i as usize].clone());
        }
        LARGE.with(|t| {
            let mut t = t.borrow_mut();
            if t.is_empty() {
                t.resize(LARGE_SLOTS, (0, None));
            }
            let e = &mut t[i as usize % LARGE_SLOTS];
            match &e.1 {
                Some(s) if e.0 == i => s.clone(),
                _ => {
                    let s = JsStr::from_units(Self::index_units(i));
                    *e = (i, Some(s.clone()));
                    s
                }
            }
        })
    }
    fn index_units(mut i: u32) -> Vec<u16> {
        let mut buf = [0u16; 10];
        let mut n = 0;
        loop {
            buf[9 - n] = b'0' as u16 + (i % 10) as u16;
            n += 1;
            i /= 10;
            if i == 0 {
                break;
            }
        }
        buf[10 - n..].to_vec()
    }
    pub fn empty() -> JsStr {
        rabbithole_tls::thread_local! {
            static EMPTY: JsStr = JsStr::from_inner(StrInner::from_slice(&[]));
        }
        EMPTY.with(|e| e.clone())
    }
    /// The code units (flattening a rope on first use).
    pub fn as_units(&self) -> &[u16] {
        match self.inner() {
            StrInner::Flat(b) => b,
            StrInner::Inline { len, units } => &units[..*len as usize],
            StrInner::Rope { flat, parts, .. } => {
                if let Some(f) = flat.get() {
                    return f;
                }
                let f = self.flatten();
                let _ = flat.set(f);
                // SAFETY: no reference into the parts outlives `flatten`
                // (readers of a rope with `flat` set never look at them).
                let old = unsafe { (*parts.get()).take() };
                drop(StrInner::Rope { parts: std::cell::UnsafeCell::new(old), len: 0, flat: std::cell::OnceCell::new() });
                flat.get().map(|b| &**b).unwrap_or(&[])
            }
        }
    }
    fn flatten(&self) -> Box<[u16]> {
        let mut out: Vec<u16> = Vec::with_capacity(self.len());
        // Iterative in-order traversal (ropes can be very deep).
        let mut stack: Vec<&JsStr> = vec![self];
        while let Some(s) = stack.pop() {
            match s.inner() {
                StrInner::Flat(b) => out.extend_from_slice(b),
                StrInner::Inline { len, units } => out.extend_from_slice(&units[..*len as usize]),
                StrInner::Rope { parts, flat, .. } => {
                    if let Some(f) = flat.get() {
                        out.extend_from_slice(f);
                    // SAFETY: parts are only taken after `flat` is set.
                    } else if let Some((left, right)) = unsafe { &*parts.get() } {
                        stack.push(right);
                        stack.push(left);
                    }
                }
            }
        }
        out.into()
    }
    pub fn len(&self) -> usize {
        match self.inner() {
            StrInner::Flat(b) => b.len(),
            StrInner::Inline { len, .. } => *len as usize,
            StrInner::Rope { len, .. } => *len,
        }
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Memory census support: what this string's allocation costs.
    /// `bytes` is the shared `Rc<StrBox>` allocation (counts + header) plus
    /// the separately allocated code units (flat, or a flattened rope's
    /// cache); `kind`: 0 flat, 1 inline, 2 rope not flattened, 3 flattened
    /// rope. `parts` are the pieces an unflattened rope still holds.
    pub(crate) fn census_info(&self) -> StrCensus<'_> {
        let base = 2 * std::mem::size_of::<usize>() + std::mem::size_of::<StrBox>();
        // SAFETY: the handle holds a strong reference.
        let b = unsafe { &*self.ptr() };
        let (kind, extra, parts) = match &b.s {
            StrInner::Flat(u) => (0u8, u.len() * 2, None),
            StrInner::Inline { .. } => (1, 0, None),
            StrInner::Rope { parts, flat, .. } => {
                // SAFETY: read-only peek; nothing mutates the parts during a census.
                let p = unsafe { (*parts.get()).as_ref().map(|(a, b)| (a, b)) };
                match flat.get() {
                    Some(f) => (3, f.len() * 2, p),
                    None => (2, 0, p),
                }
            }
        };
        StrCensus { bytes: base + extra, kind, interned: b.interned.get(), len: self.len(), parts }
    }

    /// Units of a string whose units are available without flattening.
    pub(crate) fn census_units(&self) -> Option<&[u16]> {
        match self.inner() {
            StrInner::Flat(b) => Some(b),
            StrInner::Inline { len, units } => Some(&units[..*len as usize]),
            StrInner::Rope { flat, .. } => flat.get().map(|b| &**b),
        }
    }

    /// Lossy conversion (lone surrogates become U+FFFD).
    pub fn to_rust_string(&self) -> String {
        let units = self.as_units();
        if units.iter().all(|&unit| unit <= 0x7f) {
            let bytes = units.iter().map(|&unit| unit as u8).collect();
            // SAFETY: every byte was checked to be ASCII.
            unsafe { String::from_utf8_unchecked(bytes) }
        } else {
            String::from_utf16_lossy(units)
        }
    }
    pub fn concat(&self, other: &JsStr) -> JsStr {
        if other.is_empty() {
            return self.clone();
        }
        if self.is_empty() {
            return other.clone();
        }
        let len = self.len() + other.len();
        if len <= INLINE_UNITS {
            let (a, b) = (self.as_units(), other.as_units());
            let mut units = [0u16; INLINE_UNITS];
            units[..a.len()].copy_from_slice(a);
            units[a.len()..len].copy_from_slice(b);
            return JsStr::from_inner(StrInner::Inline { len: len as u8, units });
        }
        if len < ROPE_MIN {
            let mut v = Vec::with_capacity(len);
            v.extend_from_slice(self.as_units());
            v.extend_from_slice(other.as_units());
            return JsStr::from_inner(StrInner::Flat(v.into()));
        }
        JsStr::from_inner(StrInner::Rope { parts: std::cell::UnsafeCell::new(Some((self.clone(), other.clone()))), len, flat: std::cell::OnceCell::new() })
    }
    pub fn slice(&self, start: usize, end: usize) -> JsStr {
        let end = end.min(self.len());
        let start = start.min(end);
        if start == 0 && end == self.len() {
            return self.clone();
        }
        JsStr::from_slice(&self.as_units()[start..end])
    }
    pub fn starts_with(&self, other: &JsStr) -> bool {
        self.as_units().starts_with(other.as_units())
    }
    pub fn ends_with(&self, other: &JsStr) -> bool {
        self.as_units().ends_with(other.as_units())
    }
    /// Index of `needle` at or after `from`, in code units.
    pub fn index_of(&self, needle: &JsStr, from: usize) -> Option<usize> {
        let h = self.as_units();
        let n = needle.as_units();
        if n.is_empty() {
            return if from <= h.len() { Some(from) } else { None };
        }
        if n.len() > h.len() {
            return None;
        }
        (from..=h.len() - n.len()).find(|&i| h[i..i + n.len()] == n[..])
    }
    pub fn last_index_of(&self, needle: &JsStr, from: usize) -> Option<usize> {
        let h = self.as_units();
        let n = needle.as_units();
        if n.len() > h.len() {
            return None;
        }
        let max = (h.len() - n.len()).min(from);
        (0..=max).rev().find(|&i| h[i..i + n.len()] == n[..])
    }
    pub fn eq_str(&self, s: &str) -> bool {
        let mut it = self.as_units().iter();
        for u in s.encode_utf16() {
            if it.next() != Some(&u) {
                return false;
            }
        }
        it.next().is_none()
    }
    /// Canonical numeric array index (`"0"`, `"42"`, but not `"01"` or `"4294967295"`).
    pub fn as_array_index(&self) -> Option<u32> {
        let u = self.as_units();
        if u.is_empty() || u.len() > 10 {
            return None;
        }
        if u.len() > 1 && u[0] == b'0' as u16 {
            return None;
        }
        let mut n: u64 = 0;
        for &c in u.iter() {
            if !(b'0' as u16..=b'9' as u16).contains(&c) {
                return None;
            }
            n = n * 10 + (c - b'0' as u16) as u64;
        }
        if n < u32::MAX as u64 {
            Some(n as u32)
        } else {
            None
        }
    }
    /// Upper-case using Rust's Unicode tables.
    pub fn to_upper(&self) -> JsStr {
        self.case_map(true)
    }
    pub fn to_lower(&self) -> JsStr {
        self.case_map(false)
    }
    /// Full Unicode case mapping; lone surrogates are kept as they are.
    fn case_map(&self, upper: bool) -> JsStr {
        let map = |s: &str| if upper { s.to_uppercase() } else { s.to_lowercase() };
        let units = self.as_units();
        if !units.iter().any(|u| (0xD800..0xE000).contains(u)) {
            return JsStr::new(&map(&self.to_rust_string()));
        }
        let mut out: Vec<u16> = Vec::with_capacity(units.len());
        let mut run = String::new();
        for r in char::decode_utf16(units.iter().copied()) {
            match r {
                Ok(c) => run.push(c),
                Err(e) => {
                    out.extend(map(&run).encode_utf16());
                    run.clear();
                    out.push(e.unpaired_surrogate());
                }
            }
        }
        out.extend(map(&run).encode_utf16());
        JsStr::from_units(out)
    }
    pub fn chars_lossy(&self) -> std::char::DecodeUtf16<std::iter::Copied<std::slice::Iter<'_, u16>>> {
        char::decode_utf16(self.as_units().iter().copied())
    }
    pub fn trim_js(&self, start: bool, end: bool) -> JsStr {
        let u = self.as_units();
        let mut s = 0;
        let mut e = u.len();
        if start {
            while s < e && is_js_whitespace_unit(u[s]) {
                s += 1;
            }
        }
        if end {
            while e > s && is_js_whitespace_unit(u[e - 1]) {
                e -= 1;
            }
        }
        self.slice(s, e)
    }
    pub fn repeat(&self, n: usize) -> JsStr {
        let u = self.as_units();
        let mut v = Vec::with_capacity(u.len() * n);
        for _ in 0..n {
            v.extend_from_slice(u);
        }
        JsStr::from_units(v)
    }
    /// Lexicographic comparison by code units (as JS `<` on strings).
    pub fn cmp_units(&self, other: &JsStr) -> std::cmp::Ordering {
        self.as_units().cmp(other.as_units())
    }
    pub fn ptr_eq(&self, other: &JsStr) -> bool {
        self.0 == other.0
    }
}

/// Frequently used property names, interned once per thread (avoids an
/// interner lookup on hot allocation paths).
pub mod names {
    use super::{JsStr, PropertyKey};
    macro_rules! name {
        ($f:ident, $s:expr) => {
            #[inline]
            pub fn $f() -> PropertyKey {
                rabbithole_tls::thread_local!(static S: JsStr = JsStr::intern($s));
                PropertyKey::String(S.with(|s| s.clone()))
            }
        };
    }
    name!(length, "length");
    name!(name, "name");
    name!(callee, "callee");
    name!(prototype, "prototype");
    name!(constructor, "constructor");
    name!(value, "value");
    name!(done, "done");
    name!(enumerable, "enumerable");
    name!(configurable, "configurable");
    name!(writable, "writable");
    name!(get, "get");
    name!(set, "set");
}

/// JS WhiteSpace + LineTerminator code units.
pub fn is_js_whitespace_unit(c: u16) -> bool {
    matches!(
        c,
        0x09 | 0x0a | 0x0b | 0x0c | 0x0d | 0x20 | 0xa0 | 0x1680 | 0x2000..=0x200a | 0x2028 | 0x2029 | 0x202f | 0x205f | 0x3000 | 0xfeff
    )
}

impl PartialEq for JsStr {
    fn eq(&self, other: &JsStr) -> bool {
        if self.0 == other.0 {
            return true;
        }
        if self.len() != other.len() {
            return false;
        }
        // SAFETY: both handles hold strong references.
        let (ha, hb) = unsafe { ((*self.ptr()).hash.get(), (*other.ptr()).hash.get()) };
        if ha != 0 && hb != 0 && ha != hb {
            return false;
        }
        self.as_units() == other.as_units()
    }
}
impl Eq for JsStr {}
impl Hash for JsStr {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u32(self.hash32())
    }
}

/// Small fast non-cryptographic hasher (multiply-rotate, as used by many
/// compilers) for engine-internal maps keyed by property names.
#[derive(Default, Clone, Copy)]
pub struct FxHasher {
    hash: u64,
}

const FX_SEED: u64 = 0x51_7c_c1_b7_27_22_0a_95;

impl FxHasher {
    #[inline]
    fn add(&mut self, w: u64) {
        self.hash = (self.hash.rotate_left(5) ^ w).wrapping_mul(FX_SEED);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut chunks = bytes.chunks_exact(8);
        for c in &mut chunks {
            self.add(u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]));
        }
        let rest = chunks.remainder();
        if !rest.is_empty() {
            let mut buf = [0u8; 8];
            buf[..rest.len()].copy_from_slice(rest);
            self.add(u64::from_le_bytes(buf));
        }
    }
    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.add(i as u64);
    }
    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.add(i as u64);
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add(i as u64);
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add(i);
    }
    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add(i as u64);
    }
    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }
}

pub type FxBuild = std::hash::BuildHasherDefault<FxHasher>;

rabbithole_tls::thread_local! {
    static INTERNED: std::cell::RefCell<std::collections::HashMap<Box<str>, JsStr, FxBuild>> = std::cell::RefCell::new(std::collections::HashMap::default());
}

/// Longest name [`JsStr::intern`] shares.
const INTERN_MAX: usize = 32;
const INTERN_CACHE: usize = 512;

/// A recently interned name, with its text kept inline (a hit reads no
/// other memory).
struct InternEntry {
    len: u8,
    text: [u8; INTERN_MAX],
    s: Option<JsStr>,
}

rabbithole_tls::thread_local! {
    /// Direct-mapped cache in front of [`INTERNED`]: the interner's table is
    /// large (every identifier compiled), so a lookup there usually misses
    /// the CPU caches, while the names native code asks for again and
    /// again (descriptor fields, event and result properties) are few.
    static INTERN_HOT: std::cell::UnsafeCell<[InternEntry; INTERN_CACHE]> =
        const { std::cell::UnsafeCell::new([const { InternEntry { len: 0, text: [0; INTERN_MAX], s: None } }; INTERN_CACHE]) };
}

/// Cache index of a name of at most [`INTERN_MAX`] bytes.
#[inline(always)]
fn intern_slot(b: &[u8]) -> usize {
    let n = b.len();
    let word = |i: usize| -> u64 {
        let mut w = [0u8; 8];
        let e = (i + 8).min(n);
        if i < e {
            w[..e - i].copy_from_slice(&b[i..e]);
        }
        u64::from_le_bytes(w)
    };
    let mut h = (n as u64).wrapping_mul(FX_SEED);
    let mut i = 0;
    while i < n {
        h = (h.rotate_left(5) ^ word(i)).wrapping_mul(FX_SEED);
        i += 8;
    }
    (h >> 40) as usize % INTERN_CACHE
}

impl JsStr {
    /// A shared instance for short names (property keys, identifiers), so
    /// that equal names compare by pointer in property lookups.
    pub fn intern(s: &str) -> JsStr {
        if s.len() > INTERN_MAX {
            return JsStr::new(s);
        }
        let b = s.as_bytes();
        let slot = intern_slot(b);
        let hit = INTERN_HOT.try_with(|c| {
            // SAFETY: the cache is only touched by its own thread, and no
            // reference into it outlives this closure.
            let e = unsafe { &(*c.get())[slot] };
            match &e.s {
                Some(j) if e.len as usize == b.len() && &e.text[..b.len()] == b => Some(j.clone()),
                _ => None,
            }
        });
        if let Ok(Some(j)) = hit {
            return j;
        }
        let j = INTERNED.with(|m| {
            if let Some(j) = m.borrow().get(s) {
                return j.clone();
            }
            let j = JsStr::new(s);
            // SAFETY: the handle holds a strong reference.
            unsafe { (*j.ptr()).interned.set(true) };
            m.borrow_mut().insert(s.into(), j.clone());
            j
        });
        let _ = INTERN_HOT.try_with(|c| {
            // SAFETY: as above; the old entry's string is dropped after the
            // entry is overwritten (dropping a string runs no other code
            // that could reach the cache).
            let e = unsafe { &mut (*c.get())[slot] };
            e.len = b.len() as u8;
            e.text[..b.len()].copy_from_slice(b);
            let old = e.s.replace(j.clone());
            drop(old);
        });
        j
    }
}
impl fmt::Debug for JsStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self.to_rust_string())
    }
}
impl fmt::Display for JsStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_rust_string())
    }
}
impl From<&str> for JsStr {
    fn from(s: &str) -> JsStr {
        JsStr::new(s)
    }
}
impl From<String> for JsStr {
    fn from(s: String) -> JsStr {
        JsStr::new(&s)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct SymbolId(pub u32);

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct ObjectId(pub u32);

pub use crate::bigint::BigInt;

/// A JavaScript value, NaN-boxed into one 64-bit word.
///
/// Numbers are stored as their IEEE-754 bits. Every other kind lives in the
/// negative quiet-NaN space from [`TAG_MIN`] up (no number uses those bit
/// patterns: NaNs are canonicalized on construction). The top 16 bits are
/// the tag and the low 48 bits the payload:
///
/// | tag      | kind                                           |
/// |----------|------------------------------------------------|
/// | `0xFFF9` | undefined / null / empty / false / true         |
/// | `0xFFFA` | symbol (`u32` id)                              |
/// | `0xFFFB` | object (`u32` id)                              |
/// | `0xFFFC` | BigInt (`Rc<BigInt>` pointer)                  |
/// | `0xFFFD` | string (a [`JsStr`], whose word is identical)   |
///
/// Only strings and BigInts own a reference count (`bits >= TAG_BIGINT`).
/// Code inspects a value through [`Value::v`], a borrowed view with the
/// classic variants; `Value::Number(n)`, `Value::String(s)`, ... remain the
/// constructors, and `Value::Undefined`, `Value::Null` and `Value::Empty`
/// are constants usable in patterns.
#[repr(transparent)]
#[derive(PartialEq, Eq)]
pub struct Value(u64);

/// Longest string `+` builds (longer: RangeError "Invalid string length").
pub(crate) const MAX_STRING_LEN: usize = 1 << 29;

pub const TAG_MIN: u64 = 0xFFF9_0000_0000_0000;
const TAG_SPECIAL: u64 = 0xFFF9_0000_0000_0000;
const TAG_SYMBOL: u64 = 0xFFFA_0000_0000_0000;
const TAG_OBJECT: u64 = 0xFFFB_0000_0000_0000;
const TAG_BIGINT: u64 = 0xFFFC_0000_0000_0000;
const TAG_STRING: u64 = 0xFFFD_0000_0000_0000;
const TAG_MASK: u64 = 0xFFFF_0000_0000_0000;
const PAYLOAD: u64 = 0x0000_FFFF_FFFF_FFFF;
const UNDEFINED_BITS: u64 = TAG_SPECIAL;
const NULL_BITS: u64 = TAG_SPECIAL | 1;
const EMPTY_BITS: u64 = TAG_SPECIAL | 2;
const FALSE_BITS: u64 = TAG_SPECIAL | 4;
const TRUE_BITS: u64 = TAG_SPECIAL | 5;
/// The canonical NaN (what `0.0 / 0.0` produces).
const CANON_NAN: u64 = 0x7FF8_0000_0000_0000;

/// A borrowed, decoded view of a [`Value`] (see [`Value::v`]).
#[derive(Clone, Copy, Debug)]
pub enum V<'a> {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    String(&'a JsStr),
    Symbol(SymbolId),
    BigInt(&'a BigInt),
    Object(ObjectId),
    /// Internal marker used for array holes and uninitialized (TDZ)
    /// bindings. It never escapes to JavaScript code.
    Empty,
}

impl V<'_> {
    /// The value this view decodes (a new reference for strings / BigInts).
    #[inline]
    pub fn to_value(self) -> Value {
        match self {
            V::Undefined => Value::Undefined,
            V::Null => Value::Null,
            V::Empty => Value::Empty,
            V::Bool(b) => Value::Bool(b),
            V::Number(n) => Value::Number(n),
            V::String(s) => Value::String(s.clone()),
            V::Symbol(s) => Value::Symbol(s),
            V::BigInt(b) => Value::BigInt(Rc::new(b.clone())),
            V::Object(o) => Value::Object(o),
        }
    }
    pub fn is_object(&self) -> bool {
        matches!(self, V::Object(_))
    }
    pub fn type_of(&self) -> &'static str {
        match self {
            V::Undefined | V::Empty => "undefined",
            V::Null => "object",
            V::Bool(_) => "boolean",
            V::Number(_) => "number",
            V::String(_) => "string",
            V::Symbol(_) => "symbol",
            V::BigInt(_) => "bigint",
            V::Object(_) => "object",
        }
    }
    /// ToBoolean (no side effects).
    pub fn truthy(&self) -> bool {
        match *self {
            V::Undefined | V::Null | V::Empty => false,
            V::Bool(b) => b,
            V::Number(n) => !(n == 0.0 || n.is_nan()),
            V::String(s) => !s.is_empty(),
            V::Symbol(_) => true,
            V::BigInt(b) => !b.is_zero(),
            V::Object(_) => true,
        }
    }
}

#[allow(non_upper_case_globals, non_snake_case)]
impl Value {
    pub const Undefined: Value = Value(UNDEFINED_BITS);
    pub const Null: Value = Value(NULL_BITS);
    /// Internal marker used for array holes and uninitialized (TDZ)
    /// bindings. It never escapes to JavaScript code.
    pub const Empty: Value = Value(EMPTY_BITS);
    pub const TRUE: Value = Value(TRUE_BITS);
    pub const FALSE: Value = Value(FALSE_BITS);

    #[inline(always)]
    pub fn Bool(b: bool) -> Value {
        Value(FALSE_BITS | b as u64)
    }
    #[inline(always)]
    pub fn Number(n: f64) -> Value {
        let b = n.to_bits();
        Value(if b >= TAG_MIN { CANON_NAN } else { b })
    }
    #[inline(always)]
    pub fn String(s: JsStr) -> Value {
        let s = std::mem::ManuallyDrop::new(s);
        Value(s.0.get())
    }
    #[inline(always)]
    pub fn Symbol(s: SymbolId) -> Value {
        Value(TAG_SYMBOL | s.0 as u64)
    }
    #[inline(always)]
    pub fn Object(o: ObjectId) -> Value {
        Value(TAG_OBJECT | o.0 as u64)
    }
    #[inline]
    pub fn BigInt(b: Rc<BigInt>) -> Value {
        let p = Rc::into_raw(b) as u64;
        assert!(p & TAG_MASK == 0, "pointer beyond 48 bits");
        Value(TAG_BIGINT | p)
    }

    /// The object of a value with these bits, if they are those of one.
    #[inline(always)]
    pub(crate) fn object_in(bits: u64) -> Option<ObjectId> {
        (bits & !(u32::MAX as u64) == TAG_OBJECT).then_some(ObjectId(bits as u32))
    }

    /// The raw 64-bit word.
    #[inline(always)]
    pub fn bits(&self) -> u64 {
        self.0
    }

    /// Decode into a borrowed view.
    #[inline(always)]
    pub fn v(&self) -> V<'_> {
        let b = self.0;
        if b < TAG_MIN {
            return V::Number(f64::from_bits(b));
        }
        match b & TAG_MASK {
            TAG_SPECIAL => match b {
                UNDEFINED_BITS => V::Undefined,
                NULL_BITS => V::Null,
                FALSE_BITS => V::Bool(false),
                TRUE_BITS => V::Bool(true),
                _ => V::Empty,
            },
            TAG_SYMBOL => V::Symbol(SymbolId(b as u32)),
            TAG_OBJECT => V::Object(ObjectId(b as u32)),
            // SAFETY: the payload is a live `Rc<BigInt>` owned by `self`.
            TAG_BIGINT => V::BigInt(unsafe { &*((b & PAYLOAD) as *const BigInt) }),
            // SAFETY: a string value's word is a valid `JsStr`
            // (`repr(transparent)` over the same bits).
            _ => V::String(unsafe { &*(self as *const Value as *const JsStr) }),
        }
    }

    #[inline(always)]
    pub fn is_number(&self) -> bool {
        self.0 < TAG_MIN
    }
    /// The number of a value known to be one (see [`Value::is_number`]).
    #[inline(always)]
    pub fn number_unchecked(&self) -> f64 {
        debug_assert!(self.is_number());
        f64::from_bits(self.0)
    }

    /// A value from its raw bits, without touching reference counts.
    ///
    /// # Safety
    /// `bits` must be the representation of a live value; the result
    /// shares (does not own) any reference count of it unless the caller
    /// transfers ownership.
    #[inline(always)]
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    pub(crate) unsafe fn from_raw_bits(bits: u64) -> Value {
        Value(bits)
    }

    /// The string of a value known to be one.
    ///
    /// # Safety
    /// `self` must be a string value.
    #[inline(always)]
    pub unsafe fn as_js_str_unchecked(&self) -> &JsStr {
        debug_assert!(matches!(self.v(), V::String(_)));
        &*(self as *const Value as *const JsStr)
    }
    #[inline(always)]
    pub fn is_string(&self) -> bool {
        self.0 & TAG_MASK == TAG_STRING
    }
    #[inline(always)]
    pub fn is_bool(&self) -> bool {
        self.0 & !1 == FALSE_BITS
    }
    #[inline(always)]
    pub fn as_bool(&self) -> Option<bool> {
        if self.is_bool() {
            Some(self.0 & 1 == 1)
        } else {
            None
        }
    }
    #[inline(always)]
    pub fn is_symbol(&self) -> bool {
        self.0 & TAG_MASK == TAG_SYMBOL
    }
    #[inline(always)]
    pub fn as_symbol(&self) -> Option<SymbolId> {
        if self.is_symbol() {
            Some(SymbolId(self.0 as u32))
        } else {
            None
        }
    }
    #[inline(always)]
    pub fn is_bigint(&self) -> bool {
        self.0 & TAG_MASK == TAG_BIGINT
    }
    #[inline(always)]
    pub fn as_bigint(&self) -> Option<&BigInt> {
        match self.v() {
            V::BigInt(b) => Some(b),
            _ => None,
        }
    }
    /// A new reference to the BigInt payload.
    pub fn bigint_rc(&self) -> Option<Rc<BigInt>> {
        if !self.is_bigint() {
            return None;
        }
        let p = (self.0 & PAYLOAD) as *const BigInt;
        // SAFETY: the payload is a live `Rc<BigInt>` owned by `self`.
        unsafe {
            Rc::increment_strong_count(p);
            Some(Rc::from_raw(p))
        }
    }
    /// Whether two values are the same word (identical non-string
    /// primitives, the same object or symbol, the same string instance).
    #[inline(always)]
    pub fn same_bits(&self, other: &Value) -> bool {
        self.0 == other.0
    }
}

impl Clone for Value {
    #[inline(always)]
    fn clone(&self) -> Value {
        let b = self.0;
        if b >= TAG_BIGINT {
            clone_slow(b);
        }
        Value(b)
    }
}

#[inline(never)]
fn clone_slow(b: u64) {
    // SAFETY: strings and BigInts carry a live `Rc` pointer.
    unsafe {
        if b >= TAG_STRING {
            Rc::increment_strong_count((b & PAYLOAD) as *const StrBox);
        } else {
            Rc::increment_strong_count((b & PAYLOAD) as *const BigInt);
        }
    }
}

impl Drop for Value {
    #[inline(always)]
    fn drop(&mut self) {
        if self.0 >= TAG_BIGINT {
            drop_slow(self.0);
        }
    }
}

#[inline(never)]
fn drop_slow(b: u64) {
    // SAFETY: strings and BigInts carry a live `Rc` pointer owned by the
    // value being dropped.
    unsafe {
        if b >= TAG_STRING {
            Rc::decrement_strong_count((b & PAYLOAD) as *const StrBox);
        } else {
            Rc::decrement_strong_count((b & PAYLOAD) as *const BigInt);
        }
    }
}

impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.v() {
            V::Undefined => f.write_str("Undefined"),
            V::Null => f.write_str("Null"),
            V::Empty => f.write_str("Empty"),
            V::Bool(b) => write!(f, "Bool({b})"),
            V::Number(n) => write!(f, "Number({n:?})"),
            V::String(s) => write!(f, "String({s:?})"),
            V::Symbol(s) => write!(f, "Symbol({s:?})"),
            V::BigInt(b) => write!(f, "BigInt({b:?})"),
            V::Object(o) => write!(f, "Object({o:?})"),
        }
    }
}

impl Value {
    #[inline(always)]
    pub fn is_undefined(&self) -> bool {
        self.0 == UNDEFINED_BITS
    }
    #[inline(always)]
    pub fn is_null(&self) -> bool {
        self.0 == NULL_BITS
    }
    #[inline(always)]
    pub fn is_nullish(&self) -> bool {
        self.0 & !1 == UNDEFINED_BITS
    }
    #[inline(always)]
    pub fn is_object(&self) -> bool {
        self.0 & TAG_MASK == TAG_OBJECT
    }
    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.0 == EMPTY_BITS
    }
    #[inline(always)]
    pub fn as_object(&self) -> Option<ObjectId> {
        if self.is_object() {
            Some(ObjectId(self.0 as u32))
        } else {
            None
        }
    }
    #[inline(always)]
    pub fn as_number(&self) -> Option<f64> {
        if self.is_number() {
            Some(f64::from_bits(self.0))
        } else {
            None
        }
    }
    #[inline(always)]
    pub fn as_str(&self) -> Option<&JsStr> {
        if self.is_string() {
            // SAFETY: a string value's word is a valid `JsStr`.
            Some(unsafe { &*(self as *const Value as *const JsStr) })
        } else {
            None
        }
    }
    pub fn str(s: &str) -> Value {
        Value::String(JsStr::new(s))
    }
    pub fn num(n: f64) -> Value {
        Value::Number(n)
    }
    pub fn type_of(&self) -> &'static str {
        self.v().type_of()
    }
    /// ToBoolean (no side effects).
    #[inline(always)]
    pub fn truthy(&self) -> bool {
        let b = self.0;
        if b < TAG_MIN {
            let n = f64::from_bits(b);
            // NaN and ±0 are falsy.
            return n != 0.0 && n == n;
        }
        if b == TRUE_BITS {
            return true;
        }
        if b & TAG_MASK == TAG_SPECIAL {
            return false;
        }
        self.v().truthy()
    }
    /// A copy of the value, with the internal `Empty` marker read as
    /// `undefined`.
    #[inline(always)]
    pub fn undef_if_empty(&self) -> Value {
        if self.0 == EMPTY_BITS {
            Value::Undefined
        } else {
            self.clone()
        }
    }
    /// Store a number, reusing the slot (no destructor run when it already
    /// holds a non-reference-counted value).
    #[inline(always)]
    pub fn set_number(&mut self, n: f64) {
        if self.0 >= TAG_BIGINT {
            *self = Value::Number(n);
        } else {
            let b = n.to_bits();
            self.0 = if b >= TAG_MIN { CANON_NAN } else { b };
        }
    }
}

impl From<bool> for Value {
    fn from(b: bool) -> Value {
        Value::Bool(b)
    }
}
impl From<f64> for Value {
    fn from(n: f64) -> Value {
        Value::Number(n)
    }
}
impl From<i32> for Value {
    fn from(n: i32) -> Value {
        Value::Number(n as f64)
    }
}
impl From<u32> for Value {
    fn from(n: u32) -> Value {
        Value::Number(n as f64)
    }
}
impl From<usize> for Value {
    fn from(n: usize) -> Value {
        Value::Number(n as f64)
    }
}
impl From<&str> for Value {
    fn from(s: &str) -> Value {
        Value::String(JsStr::new(s))
    }
}
impl From<String> for Value {
    fn from(s: String) -> Value {
        Value::String(JsStr::new(&s))
    }
}
impl From<JsStr> for Value {
    fn from(s: JsStr) -> Value {
        Value::String(s)
    }
}
impl From<ObjectId> for Value {
    fn from(o: ObjectId) -> Value {
        Value::Object(o)
    }
}

/// A property key: a string or a symbol.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum PropertyKey {
    String(JsStr),
    Symbol(SymbolId),
}

impl PropertyKey {
    pub fn str(s: &str) -> PropertyKey {
        PropertyKey::String(JsStr::intern(s))
    }
    pub fn index(i: u32) -> PropertyKey {
        PropertyKey::String(JsStr::from_index(i))
    }
    pub fn as_array_index(&self) -> Option<u32> {
        match self {
            PropertyKey::String(s) => s.as_array_index(),
            PropertyKey::Symbol(_) => None,
        }
    }
    pub fn as_str(&self) -> Option<&JsStr> {
        match self {
            PropertyKey::String(s) => Some(s),
            _ => None,
        }
    }
    pub fn is_symbol(&self) -> bool {
        matches!(self, PropertyKey::Symbol(_))
    }
    pub fn to_value(&self) -> Value {
        match self {
            PropertyKey::String(s) => Value::String(s.clone()),
            PropertyKey::Symbol(s) => Value::Symbol(*s),
        }
    }
}

impl From<&str> for PropertyKey {
    fn from(s: &str) -> PropertyKey {
        PropertyKey::str(s)
    }
}
impl From<JsStr> for PropertyKey {
    fn from(s: JsStr) -> PropertyKey {
        PropertyKey::String(s)
    }
}
impl From<u32> for PropertyKey {
    fn from(i: u32) -> PropertyKey {
        PropertyKey::index(i)
    }
}
impl From<SymbolId> for PropertyKey {
    fn from(s: SymbolId) -> PropertyKey {
        PropertyKey::Symbol(s)
    }
}

/// Number → string per `Number::toString` (radix 10).
pub fn number_to_string(x: f64) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x == 0.0 {
        return "0".into();
    }
    // Integers below 2^53 print as plain decimal digits.
    if x.abs() < 9007199254740992.0 && x == (x as i64) as f64 {
        return (x as i64).to_string();
    }
    if x.is_infinite() {
        return if x > 0.0 { "Infinity".into() } else { "-Infinity".into() };
    }
    let neg = x < 0.0;
    let a = x.abs();
    // Shortest round-trip digits via Rust's `{:e}` formatting.
    let e = format!("{:e}", a);
    let (mant, exp) = e.split_once('e').unwrap();
    let exp: i32 = exp.parse().unwrap();
    let digits: String = mant.chars().filter(|c| *c != '.').collect();
    let k = digits.len() as i32;
    let n = exp + 1;
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    if k <= n && n <= 21 {
        out.push_str(&digits);
        for _ in 0..(n - k) {
            out.push('0');
        }
    } else if 0 < n && n <= 21 {
        out.push_str(&digits[..n as usize]);
        out.push('.');
        out.push_str(&digits[n as usize..]);
    } else if -6 < n && n <= 0 {
        out.push_str("0.");
        for _ in 0..(-n) {
            out.push('0');
        }
        out.push_str(&digits);
    } else {
        let e = n - 1;
        out.push_str(&digits[..1]);
        if k > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        out.push(if e >= 0 { '+' } else { '-' });
        out.push_str(&e.abs().to_string());
    }
    out
}

/// Number → string in an arbitrary radix (2..=36).
pub fn number_to_string_radix(x: f64, radix: u32) -> String {
    if radix == 10 {
        return number_to_string(x);
    }
    if x.is_nan() {
        return "NaN".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "Infinity".into() } else { "-Infinity".into() };
    }
    if x == 0.0 {
        return "0".into();
    }
    let neg = x < 0.0;
    let a = x.abs();
    let int_part = a.trunc();
    let mut frac = a - int_part;
    let mut int_digits = Vec::new();
    let mut n = int_part;
    if n == 0.0 {
        int_digits.push('0');
    }
    while n >= 1.0 {
        let d = (n % radix as f64) as u32;
        int_digits.push(std::char::from_digit(d, radix).unwrap());
        n = (n / radix as f64).trunc();
    }
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    out.extend(int_digits.iter().rev());
    if frac > 0.0 {
        out.push('.');
        // Emit digits until the fraction is exhausted or precision runs out.
        let mut count = 0;
        let mut delta = 0.5 * (f64::EPSILON * a).max(f64::MIN_POSITIVE);
        while frac >= delta && count < 1100 {
            frac *= radix as f64;
            delta *= radix as f64;
            let d = frac.floor() as u32;
            frac -= d as f64;
            out.push(std::char::from_digit(d, radix).unwrap());
            count += 1;
            if frac > 0.5 || (frac == 0.5 && (d & 1) == 1) {
                if frac + delta > 1.0 {
                    // round up and stop
                    let mut chars: Vec<char> = out.chars().collect();
                    let mut i = chars.len() - 1;
                    loop {
                        let c = chars[i];
                        if c == '.' {
                            i -= 1;
                            continue;
                        }
                        let d = c.to_digit(radix).unwrap();
                        if d + 1 < radix {
                            chars[i] = std::char::from_digit(d + 1, radix).unwrap();
                            break;
                        } else {
                            chars[i] = '0';
                            if i == 0 || (i == 1 && neg) {
                                chars.insert(i, '1');
                                break;
                            }
                            i -= 1;
                        }
                    }
                    out = chars.into_iter().collect();
                    break;
                }
            }
        }
        while out.ends_with('0') {
            out.pop();
        }
        if out.ends_with('.') {
            out.pop();
        }
    }
    out
}

/// StringToNumber per spec: whitespace trimming, hex/octal/binary literals,
/// `Infinity`, decimal literals; anything else is NaN.
pub fn string_to_number(s: &JsStr) -> f64 {
    let t = s.trim_js(true, true);
    if t.is_empty() {
        return 0.0;
    }
    let st = t.to_rust_string();
    let b = st.as_bytes();
    if b.len() > 2 && b[0] == b'0' {
        let radix = match b[1] {
            b'x' | b'X' => 16,
            b'o' | b'O' => 8,
            b'b' | b'B' => 2,
            _ => 0,
        };
        if radix != 0 {
            let mut v = 0.0f64;
            for &c in &b[2..] {
                let d = match (c as char).to_digit(radix) {
                    Some(d) => d,
                    None => return f64::NAN,
                };
                v = v * radix as f64 + d as f64;
            }
            return v;
        }
    }
    match st.as_str() {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    if !is_str_decimal_literal(&st) {
        return f64::NAN;
    }
    st.parse::<f64>().unwrap_or(f64::NAN)
}

/// Validate `[+-]digits[.digits][e[+-]digits]` (digits may be empty on one side of the point).
fn is_str_decimal_literal(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let int_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let int_digits = i - int_start;
    let mut frac_digits = 0;
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let fs = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        frac_digits = i - fs;
    }
    if int_digits == 0 && frac_digits == 0 {
        return false;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let es = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == es {
            return false;
        }
    }
    i == b.len()
}

/// ToInt32.
#[inline]
pub fn to_int32(n: f64) -> i32 {
    // |n| < 2^63: truncation to i64 then wrapping to 32 bits is exactly
    // ToInt32's modulo arithmetic (NaN fails the comparison).
    if n.abs() < 9.2e18 {
        return (n as i64) as i32;
    }
    to_int32_slow(n)
}

#[cold]
fn to_int32_slow(n: f64) -> i32 {
    if !n.is_finite() {
        return 0;
    }
    let m = n.trunc() % 4294967296.0;
    let m = if m < 0.0 { m + 4294967296.0 } else { m };
    (m as u64 as u32) as i32
}

#[inline]
pub fn to_uint32(n: f64) -> u32 {
    to_int32(n) as u32
}

/// ToIntegerOrInfinity.
pub fn to_integer(n: f64) -> f64 {
    if n.is_nan() {
        0.0
    } else if n.is_infinite() {
        n
    } else {
        n.trunc() + 0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn number_formatting() {
        assert_eq!(number_to_string(0.1), "0.1");
        assert_eq!(number_to_string(1e21), "1e+21");
        assert_eq!(number_to_string(123456789012345680000.0), "123456789012345680000");
        assert_eq!(number_to_string(1e-7), "1e-7");
        assert_eq!(number_to_string(0.000001), "0.000001");
        assert_eq!(number_to_string(-1.5), "-1.5");
        assert_eq!(number_to_string(100.0), "100");
        assert_eq!(number_to_string(0.1 + 0.2), "0.30000000000000004");
        assert_eq!(number_to_string_radix(255.0, 16), "ff");
        assert_eq!(number_to_string_radix(0.5, 2), "0.1");
        assert_eq!(number_to_string_radix(-10.0, 2), "-1010");
    }

    #[test]
    fn string_parsing() {
        assert_eq!(string_to_number(&JsStr::new("  12.5 ")), 12.5);
        assert_eq!(string_to_number(&JsStr::new("0x1f")), 31.0);
        assert!(string_to_number(&JsStr::new("abc")).is_nan());
        assert!(string_to_number(&JsStr::new("inf")).is_nan());
        assert_eq!(string_to_number(&JsStr::new("")), 0.0);
        assert_eq!(string_to_number(&JsStr::new("-Infinity")), f64::NEG_INFINITY);
        assert_eq!(string_to_number(&JsStr::new(".5")), 0.5);
        assert_eq!(string_to_number(&JsStr::new("1e3")), 1000.0);
        assert_eq!(to_int32(4294967296.0 + 5.0), 5);
        assert_eq!(to_int32(-1.0), -1);
        assert_eq!(to_uint32(-1.0), u32::MAX);
    }

    #[test]
    fn array_index() {
        assert_eq!(JsStr::new("0").as_array_index(), Some(0));
        assert_eq!(JsStr::new("42").as_array_index(), Some(42));
        assert_eq!(JsStr::new("01").as_array_index(), None);
        assert_eq!(JsStr::new("4294967295").as_array_index(), None);
        assert_eq!(JsStr::new("-1").as_array_index(), None);
    }
}
