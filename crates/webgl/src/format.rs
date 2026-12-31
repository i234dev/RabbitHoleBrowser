//! Texture formats (GLES 2.0 Table 3.3, GLES 3.0 Tables 3.2/3.3/3.13) and
//! conversion of client pixel data to canonical texels.
//!
//! Canonical texels are four 32-bit cells: f32 bits for normalized and float
//! formats (already decoded to their real values), raw i32/u32 for integer
//! formats, and depth (f32) plus stencil for depth formats.
use crate::gl;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Unsigned normalized, signed normalized and floating-point formats.
    Float,
    Int,
    Uint,
    Depth,
}

/// Channels the format stores; the rest read as 0 (alpha as 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Layout {
    Red,
    Rg,
    Rgb,
    Rgba,
    Luminance,
    Alpha,
    LuminanceAlpha,
    Depth,
    DepthStencil,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Format {
    /// Sized internal format (unsized WebGL 1 formats keep their name).
    pub internal: u32,
    pub kind: Kind,
    pub layout: Layout,
    /// Bits per channel used to quantize float values (0 = full f32, 16 = half).
    pub bits: [u8; 4],
    pub signed: bool,
    pub srgb: bool,
    /// Floating point storage (half or full float, packed float).
    pub float: bool,
    pub filterable: bool,
    pub renderable: bool,
}

const fn f(internal: u32, layout: Layout, bits: [u8; 4], filterable: bool, renderable: bool) -> Format {
    Format { internal, kind: Kind::Float, layout, bits, signed: false, srgb: false, float: false, filterable, renderable }
}

/// Resolves the internal format for an upload of `format`/`ty` (GLES 3.0 Table 3.2,
/// plus unsized WebGL 1 combinations). `webgl2` enables sized formats.
pub(crate) fn resolve(internal: u32, format: u32, ty: u32, webgl2: bool) -> Result<Format, u32> {
    use Layout::*;
    let unsized_layout = |f: u32| match f {
        gl::RGBA => Some(Rgba),
        gl::RGB => Some(Rgb),
        gl::LUMINANCE_ALPHA => Some(LuminanceAlpha),
        gl::LUMINANCE => Some(Luminance),
        gl::ALPHA => Some(Alpha),
        _ => None,
    };
    // Unsized internal formats: internal must equal format.
    if let Some(layout) = unsized_layout(internal) {
        if format != internal {
            return Err(if unsized_layout(format).is_some() || is_format(format) { gl::INVALID_OPERATION } else { gl::INVALID_ENUM });
        }
        let ok = match ty {
            gl::UNSIGNED_BYTE => true,
            gl::UNSIGNED_SHORT_5_6_5 => layout == Rgb,
            gl::UNSIGNED_SHORT_4_4_4_4 | gl::UNSIGNED_SHORT_5_5_5_1 => layout == Rgba,
            _ if is_type(ty) => return Err(gl::INVALID_OPERATION),
            _ => return Err(gl::INVALID_ENUM),
        };
        if !ok {
            return Err(gl::INVALID_OPERATION);
        }
        let bits = match ty {
            gl::UNSIGNED_SHORT_5_6_5 => [5, 6, 5, 8],
            gl::UNSIGNED_SHORT_4_4_4_4 => [4, 4, 4, 4],
            gl::UNSIGNED_SHORT_5_5_5_1 => [5, 5, 5, 1],
            _ => [8; 4],
        };
        return Ok(f(internal, layout, bits, true, matches!(layout, Rgb | Rgba)));
    }
    if !webgl2 {
        return Err(if is_format(internal) { gl::INVALID_VALUE } else { gl::INVALID_VALUE });
    }
    let sized = sized(internal).ok_or(gl::INVALID_VALUE)?;
    // Allowed (format, type) per sized format.
    let fmt_ok = format == client_format(&sized);
    if !fmt_ok {
        return Err(if is_format(format) { gl::INVALID_OPERATION } else { gl::INVALID_ENUM });
    }
    let types: &[u32] = match internal {
        gl::R8 | gl::RG8 | gl::RGB8 | gl::RGBA8 | gl::SRGB8 | gl::SRGB8_ALPHA8 | gl::R8UI | gl::RG8UI | gl::RGB8UI | gl::RGBA8UI => &[gl::UNSIGNED_BYTE],
        gl::R8_SNORM | gl::RG8_SNORM | gl::RGB8_SNORM | gl::RGBA8_SNORM | gl::R8I | gl::RG8I | gl::RGB8I | gl::RGBA8I => &[gl::BYTE],
        gl::R16F | gl::RG16F | gl::RGB16F | gl::RGBA16F => &[gl::HALF_FLOAT, gl::FLOAT],
        gl::R32F | gl::RG32F | gl::RGB32F | gl::RGBA32F => &[gl::FLOAT],
        gl::R16UI | gl::RG16UI | gl::RGB16UI | gl::RGBA16UI => &[gl::UNSIGNED_SHORT],
        gl::R16I | gl::RG16I | gl::RGB16I | gl::RGBA16I => &[gl::SHORT],
        gl::R32UI | gl::RG32UI | gl::RGB32UI | gl::RGBA32UI => &[gl::UNSIGNED_INT],
        gl::R32I | gl::RG32I | gl::RGB32I | gl::RGBA32I => &[gl::INT],
        gl::RGB565 => &[gl::UNSIGNED_BYTE, gl::UNSIGNED_SHORT_5_6_5],
        gl::R11F_G11F_B10F => &[gl::UNSIGNED_INT_10F_11F_11F_REV, gl::HALF_FLOAT, gl::FLOAT],
        gl::RGB9_E5 => &[gl::UNSIGNED_INT_5_9_9_9_REV, gl::HALF_FLOAT, gl::FLOAT],
        gl::RGB5_A1 => &[gl::UNSIGNED_BYTE, gl::UNSIGNED_SHORT_5_5_5_1, gl::UNSIGNED_INT_2_10_10_10_REV],
        gl::RGBA4 => &[gl::UNSIGNED_BYTE, gl::UNSIGNED_SHORT_4_4_4_4],
        gl::RGB10_A2 | gl::RGB10_A2UI => &[gl::UNSIGNED_INT_2_10_10_10_REV],
        gl::DEPTH_COMPONENT16 => &[gl::UNSIGNED_SHORT, gl::UNSIGNED_INT],
        gl::DEPTH_COMPONENT24 => &[gl::UNSIGNED_INT],
        gl::DEPTH_COMPONENT32F => &[gl::FLOAT],
        gl::DEPTH24_STENCIL8 => &[gl::UNSIGNED_INT_24_8],
        gl::DEPTH32F_STENCIL8 => &[gl::FLOAT_32_UNSIGNED_INT_24_8_REV],
        _ => &[],
    };
    if !types.contains(&ty) {
        return Err(if is_type(ty) { gl::INVALID_OPERATION } else { gl::INVALID_ENUM });
    }
    Ok(sized)
}

/// The depth textures of WebGL 1 (WEBGL_depth_texture). They are held in a sized
/// format, and unlike those of WebGL 2 may be filtered.
pub(crate) fn resolve_depth_texture(internal: u32, format: u32, ty: u32) -> Result<Format, u32> {
    if format != internal {
        return Err(if is_format(format) { gl::INVALID_OPERATION } else { gl::INVALID_ENUM });
    }
    let held = match (internal, ty) {
        (gl::DEPTH_COMPONENT, gl::UNSIGNED_SHORT) => gl::DEPTH_COMPONENT16,
        (gl::DEPTH_COMPONENT, gl::UNSIGNED_INT) => gl::DEPTH_COMPONENT24,
        (gl::DEPTH_STENCIL, gl::UNSIGNED_INT_24_8) => gl::DEPTH24_STENCIL8,
        _ => return Err(if is_type(ty) { gl::INVALID_OPERATION } else { gl::INVALID_ENUM }),
    };
    sized(held).map(|f| Format { filterable: true, ..f }).ok_or(gl::INVALID_VALUE)
}

fn is_format(f: u32) -> bool {
    matches!(
        f,
        gl::RGBA | gl::RGB | gl::LUMINANCE_ALPHA | gl::LUMINANCE | gl::ALPHA | gl::RED | gl::RG | gl::RED_INTEGER | gl::RG_INTEGER
            | gl::RGB_INTEGER | gl::RGBA_INTEGER | gl::DEPTH_COMPONENT | gl::DEPTH_STENCIL
    )
}
fn is_type(t: u32) -> bool {
    matches!(
        t,
        gl::UNSIGNED_BYTE | gl::BYTE | gl::UNSIGNED_SHORT | gl::SHORT | gl::UNSIGNED_INT | gl::INT | gl::HALF_FLOAT | gl::FLOAT
            | gl::UNSIGNED_SHORT_5_6_5 | gl::UNSIGNED_SHORT_4_4_4_4 | gl::UNSIGNED_SHORT_5_5_5_1 | gl::UNSIGNED_INT_2_10_10_10_REV
            | gl::UNSIGNED_INT_10F_11F_11F_REV | gl::UNSIGNED_INT_5_9_9_9_REV | gl::UNSIGNED_INT_24_8 | gl::FLOAT_32_UNSIGNED_INT_24_8_REV
            | gl::HALF_FLOAT_OES
    )
}

/// Client format matching a sized internal format.
pub(crate) fn client_format(f: &Format) -> u32 {
    let int = matches!(f.kind, Kind::Int | Kind::Uint);
    match (f.layout, int) {
        (Layout::Red, false) => gl::RED,
        (Layout::Red, true) => gl::RED_INTEGER,
        (Layout::Rg, false) => gl::RG,
        (Layout::Rg, true) => gl::RG_INTEGER,
        (Layout::Rgb, false) => gl::RGB,
        (Layout::Rgb, true) => gl::RGB_INTEGER,
        (Layout::Rgba, false) => gl::RGBA,
        (Layout::Rgba, true) => gl::RGBA_INTEGER,
        (Layout::Luminance, _) => gl::LUMINANCE,
        (Layout::Alpha, _) => gl::ALPHA,
        (Layout::LuminanceAlpha, _) => gl::LUMINANCE_ALPHA,
        (Layout::Depth, _) => gl::DEPTH_COMPONENT,
        (Layout::DepthStencil, _) => gl::DEPTH_STENCIL,
    }
}

/// Sized internal format properties (GLES 3.0 Table 3.13).
pub(crate) fn sized(internal: u32) -> Option<Format> {
    use Layout::*;
    let norm = |layout, bits: [u8; 4], renderable| f(internal, layout, bits, true, renderable);
    let snorm = |layout, bits| Format { signed: true, ..f(internal, layout, bits, true, false) };
    let float = |layout, bits: [u8; 4], filterable| Format { float: true, ..f(internal, layout, bits, filterable, false) };
    let int = |layout, bits, signed| Format { kind: if signed { Kind::Int } else { Kind::Uint }, signed, filterable: false, renderable: true, ..f(internal, layout, bits, false, true) };
    Some(match internal {
        gl::R8 => norm(Red, [8; 4], true),
        gl::RG8 => norm(Rg, [8; 4], true),
        gl::RGB8 => norm(Rgb, [8; 4], true),
        gl::RGBA8 => norm(Rgba, [8; 4], true),
        gl::SRGB8 => Format { srgb: true, ..norm(Rgb, [8; 4], false) },
        gl::SRGB8_ALPHA8 => Format { srgb: true, ..norm(Rgba, [8; 4], true) },
        gl::RGB565 => norm(Rgb, [5, 6, 5, 8], true),
        gl::RGBA4 => norm(Rgba, [4; 4], true),
        gl::RGB5_A1 => norm(Rgba, [5, 5, 5, 1], true),
        gl::RGB10_A2 => norm(Rgba, [10, 10, 10, 2], true),
        gl::R8_SNORM => snorm(Red, [8; 4]),
        gl::RG8_SNORM => snorm(Rg, [8; 4]),
        gl::RGB8_SNORM => snorm(Rgb, [8; 4]),
        gl::RGBA8_SNORM => snorm(Rgba, [8; 4]),
        gl::R16F => float(Red, [16; 4], true),
        gl::RG16F => float(Rg, [16; 4], true),
        gl::RGB16F => float(Rgb, [16; 4], true),
        gl::RGBA16F => float(Rgba, [16; 4], true),
        gl::R32F => float(Red, [0; 4], false),
        gl::RG32F => float(Rg, [0; 4], false),
        gl::RGB32F => float(Rgb, [0; 4], false),
        gl::RGBA32F => float(Rgba, [0; 4], false),
        gl::R11F_G11F_B10F => float(Rgb, [11, 11, 10, 0], true),
        gl::RGB9_E5 => float(Rgb, [9, 9, 9, 0], true),
        gl::R8UI => int(Red, [8; 4], false),
        gl::R8I => int(Red, [8; 4], true),
        gl::R16UI => int(Red, [16; 4], false),
        gl::R16I => int(Red, [16; 4], true),
        gl::R32UI => int(Red, [32; 4], false),
        gl::R32I => int(Red, [32; 4], true),
        gl::RG8UI => int(Rg, [8; 4], false),
        gl::RG8I => int(Rg, [8; 4], true),
        gl::RG16UI => int(Rg, [16; 4], false),
        gl::RG16I => int(Rg, [16; 4], true),
        gl::RG32UI => int(Rg, [32; 4], false),
        gl::RG32I => int(Rg, [32; 4], true),
        gl::RGB8UI => Format { renderable: false, ..int(Rgb, [8; 4], false) },
        gl::RGB8I => Format { renderable: false, ..int(Rgb, [8; 4], true) },
        gl::RGB16UI => Format { renderable: false, ..int(Rgb, [16; 4], false) },
        gl::RGB16I => Format { renderable: false, ..int(Rgb, [16; 4], true) },
        gl::RGB32UI => Format { renderable: false, ..int(Rgb, [32; 4], false) },
        gl::RGB32I => Format { renderable: false, ..int(Rgb, [32; 4], true) },
        gl::RGBA8UI => int(Rgba, [8; 4], false),
        gl::RGBA8I => int(Rgba, [8; 4], true),
        gl::RGB10_A2UI => int(Rgba, [10, 10, 10, 2], false),
        gl::RGBA16UI => int(Rgba, [16; 4], false),
        gl::RGBA16I => int(Rgba, [16; 4], true),
        gl::RGBA32UI => int(Rgba, [32; 4], false),
        gl::RGBA32I => int(Rgba, [32; 4], true),
        gl::DEPTH_COMPONENT16 => Format { kind: Kind::Depth, filterable: false, ..f(internal, Depth, [16; 4], false, true) },
        gl::DEPTH_COMPONENT24 => Format { kind: Kind::Depth, filterable: false, ..f(internal, Depth, [24; 4], false, true) },
        gl::DEPTH_COMPONENT32F => Format { kind: Kind::Depth, float: true, filterable: false, ..f(internal, Depth, [0; 4], false, true) },
        gl::DEPTH24_STENCIL8 => Format { kind: Kind::Depth, filterable: false, ..f(internal, DepthStencil, [24, 8, 0, 0], false, true) },
        gl::DEPTH32F_STENCIL8 => Format { kind: Kind::Depth, float: true, filterable: false, ..f(internal, DepthStencil, [0, 8, 0, 0], false, true) },
        _ => return None,
    })
}

/// Bytes per pixel of client data in `format`/`ty`.
pub(crate) fn pixel_bytes(format: u32, ty: u32) -> usize {
    let channels = match format {
        gl::RED | gl::RED_INTEGER | gl::LUMINANCE | gl::ALPHA | gl::DEPTH_COMPONENT => 1,
        gl::RG | gl::RG_INTEGER | gl::LUMINANCE_ALPHA | gl::DEPTH_STENCIL => 2,
        gl::RGB | gl::RGB_INTEGER => 3,
        _ => 4,
    };
    match ty {
        gl::UNSIGNED_BYTE | gl::BYTE => channels,
        gl::UNSIGNED_SHORT | gl::SHORT | gl::HALF_FLOAT | gl::HALF_FLOAT_OES => 2 * channels,
        gl::UNSIGNED_INT | gl::INT | gl::FLOAT => 4 * channels,
        gl::UNSIGNED_SHORT_5_6_5 | gl::UNSIGNED_SHORT_4_4_4_4 | gl::UNSIGNED_SHORT_5_5_5_1 => 2,
        gl::FLOAT_32_UNSIGNED_INT_24_8_REV => 8,
        _ => 4, // packed 32-bit types
    }
}

/// Client pixel → (r, g, b, a) as f64 for float data, or raw integers.
fn read_pixel(src: &[u8], format: u32, ty: u32) -> [f64; 4] {
    let n = pixel_bytes(format, ty);
    let channels = match ty {
        gl::UNSIGNED_SHORT_5_6_5 | gl::UNSIGNED_SHORT_4_4_4_4 | gl::UNSIGNED_SHORT_5_5_5_1 | gl::UNSIGNED_INT_2_10_10_10_REV
        | gl::UNSIGNED_INT_10F_11F_11F_REV | gl::UNSIGNED_INT_5_9_9_9_REV | gl::UNSIGNED_INT_24_8 | gl::FLOAT_32_UNSIGNED_INT_24_8_REV => 0,
        _ => n / pixel_bytes(gl::RED, ty).max(1),
    };
    let u16_at = |i: usize| u16::from_le_bytes([src[i], src[i + 1]]);
    let u32_at = |i: usize| u32::from_le_bytes([src[i], src[i + 1], src[i + 2], src[i + 3]]);
    let mut v = [0.0f64; 4];
    match ty {
        gl::UNSIGNED_BYTE => (0..channels).for_each(|c| v[c] = src[c] as f64 / 255.0),
        gl::BYTE => (0..channels).for_each(|c| v[c] = (src[c] as i8 as f64 / 127.0).max(-1.0)),
        gl::UNSIGNED_SHORT => (0..channels).for_each(|c| v[c] = u16_at(c * 2) as f64 / 65535.0),
        gl::SHORT => (0..channels).for_each(|c| v[c] = (u16_at(c * 2) as i16 as f64 / 32767.0).max(-1.0)),
        gl::UNSIGNED_INT => (0..channels).for_each(|c| v[c] = u32_at(c * 4) as f64 / u32::MAX as f64),
        gl::INT => (0..channels).for_each(|c| v[c] = (u32_at(c * 4) as i32 as f64 / i32::MAX as f64).max(-1.0)),
        gl::FLOAT => (0..channels).for_each(|c| v[c] = f32::from_bits(u32_at(c * 4)) as f64),
        gl::HALF_FLOAT | gl::HALF_FLOAT_OES => (0..channels).for_each(|c| v[c] = crate::glsl::builtins::half_to_f32(u16_at(c * 2)) as f64),
        gl::UNSIGNED_SHORT_5_6_5 => {
            let p = u16_at(0);
            v = [(p >> 11) as f64 / 31.0, ((p >> 5) & 63) as f64 / 63.0, (p & 31) as f64 / 31.0, 1.0];
        }
        gl::UNSIGNED_SHORT_4_4_4_4 => {
            let p = u16_at(0);
            v = [(p >> 12) as f64 / 15.0, ((p >> 8) & 15) as f64 / 15.0, ((p >> 4) & 15) as f64 / 15.0, (p & 15) as f64 / 15.0];
        }
        gl::UNSIGNED_SHORT_5_5_5_1 => {
            let p = u16_at(0);
            v = [(p >> 11) as f64 / 31.0, ((p >> 6) & 31) as f64 / 31.0, ((p >> 1) & 31) as f64 / 31.0, (p & 1) as f64];
        }
        gl::UNSIGNED_INT_2_10_10_10_REV => {
            let p = u32_at(0);
            v = [(p & 1023) as f64 / 1023.0, ((p >> 10) & 1023) as f64 / 1023.0, ((p >> 20) & 1023) as f64 / 1023.0, (p >> 30) as f64 / 3.0];
        }
        gl::UNSIGNED_INT_10F_11F_11F_REV => {
            let p = u32_at(0);
            v = [small_float(p & 0x7ff, 6) as f64, small_float((p >> 11) & 0x7ff, 6) as f64, small_float(p >> 22, 5) as f64, 1.0];
        }
        gl::UNSIGNED_INT_5_9_9_9_REV => {
            let p = u32_at(0);
            let e = (p >> 27) as i32 - 15 - 9;
            let s = 2f64.powi(e);
            v = [(p & 511) as f64 * s, ((p >> 9) & 511) as f64 * s, ((p >> 18) & 511) as f64 * s, 1.0];
        }
        gl::UNSIGNED_INT_24_8 => {
            let p = u32_at(0);
            v = [(p >> 8) as f64 / 16777215.0, (p & 255) as f64, 0.0, 0.0];
        }
        gl::FLOAT_32_UNSIGNED_INT_24_8_REV => {
            v = [f32::from_bits(u32_at(0)) as f64, (u32_at(4) & 255) as f64, 0.0, 0.0];
        }
        _ => {}
    }
    if format == gl::ALPHA {
        v[3] = v[0];
        v[0] = 0.0;
    } else if channels > 0 && channels < 4 {
        // Missing alpha reads as 1. LUMINANCE_ALPHA takes its alpha from v[1].
        v[3] = 1.0;
    }
    v
}

fn read_int_pixel(src: &[u8], format: u32, ty: u32) -> [u32; 4] {
    let n = pixel_bytes(format, ty);
    let mut v = [0u32, 0, 0, 1];
    match ty {
        gl::UNSIGNED_BYTE => (0..n).for_each(|c| v[c] = src[c] as u32),
        gl::BYTE => (0..n).for_each(|c| v[c] = src[c] as i8 as i32 as u32),
        gl::UNSIGNED_SHORT => (0..n / 2).for_each(|c| v[c] = u16::from_le_bytes([src[c * 2], src[c * 2 + 1]]) as u32),
        gl::SHORT => (0..n / 2).for_each(|c| v[c] = i16::from_le_bytes([src[c * 2], src[c * 2 + 1]]) as i32 as u32),
        gl::UNSIGNED_INT | gl::INT => (0..n / 4).for_each(|c| v[c] = u32::from_le_bytes(src[c * 4..c * 4 + 4].try_into().unwrap())),
        gl::UNSIGNED_INT_2_10_10_10_REV => {
            let p = u32::from_le_bytes(src[..4].try_into().unwrap());
            v = [p & 1023, (p >> 10) & 1023, (p >> 20) & 1023, p >> 30];
        }
        _ => {}
    }
    v
}

fn small_float(bits: u32, mantissa: u32) -> f32 {
    let e = bits >> mantissa;
    let m = bits & ((1 << mantissa) - 1);
    match e {
        0 => m as f32 / (1 << mantissa) as f32 * 2f32.powi(-14),
        31 => if m == 0 { f32::INFINITY } else { f32::NAN },
        _ => (1.0 + m as f32 / (1 << mantissa) as f32) * 2f32.powi(e as i32 - 15),
    }
}

fn quantize(v: f64, bits: u8, signed: bool) -> f32 {
    if bits == 0 || bits >= 24 {
        return v as f32;
    }
    let max = ((1u32 << (bits - signed as u8)) - 1) as f64;
    let v = if signed { v.clamp(-1.0, 1.0) } else { v.clamp(0.0, 1.0) };
    ((v * max).round() / max) as f32
}

/// Converts one client pixel to a canonical texel of `fmt`.
pub(crate) fn texel(src: &[u8], format: u32, ty: u32, fmt: &Format) -> [u32; 4] {
    match fmt.kind {
        Kind::Int | Kind::Uint => {
            let mut v = read_int_pixel(src, format, ty);
            mask_layout(&mut v, fmt.layout, 0, 1);
            v
        }
        Kind::Depth => {
            let v = read_pixel(src, format, ty);
            [(v[0] as f32).to_bits(), v[1] as u32, 0, 0]
        }
        Kind::Float => {
            let v = read_pixel(src, format, ty);
            from_rgba(v, fmt)
        }
    }
}

/// Converts an RGBA framebuffer pixel into a texel of `fmt` (copyTex*Image):
/// luminance takes red and alpha takes alpha.
pub(crate) fn from_framebuffer_rgba(mut v: [f64; 4], fmt: &Format) -> [u32; 4] {
    if fmt.layout == Layout::LuminanceAlpha {
        v[1] = v[3];
    }
    from_rgba(v, fmt)
}

/// One channel of `bits` bits as `fmt` stores it. Run for every channel of every
/// texel: it takes the value and not its index, which would be checked each time.
#[inline]
fn channel(v: f64, bits: u8, fmt: &Format) -> f32 {
    if !fmt.float {
        quantize(v, bits, fmt.signed)
    } else if bits == 16 {
        crate::glsl::builtins::half_to_f32(crate::glsl::builtins::f32_to_half(v as f32))
    } else {
        v as f32
    }
}

/// Converts straight RGBA (0..1 or float) into a canonical texel of `fmt`
/// (DOM sources and copies from the framebuffer).
pub(crate) fn from_rgba(v: [f64; 4], fmt: &Format) -> [u32; 4] {
    match fmt.layout {
        Layout::Luminance => {
            let l = channel(v[0], fmt.bits[0], fmt).to_bits();
            [l, l, l, 1f32.to_bits()]
        }
        Layout::Alpha => [0, 0, 0, channel(v[3], fmt.bits[3], fmt).to_bits()],
        Layout::LuminanceAlpha => {
            // Client LUMINANCE_ALPHA data stores L in the first channel and A in the second.
            let l = channel(v[0], fmt.bits[0], fmt).to_bits();
            [l, l, l, channel(v[1], fmt.bits[1], fmt).to_bits()]
        }
        _ => {
            let [r, g, b, a] = v;
            let bits = fmt.bits;
            let mut out = [channel(r, bits[0], fmt), channel(g, bits[1], fmt), channel(b, bits[2], fmt), channel(a, bits[3], fmt)].map(f32::to_bits);
            mask_layout(&mut out, fmt.layout, 0, 1f32.to_bits());
            out
        }
    }
}

/// The texels of a float or normalized format for RGBA8 pixels: each channel
/// of a texel follows from one byte alone, so 256 pixels tell them all.
pub(crate) struct Rgba8Table {
    texels: Vec<[u32; 4]>,
    /// The byte each channel follows from.
    from: [usize; 4],
}

impl Rgba8Table {
    pub fn new(fmt: &Format) -> Rgba8Table {
        let from = if matches!(fmt.layout, Layout::Luminance | Layout::LuminanceAlpha) { [0, 0, 0, 3] } else { [0, 1, 2, 3] };
        Rgba8Table { texels: (0..=255u8).map(|v| from_framebuffer_rgba(rgba8_to_float(&[v; 4]), fmt)).collect(), from }
    }

    /// What [`from_framebuffer_rgba`] gives for `p`.
    #[inline]
    pub fn texel(&self, p: [u8; 4]) -> [u32; 4] {
        std::array::from_fn(|c| self.texels[p[self.from[c]] as usize][c])
    }
}

pub(crate) fn mask_layout(v: &mut [u32; 4], layout: Layout, zero: u32, one: u32) {
    let keep = match layout {
        Layout::Red => 1,
        Layout::Rg => 2,
        Layout::Rgb => 3,
        _ => 4,
    };
    for (c, x) in v.iter_mut().enumerate().skip(keep) {
        *x = if c == 3 { one } else { zero };
    }
}

/// Converts client data of a DOM source (straight RGBA8) to the client
/// format/type layout, as uploads from images first take that form.
pub(crate) fn rgba8_to_float(px: &[u8]) -> [f64; 4] {
    [px[0] as f64 / 255.0, px[1] as f64 / 255.0, px[2] as f64 / 255.0, px[3] as f64 / 255.0]
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_table_gives_what_each_pixel_does() {
        let sized = [gl::RGBA8, gl::RGB8, gl::RG8, gl::R8, gl::RGBA4, gl::RGB565, gl::RGB5_A1, gl::RGB10_A2, gl::SRGB8_ALPHA8, gl::RGBA8_SNORM, gl::R16F, gl::RGBA16F, gl::RGB32F, gl::R11F_G11F_B10F, gl::RGB9_E5].map(|f| super::sized(f).unwrap());
        let plain = [gl::RGBA, gl::RGB, gl::LUMINANCE, gl::LUMINANCE_ALPHA, gl::ALPHA].map(|f| resolve(f, f, gl::UNSIGNED_BYTE, false).unwrap());
        for fmt in sized.iter().chain(&plain) {
            let table = Rgba8Table::new(fmt);
            for i in 0..=255u8 {
                let p = [i, i.wrapping_mul(7).wrapping_add(3), 255 - i, i.rotate_left(3) ^ 0x5a];
                assert_eq!(table.texel(p), from_framebuffer_rgba(rgba8_to_float(&p), fmt), "{fmt:?} {p:?}");
            }
        }
    }
    #[test]
    fn packed_and_luminance_formats_decode() {
        let fmt = resolve(gl::RGB, gl::RGB, gl::UNSIGNED_SHORT_5_6_5, false).unwrap();
        let t = texel(&0xF800u16.to_le_bytes(), gl::RGB, gl::UNSIGNED_SHORT_5_6_5, &fmt);
        assert_eq!(t.map(f32::from_bits), [1.0, 0.0, 0.0, 1.0]);
        let fmt = resolve(gl::LUMINANCE_ALPHA, gl::LUMINANCE_ALPHA, gl::UNSIGNED_BYTE, false).unwrap();
        let t = texel(&[255, 0], gl::LUMINANCE_ALPHA, gl::UNSIGNED_BYTE, &fmt);
        assert_eq!(t.map(f32::from_bits), [1.0, 1.0, 1.0, 0.0]);
        assert_eq!(resolve(gl::RGB, gl::RGBA, gl::UNSIGNED_BYTE, false), Err(gl::INVALID_OPERATION));
        let fmt = resolve(gl::R8UI, gl::RED_INTEGER, gl::UNSIGNED_BYTE, true).unwrap();
        assert_eq!(texel(&[200], gl::RED_INTEGER, gl::UNSIGNED_BYTE, &fmt), [200, 0, 0, 1]);
        assert_eq!(resolve(gl::RGBA16F, gl::RGBA, gl::UNSIGNED_BYTE, true), Err(gl::INVALID_OPERATION));
    }
}
