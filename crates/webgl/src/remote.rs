//! The remote mode of a [`Context`] (see [`crate::device`]): the calls into the
//! device, and client pixels turned into what an upload takes.
use std::borrow::Cow;
use std::ops::Range;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};

use super::*;
use crate::device::{Device, DeviceResult, Image, Lost, Pixels};
use crate::format::{Format, Kind, Layout};

/// Entries of the highest-index cache before it starts over.
const MAX_INDEX_RANGES: usize = 256;

/// What a range of the element buffer was found to hold.
#[derive(Clone, Copy, Debug)]
pub(crate) struct IndexRange {
    /// Highest index, primitive restart excluded.
    pub max: Option<u32>,
    /// Vertices of the draw once primitive restart has cut it into independent
    /// primitives (WebGL 2), else the index count.
    pub vertices: usize,
}
/// (buffer, content version, index type, offset, count, mode).
pub(crate) type IndexKey = (u32, u64, u32, usize, u32, u32);

/// Vertices a restart segment of `n` indices expands to.
fn expanded(mode: u32, n: usize) -> usize {
    match mode {
        gl::POINTS => n,
        gl::LINES => n / 2 * 2,
        gl::LINE_STRIP => 2 * n.saturating_sub(1),
        gl::LINE_LOOP => 2 * n.saturating_sub(1) + if n > 2 { 2 } else { 0 },
        gl::TRIANGLES => n / 3 * 3,
        _ => 3 * n.saturating_sub(2),
    }
}

impl Context {
    /// A context whose pixels live in `device`.
    #[allow(dead_code)]
    pub(crate) fn new_remote(width: u32, height: u32, webgl2: bool, device: Box<dyn Device>) -> Result<Self> {
        dimensions(width, height)?;
        let mut context = Self::blank(width, height);
        if webgl2 {
            context.max_glsl_version = 300;
            context.context_version = 2;
        }
        context.remote = true;
        context.translate_shaders = true;
        context.float_blend = device.float_blend();
        context.device = std::sync::Mutex::new(Some(device));
        context.device_call(|d, cx| d.drawing_buffer(cx))?;
        Ok(context)
    }
    /// The device gave up: every command fails from now on.
    pub fn is_lost(&self) -> bool {
        self.lost.get().is_some()
    }
    pub(crate) fn alive(&self) -> Result<()> {
        if self.is_lost() {
            return Err(Error::ContextLost);
        }
        Ok(())
    }
    /// Calls the device with the context by reference: the box is out of its
    /// field meanwhile. A failure, or a panic, loses the context.
    pub(crate) fn device_call<T>(&self, call: impl FnOnce(&mut dyn Device, &Context) -> DeviceResult<T>) -> Result<T> {
        self.alive()?;
        let slot = || self.device.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut device = slot().take().ok_or(Error::ContextLost)?;
        let result = catch_unwind(AssertUnwindSafe(|| call(device.as_mut(), self)));
        *slot() = Some(device);
        match result {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(why)) => Err(self.lose(why)),
            Err(panic) => {
                self.lose(Lost::Refused);
                resume_unwind(panic)
            }
        }
    }
    pub(super) fn release(&self, resource: device::Resource) -> Result<()> {
        if self.remote {
            self.device_call(|d, _| d.release(resource))?;
        }
        Ok(())
    }
    fn lose(&self, why: Lost) -> Error {
        let _ = self.lost.set(why);
        Error::ContextLost
    }
    /// A read-back of exactly `len` bytes.
    pub(crate) fn device_bytes(&self, len: usize, call: impl FnOnce(&mut dyn Device, &Context) -> DeviceResult<Vec<u8>>) -> Result<Vec<u8>> {
        if len == 0 {
            self.alive()?;
            return Ok(Vec::new());
        }
        let bytes = self.device_call(call)?;
        if bytes.len() != len {
            return Err(self.lose(Lost::Refused));
        }
        Ok(bytes)
    }
    /// The default drawing buffer changed: the device allocates and clears it.
    pub(crate) fn remote_drawing_buffer(&self) {
        // A failure is kept as the lost state.
        let _ = self.device_call(|d, cx| d.drawing_buffer(cx));
    }

    // ------------------------------------------------------------------ buffers
    /// Bytes `range` (inside the buffer) as they are now: transform feedback
    /// that ran in the device left our copy behind.
    pub(crate) fn buffer_bytes_of(&self, id: u32, range: Range<usize>) -> Result<Cow<'_, [u8]>> {
        if self.gpu_written.contains(&id) {
            let len = range.len();
            return Ok(Cow::Owned(self.device_bytes(len, |d, cx| d.feedback(cx, id, range))?));
        }
        Ok(Cow::Borrowed(&self.buffers[&id].bytes[range]))
    }
    /// The contents of buffer `id` changed.
    pub(crate) fn buffer_changed(&mut self, id: u32) {
        self.buffer_version += 1;
        if let Some(b) = self.buffers.get_mut(&id) {
            Arc::make_mut(b).version = self.buffer_version;
        }
    }
    /// Highest index and vertex count of a validated element range.
    pub(crate) fn index_range(&mut self, mode: u32, count: u32, kind: u32, offset: usize) -> Result<IndexRange> {
        let id = self.element_buffer;
        let size = match kind {
            gl::UNSIGNED_BYTE => 1,
            gl::UNSIGNED_SHORT => 2,
            _ => 4,
        };
        let webgl2 = self.context_version == 2;
        let key = (id, self.buffers[&id].version, kind, offset, count, if webgl2 { mode } else { 0 });
        if let Some(found) = self.index_ranges.get(&key) {
            return Ok(*found);
        }
        let bytes = self.buffer_bytes_of(id, offset..offset + count as usize * size)?;
        let restart = webgl2.then_some(u32::MAX >> (32 - 8 * size));
        let mut found = IndexRange { max: None, vertices: 0 };
        let mut segment = 0;
        for chunk in bytes.chunks_exact(size) {
            let mut word = [0u8; 4];
            word[..size].copy_from_slice(chunk);
            let index = u32::from_le_bytes(word);
            if Some(index) == restart {
                found.vertices += expanded(mode, segment);
                segment = 0;
                continue;
            }
            found.max = found.max.max(Some(index));
            segment += 1;
        }
        found.vertices += if webgl2 { expanded(mode, segment) } else { segment };
        if self.index_ranges.len() >= MAX_INDEX_RANGES {
            self.index_ranges.clear();
        }
        self.index_ranges.insert(key, found);
        Ok(found)
    }

    // ------------------------------------------------------------------ uploads
    pub(super) fn wants_data(&self) -> bool {
        self.device.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref().is_none_or(|d| d.wants_data())
    }
    /// Whether the page may be offered `OES_texture_float_linear`: not every
    /// GPU of a phone filters 32-bit float textures.
    pub fn float_linear(&self) -> bool {
        self.device.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref().is_none_or(|d| d.float_linear())
    }
    /// Whether the page may be offered `EXT_float_blend`.
    pub fn float_blend(&self) -> bool {
        self.float_blend
    }
    /// An upload without bytes, for a device that wants none.
    fn no_data(fmt: &Format) -> Pixels {
        let (_, format, ty) = device::storage(fmt);
        Pixels { format, ty, bytes: Vec::new() }
    }
    /// Whether the device can hold a level of this size.
    pub(crate) fn device_holds(&self, at: Image, l: &texture::Level) -> bool {
        let target = self.textures.get(&at.texture).map_or(0, |t| t.target);
        let (side, deep) = match target {
            gl::TEXTURE_3D => (texture::MAX_3D, texture::MAX_3D),
            gl::TEXTURE_2D_ARRAY => (MAX_DIMENSION, texture::MAX_LAYERS),
            _ => (MAX_DIMENSION, 1),
        };
        at.level < 32 - side.leading_zeros() && l.w <= side && l.h <= side && l.d <= deep
    }
    /// Sends a level just stored. Sizes beyond what any draw could use (the
    /// software path keeps them) stay in the state only.
    pub(crate) fn device_level(&mut self, at: Image, data: Option<Pixels>) -> Result<()> {
        let Some(l) = self.textures.get(&at.texture).and_then(|t| t.level(at.face as usize, at.level)) else { return Ok(()) };
        if !self.device_holds(at, l) {
            return Ok(());
        }
        self.device_call(|d, cx| d.tex_level(cx, at, data))
    }
}

/// The (format, type) client bytes can be sent in unchanged, if they can.
fn direct(fmt: &Format, format: u32, ty: u32) -> Option<(u32, u32)> {
    let (_, store_format, store_type) = device::storage(fmt);
    if device::unsized_format(fmt.internal) {
        if format != fmt.internal {
            return None;
        }
        if fmt.float {
            let client = if fmt.bits[0] == 16 { gl::HALF_FLOAT_OES } else { gl::FLOAT };
            return (ty == client).then_some((store_format, store_type));
        }
        return (ty == store_type).then_some((format, ty));
    }
    crate::format::resolve(fmt.internal, format, ty, true).is_ok().then_some((format, ty))
}

impl Context {
    /// Client data as an upload, after `check_client`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn client_pixels(&self, w: u32, h: u32, d: u32, format: u32, ty: u32, fmt: &Format, data: &[u8], unpack: &Unpack) -> Result<Pixels> {
        if !self.wants_data() {
            return Ok(Self::no_data(fmt));
        }
        // (Alpha alone has nothing to multiply; its client bytes go as they are.)
        let premultiply = unpack.premultiply && fmt.kind == Kind::Float && fmt.layout != Layout::Alpha;
        let Some((format_out, type_out)) = direct(fmt, format, ty).filter(|_| !premultiply) else {
            return Ok(encode(fmt, &self.decode(w, h, d, format, ty, fmt, Some(data), unpack)?));
        };
        let (bpp, row, image, _) = texture::image_layout(w, h, d, format, ty, unpack);
        let start = unpack.skip_images as usize * image + unpack.skip_rows as usize * row + unpack.skip_pixels as usize * bpp;
        let line = w as usize * bpp;
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(line * h as usize * d as usize).map_err(|_| Error::OutOfMemory)?;
        for z in 0..d as usize {
            for y in 0..h as usize {
                let sy = if unpack.flip_y { h as usize - 1 - y } else { y };
                let at = start + z * image + sy * row;
                bytes.extend_from_slice(&data[at..at + line]);
            }
        }
        Ok(Pixels { format: format_out, ty: type_out, bytes })
    }
    /// A DOM source (straight RGBA8, top row first) as an upload.
    pub(crate) fn dom_pixels(&self, w: u32, h: u32, d: u32, fmt: &Format, rgba: &[u8], unpack: &Unpack) -> Result<Pixels> {
        if !self.wants_data() {
            return Ok(Self::no_data(fmt));
        }
        let (_, format, ty) = device::storage(fmt);
        let bytes_per = match format {
            gl::RGBA => 4,
            gl::RGB => 3,
            _ => 0,
        };
        let unchanged = !unpack.premultiply && ty == gl::UNSIGNED_BYTE && bytes_per != 0 && fmt.kind == Kind::Float && !fmt.float && !fmt.signed;
        if !unchanged {
            return Ok(encode(fmt, &self.decode_rgba8(w, h, d, fmt, rgba, unpack)?));
        }
        let (w, h, d) = (w as usize, h as usize, d as usize);
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(w * h * d * bytes_per).map_err(|_| Error::OutOfMemory)?;
        for z in 0..d {
            for y in 0..h {
                let sy = if unpack.flip_y { h - 1 - y } else { y };
                let line = &rgba[(z * h + sy) * w * 4..][..w * 4];
                if bytes_per == 4 {
                    bytes.extend_from_slice(line);
                } else {
                    line.chunks_exact(4).for_each(|p| bytes.extend_from_slice(&p[..3]));
                }
            }
        }
        Ok(Pixels { format, ty, bytes })
    }
}

/// Canonical texels as the storage (format, type) of `fmt` takes them.
pub(super) fn encode(fmt: &Format, texels: &[[u32; 4]]) -> Pixels {
    let (_, format, ty) = device::storage(fmt);
    let channels: &[usize] = match fmt.layout {
        Layout::Red | Layout::Luminance | Layout::Depth | Layout::DepthStencil => &[0],
        Layout::Alpha => &[3],
        Layout::Rg => &[0, 1],
        Layout::LuminanceAlpha => &[0, 3],
        Layout::Rgb => &[0, 1, 2],
        Layout::Rgba => &[0, 1, 2, 3],
    };
    let integer = matches!(fmt.kind, Kind::Int | Kind::Uint);
    let unit = |c: u32, max: u32| (clamp(f32::from_bits(c)) * max as f32).round() as u32;
    let signed = |c: u32| {
        let v = f32::from_bits(c);
        (if v.is_nan() { 0. } else { v.clamp(-1., 1.) } * 127.).round() as i8 as u8
    };
    let mut bytes = Vec::with_capacity(texels.len() * crate::format::pixel_bytes(format, ty));
    for t in texels {
        // A packed word of channels of `bits` each, first channel highest.
        let pack = |bits: &[u32]| bits.iter().enumerate().fold(0u32, |word, (c, &b)| (word << b) | unit(t[c], (1 << b) - 1));
        match ty {
            gl::UNSIGNED_SHORT_5_6_5 => bytes.extend_from_slice(&(pack(&[5, 6, 5]) as u16).to_le_bytes()),
            gl::UNSIGNED_SHORT_4_4_4_4 => bytes.extend_from_slice(&(pack(&[4, 4, 4, 4]) as u16).to_le_bytes()),
            gl::UNSIGNED_SHORT_5_5_5_1 => bytes.extend_from_slice(&(pack(&[5, 5, 5, 1]) as u16).to_le_bytes()),
            gl::UNSIGNED_INT_2_10_10_10_REV => {
                // (A DOM source may leave more in a channel than it has bits.)
                let part = |c: usize, max: u32| if integer { t[c].min(max) } else { unit(t[c], max) };
                let word = part(0, 1023) | part(1, 1023) << 10 | part(2, 1023) << 20 | part(3, 3) << 30;
                bytes.extend_from_slice(&word.to_le_bytes());
            }
            gl::UNSIGNED_INT_24_8 => {
                let depth = (clamp(f32::from_bits(t[0])) as f64 * 16777215.).round() as u32;
                bytes.extend_from_slice(&(depth << 8 | (t[1] & 255)).to_le_bytes());
            }
            gl::FLOAT_32_UNSIGNED_INT_24_8_REV => {
                bytes.extend_from_slice(&t[0].to_le_bytes());
                bytes.extend_from_slice(&(t[1] & 255).to_le_bytes());
            }
            _ => {
                for &c in channels {
                    let v = t[c];
                    match ty {
                        gl::UNSIGNED_BYTE => bytes.push(if integer { v as u8 } else { unit(v, 255) as u8 }),
                        gl::BYTE => bytes.push(if integer { v as u8 } else { signed(v) }),
                        gl::UNSIGNED_SHORT if fmt.kind == Kind::Depth => bytes.extend_from_slice(&(unit(v, 65535) as u16).to_le_bytes()),
                        gl::UNSIGNED_SHORT | gl::SHORT => bytes.extend_from_slice(&(v as u16).to_le_bytes()),
                        gl::HALF_FLOAT => bytes.extend_from_slice(&glsl::builtins::f32_to_half(f32::from_bits(v)).to_le_bytes()),
                        gl::UNSIGNED_INT if fmt.kind == Kind::Depth => {
                            let depth = (clamp(f32::from_bits(v)) as f64 * u32::MAX as f64).round() as u32;
                            bytes.extend_from_slice(&depth.to_le_bytes());
                        }
                        _ => bytes.extend_from_slice(&v.to_le_bytes()),
                    }
                }
            }
        }
    }
    Pixels { format, ty, bytes }
}
