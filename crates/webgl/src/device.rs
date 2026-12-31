//! The seam between the state machine and a rasteriser that keeps the pixels
//! itself (a GPU).
//!
//! A [`Context`] with a device is *remote*: it checks every command exactly as
//! the software path does and answers every query from its own state, but its
//! textures, renderbuffers and drawing buffer hold sizes and formats only, and
//! the work itself is handed to the device once the command is valid. Buffer
//! objects keep their bytes on both sides: index ranges are checked against
//! them before a draw.
//!
//! A device is called with the context by reference and reads the state it
//! needs from there. It never changes GL state the page can see. Every method
//! is called after validation, so a device may rely on:
//! - live object ids (except at release), levels that are allocated;
//! - a complete draw framebuffer for draws and clears, a complete read
//!   framebuffer for copies, blits and reads;
//! - vertex and index ranges inside their buffers.
//!
//! `Context` also promises:
//! - at `draw` with transform feedback active, `Feedback::written` still holds
//!   the bytes written *before* that draw (it is advanced once the draw returns);
//! - `drawing_buffer` follows every change of the drawing buffer's size or
//!   channels, and every present of a buffer that is not preserved and was
//!   drawn into (it clears);
//! - while feedback is active and not paused, `draw` is never an indexed one,
//!   never has another mode than the feedback's primitive mode (no strips, fans
//!   or loops) and never uses another program (GLES 3.0 §2.15.2). A remote
//!   context refuses those with INVALID_OPERATION; the software path does not.
//!
//! New storage must read as zero (alpha one where the format has none) until
//! written: never as whatever the memory held before.
use super::*;

/// The device gave up (lost context, driver error, timeout). The context is
/// lost: every later command fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lost {
    /// The driver reported a reset or a lost context.
    Reset,
    /// The driver ran out of memory.
    Memory,
    /// The driver refused something that must be valid (our fault or its own).
    Refused,
    /// Work did not finish in time.
    Timeout,
}
pub type DeviceResult<T = ()> = std::result::Result<T, Lost>;

/// Texels for one level or region: rows bottom to top as GL takes them, tightly
/// packed (alignment 1), with flips and premultiplication already applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pixels {
    /// `format` and `type` of a GLES 3.0 upload valid for the level's format.
    pub format: u32,
    pub ty: u32,
    pub bytes: Vec<u8>,
}

/// One draw call, validated. `index` is (type, byte offset) into the bound
/// element buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DrawCall {
    pub mode: u32,
    pub first: u32,
    pub count: u32,
    pub index: Option<(u32, usize)>,
    pub instances: u32,
}

/// Where a texture image lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Image {
    pub texture: u32,
    pub face: u32,
    pub level: u32,
}

/// Whether an internal format is one of WebGL 1's unsized ones.
pub(crate) fn unsized_format(internal: u32) -> bool {
    matches!(internal, gl::RGBA | gl::RGB | gl::LUMINANCE_ALPHA | gl::LUMINANCE | gl::ALPHA)
}

/// The GLES 3.0 (internal format, format, type) that holds a level of `fmt`.
/// The device allocates with it, and converted uploads use this format and
/// type; an upload of client bytes may use another pair GLES allows for the
/// internal format.
///
/// Unsized formats of bytes and packed shorts stay unsized. WebGL 1 float
/// textures (OES_texture_float, OES_texture_half_float) have no unsized form
/// in GLES 3.0 and take a sized one; LUMINANCE, ALPHA and LUMINANCE_ALPHA are
/// then held as red and red-green, and the device sets the texture swizzle:
/// LUMINANCE (R, R, R, 1), ALPHA (0, 0, 0, R), LUMINANCE_ALPHA (R, R, R, G).
pub(crate) fn storage(fmt: &crate::format::Format) -> (u32, u32, u32) {
    use crate::format::{Kind, Layout};
    let internal = fmt.internal;
    if unsized_format(internal) {
        if fmt.float {
            let half = fmt.bits[0] == 16;
            let ty = if half { gl::HALF_FLOAT } else { gl::FLOAT };
            let (sized, format) = match fmt.layout {
                Layout::Rgba => (if half { gl::RGBA16F } else { gl::RGBA32F }, gl::RGBA),
                Layout::Rgb => (if half { gl::RGB16F } else { gl::RGB32F }, gl::RGB),
                Layout::LuminanceAlpha => (if half { gl::RG16F } else { gl::RG32F }, gl::RG),
                _ => (if half { gl::R16F } else { gl::R32F }, gl::RED),
            };
            return (sized, format, ty);
        }
        let ty = match fmt.bits {
            [5, 6, 5, _] => gl::UNSIGNED_SHORT_5_6_5,
            [4, 4, 4, 4] => gl::UNSIGNED_SHORT_4_4_4_4,
            [5, 5, 5, 1] => gl::UNSIGNED_SHORT_5_5_5_1,
            _ => gl::UNSIGNED_BYTE,
        };
        return (internal, internal, ty);
    }
    let ty = match internal {
        gl::RGB565 => gl::UNSIGNED_SHORT_5_6_5,
        gl::RGBA4 => gl::UNSIGNED_SHORT_4_4_4_4,
        gl::RGB5_A1 => gl::UNSIGNED_SHORT_5_5_5_1,
        gl::RGB10_A2 | gl::RGB10_A2UI => gl::UNSIGNED_INT_2_10_10_10_REV,
        gl::DEPTH24_STENCIL8 => gl::UNSIGNED_INT_24_8,
        gl::DEPTH32F_STENCIL8 => gl::FLOAT_32_UNSIGNED_INT_24_8_REV,
        gl::DEPTH_COMPONENT16 => gl::UNSIGNED_SHORT,
        gl::DEPTH_COMPONENT24 => gl::UNSIGNED_INT,
        _ => match (fmt.kind, fmt.bits[0]) {
            (Kind::Uint, 8) => gl::UNSIGNED_BYTE,
            (Kind::Int, 8) => gl::BYTE,
            (Kind::Uint, 16) => gl::UNSIGNED_SHORT,
            (Kind::Int, 16) => gl::SHORT,
            (Kind::Uint, _) => gl::UNSIGNED_INT,
            (Kind::Int, _) => gl::INT,
            // R11F_G11F_B10F and RGB9_E5 are filled from full floats.
            _ if fmt.float && fmt.bits[0] == 16 => gl::HALF_FLOAT,
            _ if fmt.float => gl::FLOAT,
            _ if fmt.signed => gl::BYTE,
            _ => gl::UNSIGNED_BYTE,
        },
    };
    (internal, crate::format::client_format(fmt), ty)
}

#[cfg(test)]
mod storage_tests {
    use super::*;

    /// Every format a level can have, the float ones of WebGL 1 included.
    #[test]
    fn every_format_has_a_storage_gles_takes() {
        let mut seen = 0;
        for internal in crate::rule_tests::formats() {
            let Some(fmt) = crate::format::sized(internal) else { continue };
            let (sized, format, ty) = storage(&fmt);
            assert_eq!(sized, internal);
            assert_eq!(crate::format::resolve(sized, format, ty, true), Ok(fmt), "{internal:#x}");
            seen += 1;
        }
        assert!(seen > 50, "{seen}");
        for format in [gl::RGBA, gl::RGB, gl::LUMINANCE_ALPHA, gl::LUMINANCE, gl::ALPHA] {
            for ty in [gl::UNSIGNED_BYTE, gl::UNSIGNED_SHORT_5_6_5, gl::UNSIGNED_SHORT_4_4_4_4, gl::UNSIGNED_SHORT_5_5_5_1] {
                let Ok(fmt) = crate::format::resolve(format, format, ty, false) else { continue };
                assert_eq!(storage(&fmt), (format, format, ty));
            }
            for (ty, half) in [(gl::FLOAT, false), (gl::HALF_FLOAT_OES, true)] {
                let mut c = Context::new(1, 1).unwrap();
                c.enable_extension("OES_texture_float");
                c.enable_extension("OES_texture_half_float");
                let t = c.create_texture();
                c.bind_texture(gl::TEXTURE_2D, t).unwrap();
                c.tex_image_2d(gl::TEXTURE_2D, 0, format, 1, 1, 0, format, ty, None).unwrap();
                let fmt = c.textures[&t].level(0, 0).unwrap().fmt;
                let (sized, client, store) = storage(&fmt);
                assert_eq!(store, if half { gl::HALF_FLOAT } else { gl::FLOAT });
                assert!(crate::format::resolve(sized, client, store, true).is_ok(), "{format:#x} {ty:#x}");
            }
        }
    }
}

/// The last context reference to a resource went away. A new link replaces
/// a program's old executable while keeping the same WebGL name.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Resource {
    Buffer(u32),
    Texture(u32),
    Renderbuffer(u32),
    Program(u32),
}

#[allow(dead_code)]
pub(crate) trait Device: std::fmt::Debug + Send + Sync {
    /// False: uploads are not converted, and `tex_level` and `tex_region` get
    /// [`Pixels`] with their format and type but no bytes (the checks are still
    /// made). For a proxy that sends the page's commands elsewhere.
    fn wants_data(&self) -> bool {
        true
    }
    /// Whether 32-bit float textures can be filtered: what lacks it must not
    /// be offered `OES_texture_float_linear`.
    fn float_linear(&self) -> bool {
        true
    }
    /// Whether 32-bit float images can be blended into: what lacks it must not
    /// be offered `EXT_float_blend`, and such draws are refused before it.
    fn float_blend(&self) -> bool {
        true
    }
    /// Starts reading the picture without waiting; false when not supported.
    fn picture_begin(&mut self) -> DeviceResult<bool> {
        Ok(false)
    }
    /// The picture `picture_begin` asked for, once it is ready.
    fn picture_poll(&mut self) -> DeviceResult<Option<Vec<u8>>> {
        Ok(None)
    }
    /// The drawing buffer has the context's size and channels: allocate and
    /// clear it (transparent black, opaque without alpha; depth 1; stencil 0).
    fn drawing_buffer(&mut self, cx: &Context) -> DeviceResult;
    /// A level was (re)allocated with the format and size the context now
    /// holds. `None`: zeroed.
    fn tex_level(&mut self, cx: &Context, at: Image, data: Option<Pixels>) -> DeviceResult;
    /// texStorage: every level of the texture at once, zeroed.
    fn tex_storage(&mut self, cx: &Context, texture: u32) -> DeviceResult;
    fn tex_region(&mut self, cx: &Context, at: Image, offset: [u32; 3], size: [u32; 3], data: Pixels) -> DeviceResult;
    /// Copies the read framebuffer's rectangle `source` (x, y, width, height)
    /// into an allocated level. Texels whose source lies outside the read
    /// framebuffer are left alone.
    fn tex_copy(&mut self, cx: &Context, at: Image, offset: [u32; 3], source: [i32; 4]) -> DeviceResult;
    fn mipmap(&mut self, cx: &Context, texture: u32) -> DeviceResult;
    /// Renderbuffer storage was (re)allocated: zeroed, depth 1.
    fn renderbuffer(&mut self, cx: &Context, id: u32) -> DeviceResult;
    /// Bytes `range` of a buffer changed; `resized`: its size may have too.
    fn buffer(&mut self, cx: &Context, id: u32, range: std::ops::Range<usize>, resized: bool) -> DeviceResult;
    /// clear() of the draw framebuffer with the context's clear values.
    fn clear(&mut self, cx: &Context, mask: u32) -> DeviceResult;
    /// clearBuffer of colour buffer `index`; `kind` 0 float, 1 int, 2 uint.
    fn clear_color(&mut self, cx: &Context, index: usize, values: [f64; 4], kind: u8) -> DeviceResult;
    fn draw(&mut self, cx: &Context, call: &DrawCall) -> DeviceResult;
    fn blit(&mut self, cx: &Context, source: [i32; 4], destination: [i32; 4], mask: u32, filter: u32) -> DeviceResult;
    /// The read buffer's rectangle, rows bottom to top, zero outside. RGBA8,
    /// or with `wide` four 32-bit components as `read_pixels_wide` returns.
    fn read(&mut self, cx: &Context, rect: [i32; 4], wide: bool) -> DeviceResult<Vec<u8>>;
    /// The drawing buffer as `framebuffer_rgba` gives it: RGBA8, top row first.
    fn picture(&mut self, cx: &Context) -> DeviceResult<Vec<u8>>;
    /// Transform feedback wrote into a buffer: its bytes, for the context's copy.
    fn feedback(&mut self, cx: &Context, buffer: u32, range: std::ops::Range<usize>) -> DeviceResult<Vec<u8>>;
    /// Occlusion query boundary. The first call sets a baseline. Each
    /// subsequent call must advance the count iff any samples passed
    /// since the previous call.
    fn samples_passed(&mut self) -> DeviceResult<u64>;
    /// Release storage now, including cached references to it. An object
    /// that never got storage has nothing to release.
    fn release(&mut self, resource: Resource) -> DeviceResult;
    /// Waits until the GPU has done all it was given.
    fn finish(&mut self) -> DeviceResult {
        Ok(())
    }
    /// Has the GPU start on what it was given.
    fn flush(&mut self) -> DeviceResult {
        Ok(())
    }
    /// End of a frame: objects the context no longer has can go.
    fn sweep(&mut self, cx: &Context);
}
