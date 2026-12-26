//! Binary form of [`Command`], little endian.
//!
//! A command is a `u16` tag followed by its fields in order. Booleans are one
//! byte, 0 or 1. Strings and vectors carry a `u32` count first. A byte vector
//! says where its bytes are: inline, or at an offset of a separate *payload
//! area* that travels beside the commands.
//!
//! A batch is a header (magic, version, command count, total size) followed by
//! the commands.
//!
//! Decoding is a security boundary: the sender may be hostile. Every length is
//! checked against what is left before anything is allocated for it, every
//! value has one accepted spelling, and nothing recurses or panics. External
//! byte vectors must follow one another in the payload area, so a batch can
//! never make the reader copy more than that area holds.
//!
//! The command bytes must be private to the reader. The payload area may be
//! memory the sender can still write: it is only reached through [`Payload`],
//! which copies each range once.
use crate::command::Command;
use crate::Unpack;

/// Largest batch, header included.
pub const MAX_BATCH_BYTES: usize = 48 * 1024 * 1024;
/// Largest number of commands in a batch.
pub const MAX_COMMANDS: u32 = 1 << 20;
/// Largest shader source.
pub const MAX_SOURCE_BYTES: usize = 4 * 1024 * 1024;
/// Largest name, or list of names.
pub const MAX_NAME_BYTES: usize = 64 * 1024;
/// Most elements of a numeric vector.
pub const MAX_ELEMENTS: usize = 1 << 22;
/// Largest byte vector (buffer or texture data).
pub const MAX_BLOB_BYTES: usize = 64 * 1024 * 1024;
/// Byte vectors at least this long go to the payload area when there is one.
pub const EXTERNAL_BYTES: usize = 64 * 1024;

pub const MAGIC: [u8; 4] = *b"RHGL";
pub const VERSION: u16 = 1;
/// Magic, version, two zero bytes, count, total size.
pub const HEADER_BYTES: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WireError {
    /// The data ends inside a value.
    Truncated,
    /// No command has this tag.
    Tag(u16),
    /// A boolean or a presence byte that is neither 0 nor 1.
    Flag(u8),
    /// A string that is not UTF-8.
    Utf8,
    /// A length, count or size over its limit.
    TooLarge,
    /// An external byte vector outside the payload area, or out of order.
    Payload,
    /// Not a batch of this version, or its header does not match its data.
    Header,
    /// The memory for a value could not be had.
    Memory,
}
impl std::fmt::Display for WireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for WireError {}

/// The area external byte vectors are copied from. An implementation over
/// shared memory must read each byte once, into `to`.
pub trait Payload {
    fn size(&self) -> usize;
    /// Fills `to` from `offset`; false if the range is not inside the area.
    fn copy(&self, offset: usize, to: &mut [u8]) -> bool;
}
impl Payload for &[u8] {
    fn size(&self) -> usize {
        self.len()
    }
    fn copy(&self, offset: usize, to: &mut [u8]) -> bool {
        match offset.checked_add(to.len()).and_then(|end| self.get(offset..end)) {
            Some(from) => {
                to.copy_from_slice(from);
                true
            }
            None => false,
        }
    }
}

/// Where encoding goes: the commands, and the payload area if there is one.
struct Writer<'a> {
    out: &'a mut Vec<u8>,
    payload: Option<&'a mut Vec<u8>>,
}

/// Reads commands and keeps the position in the payload area.
pub struct Reader<'a> {
    bytes: &'a [u8],
    payload: Option<&'a dyn Payload>,
    /// The next external byte vector starts here or later.
    payload_used: usize,
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8], payload: Option<&'a dyn Payload>) -> Self {
        Self { bytes, payload, payload_used: 0 }
    }
    /// Bytes not yet read.
    pub fn remaining(&self) -> usize {
        self.bytes.len()
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], WireError> {
        if n > self.bytes.len() {
            return Err(WireError::Truncated);
        }
        let (head, tail) = self.bytes.split_at(n);
        self.bytes = tail;
        Ok(head)
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N], WireError> {
        let mut out = [0; N];
        out.copy_from_slice(self.take(N)?);
        Ok(out)
    }
    /// A count of elements of `size` wire bytes each, all of which are there.
    fn count(&mut self, size: usize, limit: usize) -> Result<usize, WireError> {
        let n = u32::from_le_bytes(self.array()?) as usize;
        if n > limit {
            return Err(WireError::TooLarge);
        }
        if n.checked_mul(size).is_none_or(|bytes| bytes > self.bytes.len()) {
            return Err(WireError::Truncated);
        }
        Ok(n)
    }
}

fn room<T>(n: usize) -> Result<Vec<T>, WireError> {
    let mut v = Vec::new();
    v.try_reserve_exact(n).map_err(|_| WireError::Memory)?;
    Ok(v)
}

/// One kind of field. `put` fails only for a value over its limit.
trait Field {
    type Value;
    fn put(value: &Self::Value, w: &mut Writer) -> Result<(), WireError>;
    fn get(r: &mut Reader) -> Result<Self::Value, WireError>;
    /// Any value the field can carry, for tests.
    #[cfg(test)]
    fn any(rng: &mut tests::Rng) -> Self::Value;
}

macro_rules! number_field {
    ($name:ident, $t:ty) => {
        struct $name;
        impl Field for $name {
            type Value = $t;
            fn put(value: &$t, w: &mut Writer) -> Result<(), WireError> {
                w.out.extend_from_slice(&value.to_le_bytes());
                Ok(())
            }
            fn get(r: &mut Reader) -> Result<$t, WireError> {
                Ok(<$t>::from_le_bytes(r.array()?))
            }
            #[cfg(test)]
            fn any(rng: &mut tests::Rng) -> $t {
                <$t>::from_le_bytes(rng.array())
            }
        }
    };
}
number_field!(U8, u8);
number_field!(U32, u32);
number_field!(I32, i32);
number_field!(F32, f32);
number_field!(F64, f64);

/// A `usize` of the page: eight bytes on the wire.
struct Size;
impl Field for Size {
    type Value = usize;
    fn put(value: &usize, w: &mut Writer) -> Result<(), WireError> {
        w.out.extend_from_slice(&(*value as u64).to_le_bytes());
        Ok(())
    }
    fn get(r: &mut Reader) -> Result<usize, WireError> {
        usize::try_from(u64::from_le_bytes(r.array()?)).map_err(|_| WireError::TooLarge)
    }
    #[cfg(test)]
    fn any(rng: &mut tests::Rng) -> usize {
        (rng.next() >> rng.below(64)) as usize
    }
}

struct Bool;
impl Field for Bool {
    type Value = bool;
    fn put(value: &bool, w: &mut Writer) -> Result<(), WireError> {
        w.out.push(u8::from(*value));
        Ok(())
    }
    fn get(r: &mut Reader) -> Result<bool, WireError> {
        match r.array::<1>()?[0] {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(WireError::Flag(other)),
        }
    }
    #[cfg(test)]
    fn any(rng: &mut tests::Rng) -> bool {
        rng.below(2) == 1
    }
}

/// A fixed number of values of one field.
struct Array<F, const N: usize>(std::marker::PhantomData<F>);
impl<F: Field, const N: usize> Field for Array<F, N>
where
    F::Value: Copy + Default,
{
    type Value = [F::Value; N];
    fn put(value: &Self::Value, w: &mut Writer) -> Result<(), WireError> {
        value.iter().try_for_each(|v| F::put(v, w))
    }
    fn get(r: &mut Reader) -> Result<Self::Value, WireError> {
        let mut out = [F::Value::default(); N];
        for v in &mut out {
            *v = F::get(r)?;
        }
        Ok(out)
    }
    #[cfg(test)]
    fn any(rng: &mut tests::Rng) -> Self::Value {
        std::array::from_fn(|_| F::any(rng))
    }
}

/// A vector of numbers of `SIZE` wire bytes each.
struct List<F, const SIZE: usize>(std::marker::PhantomData<F>);
impl<F: Field, const SIZE: usize> Field for List<F, SIZE> {
    type Value = Vec<F::Value>;
    fn put(value: &Self::Value, w: &mut Writer) -> Result<(), WireError> {
        if value.len() > MAX_ELEMENTS {
            return Err(WireError::TooLarge);
        }
        w.out.extend_from_slice(&(value.len() as u32).to_le_bytes());
        value.iter().try_for_each(|v| F::put(v, w))
    }
    fn get(r: &mut Reader) -> Result<Self::Value, WireError> {
        let n = r.count(SIZE, MAX_ELEMENTS)?;
        let mut out = room(n)?;
        for _ in 0..n {
            out.push(F::get(r)?);
        }
        Ok(out)
    }
    #[cfg(test)]
    fn any(rng: &mut tests::Rng) -> Self::Value {
        (0..rng.length()).map(|_| F::any(rng)).collect()
    }
}
type Floats = List<F32, 4>;
type Doubles = List<F64, 8>;
type Ints = List<I32, 4>;

/// A string of at most `LIMIT` bytes.
struct Text<const LIMIT: usize>;
impl<const LIMIT: usize> Field for Text<LIMIT> {
    type Value = String;
    fn put(value: &String, w: &mut Writer) -> Result<(), WireError> {
        if value.len() > LIMIT {
            return Err(WireError::TooLarge);
        }
        w.out.extend_from_slice(&(value.len() as u32).to_le_bytes());
        w.out.extend_from_slice(value.as_bytes());
        Ok(())
    }
    fn get(r: &mut Reader) -> Result<String, WireError> {
        let n = r.count(1, LIMIT)?;
        let text = std::str::from_utf8(r.take(n)?).map_err(|_| WireError::Utf8)?;
        let mut out = String::new();
        out.try_reserve_exact(n).map_err(|_| WireError::Memory)?;
        out.push_str(text);
        Ok(out)
    }
    #[cfg(test)]
    fn any(rng: &mut tests::Rng) -> String {
        (0..rng.length()).map(|_| char::from_u32(rng.below(0x250) as u32).unwrap_or('a')).collect()
    }
}
type Source = Text<MAX_SOURCE_BYTES>;
type Name = Text<MAX_NAME_BYTES>;

const INLINE: u8 = 0;
const EXTERNAL: u8 = 1;

/// Buffer or texture data.
struct Blob;
impl Field for Blob {
    type Value = Vec<u8>;
    fn put(value: &Vec<u8>, w: &mut Writer) -> Result<(), WireError> {
        if value.len() > MAX_BLOB_BYTES {
            return Err(WireError::TooLarge);
        }
        match &mut w.payload {
            Some(payload) if value.len() >= EXTERNAL_BYTES => {
                let offset = u32::try_from(payload.len()).map_err(|_| WireError::TooLarge)?;
                w.out.push(EXTERNAL);
                w.out.extend_from_slice(&offset.to_le_bytes());
                w.out.extend_from_slice(&(value.len() as u32).to_le_bytes());
                payload.extend_from_slice(value);
            }
            _ => {
                w.out.push(INLINE);
                w.out.extend_from_slice(&(value.len() as u32).to_le_bytes());
                w.out.extend_from_slice(value);
            }
        }
        Ok(())
    }
    fn get(r: &mut Reader) -> Result<Vec<u8>, WireError> {
        match r.array::<1>()?[0] {
            INLINE => {
                let n = r.count(1, MAX_BLOB_BYTES)?;
                let mut out = room(n)?;
                out.extend_from_slice(r.take(n)?);
                Ok(out)
            }
            EXTERNAL => {
                let offset = u32::from_le_bytes(r.array()?) as usize;
                let n = u32::from_le_bytes(r.array()?) as usize;
                if n > MAX_BLOB_BYTES {
                    return Err(WireError::TooLarge);
                }
                let payload = r.payload.ok_or(WireError::Payload)?;
                let end = offset.checked_add(n).ok_or(WireError::Payload)?;
                if offset < r.payload_used || end > payload.size() {
                    return Err(WireError::Payload);
                }
                let mut out = room(n)?;
                out.resize(n, 0);
                if !payload.copy(offset, &mut out) {
                    return Err(WireError::Payload);
                }
                r.payload_used = end;
                Ok(out)
            }
            other => Err(WireError::Flag(other)),
        }
    }
    #[cfg(test)]
    fn any(rng: &mut tests::Rng) -> Vec<u8> {
        let n = if rng.below(200) == 0 { EXTERNAL_BYTES + rng.below(64) } else { rng.length() };
        (0..n).map(|_| rng.next() as u8).collect()
    }
}

/// An optional field: a presence byte, then the value.
struct Maybe<F>(std::marker::PhantomData<F>);
impl<F: Field> Field for Maybe<F> {
    type Value = Option<F::Value>;
    fn put(value: &Self::Value, w: &mut Writer) -> Result<(), WireError> {
        Bool::put(&value.is_some(), w)?;
        value.iter().try_for_each(|v| F::put(v, w))
    }
    fn get(r: &mut Reader) -> Result<Self::Value, WireError> {
        Ok(if Bool::get(r)? { Some(F::get(r)?) } else { None })
    }
    #[cfg(test)]
    fn any(rng: &mut tests::Rng) -> Self::Value {
        Bool::any(rng).then(|| F::any(rng))
    }
}

struct PixelStore;
impl Field for PixelStore {
    type Value = Unpack;
    fn put(u: &Unpack, w: &mut Writer) -> Result<(), WireError> {
        for v in [u.alignment, u.row_length, u.image_height, u.skip_pixels, u.skip_rows, u.skip_images] {
            U32::put(&v, w)?;
        }
        Bool::put(&u.flip_y, w)?;
        Bool::put(&u.premultiply, w)
    }
    fn get(r: &mut Reader) -> Result<Unpack, WireError> {
        Ok(Unpack {
            alignment: U32::get(r)?,
            row_length: U32::get(r)?,
            image_height: U32::get(r)?,
            skip_pixels: U32::get(r)?,
            skip_rows: U32::get(r)?,
            skip_images: U32::get(r)?,
            flip_y: Bool::get(r)?,
            premultiply: Bool::get(r)?,
        })
    }
    #[cfg(test)]
    fn any(rng: &mut tests::Rng) -> Unpack {
        Unpack {
            alignment: U32::any(rng),
            row_length: U32::any(rng),
            image_height: U32::any(rng),
            skip_pixels: U32::any(rng),
            skip_rows: U32::any(rng),
            skip_images: U32::any(rng),
            flip_y: Bool::any(rng),
            premultiply: Bool::any(rng),
        }
    }
}

/// The table of tags and fields. Encoding matches on every variant, so a new
/// command does not compile until it has a line here.
macro_rules! commands {
    ($($tag:literal $name:ident ( $($field:ident : $kind:ty),* ))*) => {
        fn put_command(command: &Command, w: &mut Writer) -> Result<(), WireError> {
            match command {
                $(commands!(@pattern $name $($field)*) => {
                    w.out.extend_from_slice(&($tag as u16).to_le_bytes());
                    $(<$kind as Field>::put($field, w)?;)*
                })*
            }
            Ok(())
        }
        fn get_command(r: &mut Reader) -> Result<Command, WireError> {
            Ok(match u16::from_le_bytes(r.array()?) {
                $($tag => commands!(@build r $name $($kind),*),)*
                other => return Err(WireError::Tag(other)),
            })
        }
        #[cfg(test)]
        const TAGS: &[u16] = &[$($tag),*];
        /// A command of the given tag with arbitrary contents.
        #[cfg(test)]
        fn any_command(tag: u16, rng: &mut tests::Rng) -> Command {
            match tag {
                $($tag => commands!(@any rng $name $($kind),*),)*
                other => panic!("no command {other}"),
            }
        }
    };
    (@pattern $name:ident) => { Command::$name };
    (@pattern $name:ident $($field:ident)+) => { Command::$name($($field),+) };
    (@build $r:ident $name:ident) => { Command::$name };
    (@build $r:ident $name:ident $($kind:ty),+) => { Command::$name($(<$kind as Field>::get($r)?),+) };
    (@any $rng:ident $name:ident) => { Command::$name };
    (@any $rng:ident $name:ident $($kind:ty),+) => { Command::$name($(<$kind as Field>::any($rng)),+) };
}

commands! {
    1 CreateShader(a: U32)
    2 ShaderSource(a: U32, b: Source)
    3 CompileShader(a: U32)
    4 ShaderStatus(a: U32)
    5 ShaderLog(a: U32)
    6 IsShader(a: U32)
    7 GetShaderSource(a: U32)
    8 DeleteShader(a: U32)
    9 CreateProgram()
    10 AttachShader(a: U32, b: U32)
    11 DetachShader(a: U32, b: U32)
    12 LinkProgram(a: U32)
    13 ValidateProgram(a: U32)
    14 ProgramValidationStatus(a: U32)
    15 ProgramStatus(a: U32)
    16 ProgramLog(a: U32)
    17 IsProgram(a: U32)
    18 UseProgram(a: U32)
    19 DeleteProgram(a: U32)
    20 AttribLocation(a: U32, b: Name)
    21 BindAttrib(a: U32, b: U32, c: Name)
    22 UniformLocation(a: U32, b: Name)
    23 Uniform(a: I32, b: U32, c: Floats)
    24 Matrix(a: I32, b: U32, c: Bool, d: Floats)
    25 UniformV(a: I32, b: U32, c: U32, d: Doubles)
    26 MatrixV(a: I32, b: U8, c: U8, d: Bool, e: Floats)
    27 CreateVertexArray()
    28 BindVertexArray(a: U32)
    29 DeleteVertexArray(a: U32)
    30 IsVertexArray(a: U32)
    31 CreateBuffer()
    32 BindBuffer(a: U32, b: U32)
    33 BufferData(a: U32, b: Blob)
    34 BufferSize(a: U32, b: Size)
    35 BufferSubData(a: U32, b: Size, c: Blob)
    36 DeleteBuffer(a: U32)
    37 AttribPointer(a: U32, b: U32, c: U32, d: Bool, e: U32, f: Size)
    38 EnableAttrib(a: U32, b: Bool)
    39 Attrib(a: U32, b: Array<F32, 4>)
    40 Viewport(a: I32, b: I32, c: U32, d: U32)
    41 Scissor(a: I32, b: I32, c: U32, d: U32)
    42 EnableScissor(a: Bool)
    43 EnableDepth(a: Bool)
    44 EnableBlend(a: Bool)
    45 BlendFunc(a: U32, b: U32, c: U32, d: U32)
    46 BlendEquation(a: U32, b: U32)
    47 BlendColor(a: Array<F32, 4>)
    48 DepthMask(a: Bool)
    49 DepthFunc(a: U32)
    50 FrontFace(a: U32)
    51 ColorMask(a: Array<Bool, 4>)
    52 ClearColor(a: Array<F32, 4>)
    53 ClearDepth(a: F32)
    54 Clear(a: U32)
    55 AttribDivisor(a: U32, b: U32)
    56 DrawArraysInstanced(a: U32, b: U32, c: U32, d: U32)
    57 DrawElementsInstanced(a: U32, b: U32, c: U32, d: Size, e: U32)
    58 DrawArrays(a: U32, b: U32, c: U32)
    59 DrawElements(a: U32, b: U32, c: U32, d: Size)
    60 ReadPixels(a: I32, b: I32, c: U32, d: U32)
    61 ReadPixelsWide(a: I32, b: I32, c: U32, d: U32)
    62 ReadKind()
    63 BlitFramebuffer(a: Array<I32, 4>, b: Array<I32, 4>, c: U32, d: U32)
    64 ReadBuffer(a: U32)
    65 DrawBuffers(a: U32, b: Array<U32, 4>)
    66 DrawBufferAt(a: U32)
    67 FramebufferTextureLayer(a: U32, b: U32, c: U32, d: I32, e: I32)
    68 RenderbufferMultisample(a: U32, b: U32, c: U32, d: U32, e: U32)
    69 BufferSelection(a: Bool)
    70 Width()
    71 Height()
    72 ReadWidth()
    73 ReadHeight()
    74 CreateFramebuffer()
    75 BindFramebuffer(a: U32, b: U32)
    76 DeleteFramebuffer(a: U32)
    77 CheckFramebuffer(a: U32)
    78 FramebufferTexture(a: U32, b: U32, c: U32, d: U32, e: I32)
    79 FramebufferRenderbuffer(a: U32, b: U32, c: U32, d: U32)
    80 FramebufferAttachment(a: U32, b: U32, c: U32)
    81 FramebufferBits(a: U32)
    82 CreateRenderbuffer()
    83 BindRenderbuffer(a: U32, b: U32)
    84 DeleteRenderbuffer(a: U32)
    85 RenderbufferStorage(a: U32, b: U32, c: U32, d: U32)
    86 RenderbufferParameter(a: U32, b: U32)
    87 ActiveAttribs(a: U32)
    88 ActiveUniforms(a: U32)
    89 GetUniform(a: U32, b: I32)
    90 UniformI(a: I32, b: Ints)
    91 CreateTexture()
    92 ActiveTexture(a: U32)
    93 BindTexture(a: U32, b: U32)
    94 DeleteTexture(a: U32)
    95 TexParameter(a: U32, b: U32, c: I32)
    96 GetTexParameter(a: U32, b: U32)
    97 TexImage(a: U32, b: I32, c: U32, d: U32, e: U32, f: I32, g: U32, h: U32, i: Maybe<Blob>)
    98 TexSubImage(a: U32, b: I32, c: I32, d: I32, e: U32, f: U32, g: U32, h: U32, i: Blob)
    99 TexImageX(a: U32, b: I32, c: U32, d: I32, e: I32, f: I32, g: I32, h: U32, i: U32, j: Maybe<Blob>, k: PixelStore)
    100 TexSubImageX(a: U32, b: I32, c: I32, d: I32, e: I32, f: I32, g: I32, h: I32, i: U32, j: U32, k: Blob, l: PixelStore)
    101 TexImageDom(a: U32, b: I32, c: U32, d: U32, e: U32, f: U32, g: U32, h: U32, i: Blob, j: Bool, k: Bool)
    102 TexSubImageDom(a: U32, b: I32, c: I32, d: I32, e: I32, f: U32, g: U32, h: U32, i: U32, j: U32, k: Blob, l: Bool, m: Bool)
    103 TexStorage(a: U32, b: I32, c: U32, d: I32, e: I32, f: I32)
    104 CopyTexImage(a: U32, b: I32, c: U32, d: I32, e: I32, f: I32, g: I32, h: I32)
    105 CopyTexSubImage(a: U32, b: I32, c: I32, d: I32, e: I32, f: I32, g: I32, h: I32, i: I32)
    106 GenerateMipmap(a: U32)
    107 EnableCull(a: Bool)
    108 CullFace(a: U32)
    109 EnablePolygonOffset(a: Bool)
    110 PolygonOffset(a: F64, b: F64)
    111 DepthRange(a: F64, b: F64)
    112 EnableStencil(a: Bool)
    113 StencilState(a: Array<U32, 14>)
    114 ClearStencil(a: I32)
    115 FeedbackVaryings(a: U32, b: Name, c: U32)
    116 FeedbackVarying(a: U32, b: U32)
    117 FeedbackVaryingCount(a: U32)
    118 CreateFeedback()
    119 DeleteFeedback(a: U32)
    120 BindFeedback(a: U32)
    121 BeginFeedback(a: U32)
    122 EndFeedback()
    123 PauseFeedback(a: Bool)
    124 FeedbackPrimitives()
    125 RasterizerDiscard(a: Bool)
    126 BindBufferRange(a: U32, b: U32, c: U32, d: F64, e: F64)
    127 IndexedParameter(a: U32, b: U32)
    128 UniformBlockCount(a: U32)
    129 UniformBlockIndex(a: U32, b: Name)
    130 UniformBlockName(a: U32, b: U32)
    131 UniformBlockParameter(a: U32, b: U32, c: U32)
    132 UniformBlockBinding(a: U32, b: U32, c: U32)
    133 UniformIndices(a: U32, b: Name)
    134 ActiveUniformsParameter(a: U32, b: Doubles, c: U32)
    135 SamplesPassed()
    136 CreateSampler()
    137 DeleteSampler(a: U32)
    138 BindSampler(a: U32, b: U32)
    139 SamplerParameter(a: U32, b: U32, c: F64)
    140 GetSamplerParameter(a: U32, b: U32)
    141 EnableExtension(a: Name)
    142 AttribIPointer(a: U32, b: U32, c: U32, d: U32, e: Size)
    143 AttribI(a: U32, b: Array<U32, 4>, c: Bool)
    144 FragDataLocation(a: U32, b: Name)
    145 ClearBuffer(a: U32, b: I32, c: F64, d: Array<F64, 4>, e: U8)
    146 CopyBufferSubData(a: U32, b: U32, c: F64, d: F64, e: F64)
    147 GetBufferSubData(a: U32, b: F64, c: F64)
    148 TexParameterF(a: U32, b: U32, c: F64)
}

fn encode_into(command: &Command, out: &mut Vec<u8>, payload: Option<&mut Vec<u8>>) -> Result<(), WireError> {
    let start = out.len();
    let area = payload.as_ref().map(|p| p.len());
    let mut w = Writer { out, payload };
    let result = put_command(command, &mut w);
    if result.is_err() {
        w.out.truncate(start);
        if let (Some(p), Some(len)) = (w.payload, area) {
            p.truncate(len);
        }
    }
    result
}

/// Appends `command` with everything inline. A command with a value over its
/// limit is an error and leaves `out` as it was.
pub fn encode(command: &Command, out: &mut Vec<u8>) -> Result<(), WireError> {
    encode_into(command, out, None)
}

/// As [`encode`], with long byte vectors appended to `payload`.
pub fn encode_external(command: &Command, out: &mut Vec<u8>, payload: &mut Vec<u8>) -> Result<(), WireError> {
    encode_into(command, out, Some(payload))
}

/// Reads one command. After an error the reader's position means nothing.
pub fn decode(reader: &mut Reader) -> Result<Command, WireError> {
    get_command(reader)
}

/// Collects commands into a batch.
#[derive(Debug, Default)]
pub struct BatchWriter {
    bytes: Vec<u8>,
    payload: Vec<u8>,
    count: u32,
}

impl BatchWriter {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }
    /// Command and payload bytes held.
    pub fn len(&self) -> usize {
        self.bytes.len() + self.payload.len()
    }
    /// Adds a command. `TooLarge` with the batch not empty may only mean that
    /// the batch is full: finish it and push again.
    pub fn push(&mut self, command: &Command) -> Result<(), WireError> {
        if self.count >= MAX_COMMANDS {
            return Err(WireError::TooLarge);
        }
        if self.bytes.is_empty() {
            self.bytes.resize(HEADER_BYTES, 0);
        }
        let (start, area) = (self.bytes.len(), self.payload.len());
        encode_external(command, &mut self.bytes, &mut self.payload)?;
        // A payload area that holds two of the largest vectors is enough.
        if self.bytes.len() > MAX_BATCH_BYTES || self.payload.len() > 2 * MAX_BLOB_BYTES {
            self.bytes.truncate(start);
            self.payload.truncate(area);
            return Err(WireError::TooLarge);
        }
        self.count += 1;
        Ok(())
    }
    /// The batch and its payload area; the writer is left empty.
    pub fn finish(&mut self) -> (Vec<u8>, Vec<u8>) {
        let mut bytes = std::mem::take(&mut self.bytes);
        bytes.resize(bytes.len().max(HEADER_BYTES), 0);
        let total = bytes.len() as u32;
        bytes[..4].copy_from_slice(&MAGIC);
        bytes[4..6].copy_from_slice(&VERSION.to_le_bytes());
        bytes[6..8].fill(0);
        bytes[8..12].copy_from_slice(&std::mem::take(&mut self.count).to_le_bytes());
        bytes[12..16].copy_from_slice(&total.to_le_bytes());
        (bytes, std::mem::take(&mut self.payload))
    }
}

/// The commands of a batch, decoded one at a time. The first error ends it.
pub struct Batch<'a> {
    reader: Reader<'a>,
    left: u32,
    failed: bool,
}

impl<'a> Batch<'a> {
    pub fn new(bytes: &'a [u8], payload: Option<&'a dyn Payload>) -> Result<Self, WireError> {
        if bytes.len() > MAX_BATCH_BYTES {
            return Err(WireError::TooLarge);
        }
        let mut reader = Reader::new(bytes, payload);
        let magic: [u8; 4] = reader.array()?;
        let version = u16::from_le_bytes(reader.array()?);
        let zero: [u8; 2] = reader.array()?;
        let count = u32::from_le_bytes(reader.array()?);
        let total = u32::from_le_bytes(reader.array()?);
        // No command is shorter than its tag.
        if magic != MAGIC || version != VERSION || zero != [0; 2] || total as usize != bytes.len() || count > MAX_COMMANDS || count as usize * 2 > reader.remaining() {
            return Err(WireError::Header);
        }
        Ok(Self { reader, left: count, failed: false })
    }
}

impl Iterator for Batch<'_> {
    type Item = Result<Command, WireError>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.failed {
            return None;
        }
        let result = if self.left == 0 {
            if self.reader.remaining() == 0 {
                return None;
            }
            Err(WireError::Header)
        } else {
            self.left -= 1;
            decode(&mut self.reader)
        };
        self.failed = result.is_err();
        Some(result)
    }
}

#[cfg(test)]
#[path = "wire_tests.rs"]
pub(crate) mod tests;
