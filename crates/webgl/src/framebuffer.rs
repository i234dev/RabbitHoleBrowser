//! Framebuffer and renderbuffer objects (GLES 3.0 §4.4): color attachments
//! 0–3 (textures at any level, cube face or layer, or renderbuffers), depth,
//! stencil and depth-stencil attachments, completeness, draw/read buffer
//! selection and blits.
//!
//! Drawing into a framebuffer object swaps the attachment images in place of
//! the default buffer (`rgba`, `depth`, `stencil`, `extra_colors`) for the
//! duration of the operation, then converts them back into their storage.
use super::*;
use crate::format::{self, Kind, Layout};
use std::borrow::Cow;

const MAX_OBJECTS: usize = 4096;
const MAX_RENDERBUFFER_BYTES: usize = 256 * 1024 * 1024;
pub const MAX_COLOR_ATTACHMENTS: usize = 4;

/// What an attachment point refers to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Attach {
    #[default]
    None,
    Texture { id: u32, face: usize, level: u32, layer: u32 },
    Renderbuffer(u32),
}
impl Attach {
    fn texture(self) -> Option<u32> {
        match self {
            Attach::Texture { id, .. } => Some(id),
            _ => None,
        }
    }
    fn renderbuffer(self) -> Option<u32> {
        match self {
            Attach::Renderbuffer(id) => Some(id),
            _ => None,
        }
    }
    fn is_none(self) -> bool {
        self == Attach::None
    }
}

#[derive(Debug)]
pub(super) struct Framebuffer {
    pub(super) colors: [Attach; MAX_COLOR_ATTACHMENTS],
    pub(super) depth: Attach,
    pub(super) stencil: Attach,
    /// drawBuffers: COLOR_ATTACHMENTi or NONE per draw buffer.
    pub(super) draw_buffers: [u32; MAX_COLOR_ATTACHMENTS],
    pub(super) read_buffer: u32,
}
impl Default for Framebuffer {
    fn default() -> Self {
        Self { colors: [Attach::None; 4], depth: Attach::None, stencil: Attach::None, draw_buffers: [gl::COLOR_ATTACHMENT0, gl::NONE, gl::NONE, gl::NONE], read_buffer: gl::COLOR_ATTACHMENT0 }
    }
}

#[derive(Debug)]
pub(super) struct Renderbuffer {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) format: u32,
    /// RGBA8 color (rows bottom-up), depth and stencil storage as the format needs.
    color: Vec<u8>,
    /// Integer and floating-point color as canonical texels (rows bottom-up).
    wide: Vec<[u32; 4]>,
    depth: Vec<f32>,
    stencil: Vec<u8>,
    samples: u32,
    deleted: bool,
    /// Bytes the planes take, counted against the renderbuffer budget.
    size: usize,
}
impl Default for Renderbuffer {
    fn default() -> Self {
        Self { width: 0, height: 0, format: gl::RGBA4, color: Vec::new(), wide: Vec::new(), depth: Vec::new(), stencil: Vec::new(), samples: 0, deleted: false, size: 0 }
    }
}
impl Renderbuffer {
    fn bytes(&self) -> usize {
        self.size
    }
    // What the storage holds is told by the format and the size, not by the
    // planes: a remote context has none.
    fn texels(&self) -> bool {
        self.width != 0 && self.height != 0
    }
    /// Colour plane, normalized or wide (the formats without fixed bits).
    fn has_color(&self) -> bool {
        self.texels() && renderbuffer_bits(self.format).is_none_or(|b| b[..4].iter().any(|b| *b > 0))
    }
    fn has_depth(&self) -> bool {
        self.texels() && renderbuffer_bits(self.format).is_some_and(|b| b[4] > 0)
    }
    fn has_stencil(&self) -> bool {
        self.texels() && renderbuffer_bits(self.format).is_some_and(|b| b[5] > 0)
    }
}

/// Channel bits of a renderbuffer format: (r, g, b, a, depth, stencil).
fn renderbuffer_bits(format: u32) -> Option<[u8; 6]> {
    Some(match format {
        gl::RGBA4 => [4, 4, 4, 4, 0, 0],
        gl::RGB565 => [5, 6, 5, 0, 0, 0],
        gl::RGB5_A1 => [5, 5, 5, 1, 0, 0],
        gl::RGBA8 | gl::SRGB8_ALPHA8 => [8, 8, 8, 8, 0, 0],
        gl::RGB8 => [8, 8, 8, 0, 0, 0],
        gl::R8 => [8, 0, 0, 0, 0, 0],
        gl::RG8 => [8, 8, 0, 0, 0, 0],
        gl::RGB10_A2 => [10, 10, 10, 2, 0, 0],
        gl::DEPTH_COMPONENT16 => [0, 0, 0, 0, 16, 0],
        gl::DEPTH_COMPONENT24 => [0, 0, 0, 0, 24, 0],
        gl::DEPTH_COMPONENT32F => [0, 0, 0, 0, 32, 0],
        gl::STENCIL_INDEX8 => [0, 0, 0, 0, 0, 8],
        gl::DEPTH_STENCIL | gl::DEPTH24_STENCIL8 => [0, 0, 0, 0, 24, 8],
        gl::DEPTH32F_STENCIL8 => [0, 0, 0, 0, 32, 8],
        _ => return None,
    })
}

/// Integer and floating-point color images are drawn as canonical texels ("wide").
pub(super) fn wide_format(f: &format::Format) -> bool {
    // sRGB images too: writes encode linear colors, so untouched texels stay exact.
    matches!(f.kind, Kind::Int | Kind::Uint) || (f.kind == Kind::Float && f.float) || f.srgb
}
pub(super) fn srgb_encode(l: f32) -> f32 {
    let l = l.clamp(0.0, 1.0);
    if l <= 0.0031308 { l * 12.92 } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 }
}
pub(super) fn srgb_decode(c: f32) -> f32 {
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}
/// A linear color stored into an image of `fmt` (encoded when sRGB).
pub(super) fn color_texel(color: [f32; 4], fmt: &format::Format) -> [u32; 4] {
    let c = if fmt.srgb { [srgb_encode(color[0]), srgb_encode(color[1]), srgb_encode(color[2]), color[3].clamp(0.0, 1.0)] } else { color };
    format::from_rgba(c.map(|v| v as f64), fmt)
}
/// Float formats EXT_color_buffer_float makes color-renderable.
fn float_renderable(internal: u32) -> bool {
    matches!(internal, gl::R16F | gl::RG16F | gl::RGBA16F | gl::R32F | gl::RG32F | gl::RGBA32F | gl::R11F_G11F_B10F)
}
/// Kind of a draw buffer's image, for clears and output type checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BufferKind {
    Normalized,
    Float,
    Int,
    Uint,
}
fn buffer_kind(f: &format::Format) -> BufferKind {
    match f.kind {
        Kind::Int => BufferKind::Int,
        Kind::Uint => BufferKind::Uint,
        _ if f.float => BufferKind::Float,
        _ => BufferKind::Normalized,
    }
}

fn quantize_bits(v: u8, bits: u8) -> u8 {
    if bits == 0 || bits >= 8 {
        return v;
    }
    let max = ((1u32 << bits) - 1) as f32;
    ((v as f32 / 255.0 * max).round() / max * 255.0).round() as u8
}

#[derive(Clone, Copy)]
struct BlitAxis {
    source: i64,
    source_span: i64,
    destination: i64,
    destination_span: i64,
}
impl BlitAxis {
    // Rational arithmetic keeps clipping and nearest selection exact even for
    // rectangles near GLint's endpoints. The fraction is only used by LINEAR.
    fn at(&self, pixel: i64, limit: u32) -> Option<(i64, f64)> {
        let mut denominator = 2 * self.destination_span as i128;
        let mut numerator = self.source as i128 * denominator + (2 * (pixel - self.destination) as i128 + 1) * self.source_span as i128;
        if denominator < 0 {
            denominator = -denominator;
            numerator = -numerator;
        }
        if numerator < 0 || numerator >= limit as i128 * denominator {
            return None;
        }
        Some(((numerator / denominator) as i64, (numerator % denominator) as f64 / denominator as f64))
    }
}

/// An integer or float draw image: canonical texels of `fmt`, row 0 at the bottom.
#[derive(Clone, Debug)]
pub(super) struct WideImage {
    pub fmt: format::Format,
    pub texels: Vec<[u32; 4]>,
}

/// A color image in GL orientation (row 0 at the bottom), RGBA8.
struct Image {
    width: u32,
    height: u32,
    bytes: Vec<u8>,
}
impl Image {
    fn at(&self, x: i64, y: i64) -> [u8; 4] {
        let i = ((y * self.width as i64 + x) * 4) as usize;
        [self.bytes[i], self.bytes[i + 1], self.bytes[i + 2], self.bytes[i + 3]]
    }
}

impl Context {
    // ------------------------------------------------------------------ images
    fn attach_size(&self, a: Attach) -> Option<(u32, u32)> {
        match a {
            Attach::None => None,
            Attach::Texture { id, face, level, .. } => self.textures.get(&id)?.level(face, level).map(|l| (l.w, l.h)),
            Attach::Renderbuffer(id) => self.renderbuffers.get(&id).map(|r| (r.width, r.height)),
        }
    }
    /// Internal format of an attachment's image.
    fn attach_format(&self, a: Attach) -> Option<format::Format> {
        match a {
            Attach::Texture { id, face, level, .. } => self.textures.get(&id)?.level(face, level).map(|l| l.fmt),
            Attach::Renderbuffer(id) => {
                let r = self.renderbuffers.get(&id)?;
                format::sized(r.format).or_else(|| match r.format {
                    gl::RGBA4 | gl::RGB5_A1 | gl::RGB565 => format::sized(r.format),
                    gl::DEPTH_STENCIL => format::sized(gl::DEPTH24_STENCIL8),
                    gl::STENCIL_INDEX8 => None,
                    _ => None,
                })
            }
            Attach::None => None,
        }
    }
    pub(super) fn texture_color_renderable(&self, f: &format::Format) -> bool {
        f.kind == Kind::Float && !f.float && !f.signed && matches!(f.layout, Layout::Rgba | Layout::Rgb | Layout::Rg | Layout::Red) && f.renderable
            || (!self.webgl2() && f.kind == Kind::Float && !f.float && matches!(f.layout, Layout::Rgba | Layout::Rgb))
            || (self.webgl2() && matches!(f.kind, Kind::Int | Kind::Uint) && f.renderable)
            || (self.webgl2() && self.has_ext("EXT_color_buffer_float") && float_renderable(f.internal))
            || (f.internal == gl::RGBA && f.float && self.legacy_float_targets(f.bits[0] == 16))
    }
    /// Whether a WebGL 1 context draws into RGBA images of (half) floats. The
    /// texture extensions bring those of the targets with them, for pages older
    /// than the latter.
    pub(super) fn legacy_float_targets(&self, half: bool) -> bool {
        let [targets, textures] = if half { ["EXT_color_buffer_half_float", "OES_texture_half_float"] } else { ["WEBGL_color_buffer_float", "OES_texture_float"] };
        !self.webgl2() && (self.has_ext(targets) || self.has_ext(textures))
    }
    /// EXT_float_blend: whether a draw would blend into a 32-bit float image on
    /// a device that cannot.
    pub(super) fn blends_unsupported_floats(&self) -> bool {
        if self.float_blend || !self.blend_enabled() {
            return false;
        }
        let Some(f) = self.framebuffers.get(&self.draw_framebuffer) else { return false };
        f.colors.iter().zip(f.draw_buffers).any(|(a, b)| b != gl::NONE && self.attach_format(*a).is_some_and(|f| f.float && f.bits[0] == 0))
    }
    fn color_renderable(&self, a: Attach) -> bool {
        match a {
            Attach::Renderbuffer(id) => self.renderbuffers.get(&id).is_some_and(|r| r.has_color() || r.width == 0),
            Attach::Texture { .. } => self.attach_format(a).is_some_and(|f| self.texture_color_renderable(&f)),
            Attach::None => false,
        }
    }
    fn depth_renderable(&self, a: Attach) -> bool {
        match a {
            Attach::Renderbuffer(id) => self.renderbuffers.get(&id).is_some_and(|r| r.has_depth()),
            Attach::Texture { .. } => self.attach_format(a).is_some_and(|f| f.kind == Kind::Depth),
            Attach::None => false,
        }
    }
    fn stencil_renderable(&self, a: Attach) -> bool {
        match a {
            Attach::Renderbuffer(id) => self.renderbuffers.get(&id).is_some_and(|r| r.has_stencil()),
            Attach::Texture { .. } => self.attach_format(a).is_some_and(|f| f.layout == Layout::DepthStencil),
            Attach::None => false,
        }
    }
    /// `read_wide` to draw into: the texels leave the image where that saves a
    /// copy, and `write_wide` puts them back.
    fn take_wide(&mut self, a: Attach) -> Option<Vec<[u32; 4]>> {
        match a {
            Attach::Renderbuffer(id) if self.renderbuffers.get(&id).is_some_and(|r| !r.wide.is_empty()) => self.renderbuffers.get_mut(&id).map(|r| std::mem::take(&mut r.wide)),
            Attach::Texture { id, face, level, .. } if self.textures.get(&id)?.level(face, level)?.d == 1 => {
                let t = Arc::make_mut(self.textures.get_mut(&id)?);
                t.faces.get_mut(face)?.get_mut(level as usize)?.as_mut().map(|l| std::mem::take(&mut l.texels))
            }
            _ => self.read_wide(a),
        }
    }
    /// Canonical texels of an integer or float color attachment (GL orientation).
    fn read_wide(&self, a: Attach) -> Option<Vec<[u32; 4]>> {
        match a {
            // An sRGB renderbuffer is kept as bytes only.
            Attach::Renderbuffer(id) => self.renderbuffers.get(&id).map(|r| if r.wide.is_empty() { r.color.chunks_exact(4).map(|p| std::array::from_fn(|c| (p[c] as f32 / 255.).to_bits())).collect() } else { r.wide.clone() }),
            Attach::Texture { id, face, level, layer } => {
                let l = self.textures.get(&id)?.level(face, level)?;
                let plane = (l.w * l.h) as usize;
                l.texels.get(layer as usize * plane..(layer as usize + 1) * plane).map(|t| t.to_vec())
            }
            Attach::None => None,
        }
    }
    fn write_wide(&mut self, a: Attach, texels: Vec<[u32; 4]>) {
        match a {
            Attach::Renderbuffer(id) => {
                if let Some(r) = self.renderbuffers.get_mut(&id) {
                    if r.color.is_empty() {
                        r.wide = texels;
                    } else if r.color.len() == texels.len() * 4 {
                        for (byte, value) in r.color.iter_mut().zip(texels.iter().flatten()) {
                            *byte = (f32::from_bits(*value).clamp(0., 1.) * 255.).round() as u8;
                        }
                    }
                }
            }
            Attach::Texture { id, face, level, layer } => {
                if let Some(t) = self.textures.get_mut(&id).map(Arc::make_mut) {
                    if let Some(Some(l)) = t.faces.get_mut(face).and_then(|f| f.get_mut(level as usize)) {
                        let plane = (l.w * l.h) as usize;
                        if l.d == 1 && texels.len() == plane {
                            l.texels = texels;
                        } else if let Some(dst) = l.texels.get_mut(layer as usize * plane..(layer as usize + 1) * plane) {
                            if dst.len() == texels.len() {
                                dst.copy_from_slice(&texels);
                            }
                        }
                    }
                    t.refresh_surface_public();
                }
            }
            Attach::None => {}
        }
    }
    /// Kind of each draw buffer's image (None: no image or NONE).
    pub(super) fn draw_buffer_kinds(&self) -> [Option<BufferKind>; MAX_COLOR_ATTACHMENTS] {
        let mut out = [None; MAX_COLOR_ATTACHMENTS];
        if self.draw_framebuffer == 0 {
            out[0] = Some(BufferKind::Normalized);
            return out;
        }
        let f = &self.framebuffers[&self.draw_framebuffer];
        for i in 0..MAX_COLOR_ATTACHMENTS {
            if f.draw_buffers[i] != gl::NONE && !f.colors[i].is_none() {
                out[i] = self.attach_format(f.colors[i]).map(|fmt| buffer_kind(&fmt)).or(Some(BufferKind::Normalized));
            }
        }
        out
    }
    /// Kind of the read buffer's color image.
    pub(super) fn read_buffer_kind(&self) -> BufferKind {
        self.read_color_format().map_or(BufferKind::Normalized, |f| buffer_kind(&f))
    }
    /// The read buffer's color image as canonical texels, when it is integer or float.
    pub(super) fn read_wide_image(&self) -> Option<(u32, u32, format::Format, Vec<[u32; 4]>)> {
        if self.read_framebuffer == 0 {
            return None;
        }
        let a = self.read_attachment(self.read_framebuffer)?;
        let fmt = self.attach_format(a).filter(|f| wide_format(f) && !f.srgb)?;
        let (w, h) = self.attach_size(a)?;
        Some((w, h, fmt, self.read_wide(a)?))
    }
    /// What `read_wide_image` describes, without the texels.
    pub(super) fn read_wide_info(&self) -> Option<(u32, u32, format::Format)> {
        if self.read_framebuffer == 0 {
            return None;
        }
        let a = self.read_attachment(self.read_framebuffer)?;
        let fmt = self.attach_format(a).filter(|f| wide_format(f) && !f.srgb)?;
        let (w, h) = self.attach_size(a)?;
        self.attachment_exists(a).then_some((w, h, fmt))
    }
    /// Whether reading the attachment's image would find one.
    fn attachment_exists(&self, a: Attach) -> bool {
        match a {
            Attach::Renderbuffer(id) => self.renderbuffers.contains_key(&id),
            Attach::Texture { id, face, level, layer } => self.textures.get(&id).and_then(|t| t.level(face, level)).is_some_and(|l| (layer as usize + 1) * (l.w * l.h) as usize <= (l.w * l.h) as usize * l.d as usize),
            Attach::None => false,
        }
    }
    /// Whether this texture image is attached to the read framebuffer.
    pub(super) fn read_framebuffer_holds(&self, texture: u32, face: usize, level: u32) -> bool {
        self.framebuffers.get(&self.read_framebuffer).is_some_and(|f| {
            f.colors.iter().chain([&f.depth, &f.stencil]).any(|a| matches!(*a, Attach::Texture { id, face: f, level: l, .. } if id == texture && f == face && l == level))
        })
    }
    /// The size `read_buffer` answers, after the same checks, without reading.
    pub(super) fn read_source_size(&self) -> Result<(u32, u32)> {
        if self.framebuffer_status(self.read_framebuffer) != gl::FRAMEBUFFER_COMPLETE {
            return Err(Error::InvalidFramebufferOperation);
        }
        if self.read_framebuffer == 0 {
            if !self.default_read_color {
                return Err(Error::InvalidOperation);
            }
            return Ok((self.width, self.height));
        }
        let a = self.read_attachment(self.read_framebuffer).ok_or(Error::InvalidOperation)?;
        self.attach_size(a).filter(|_| self.attachment_exists(a)).ok_or(Error::InvalidOperation)
    }
    /// The size of what is drawn into: the framebuffer object's, else the
    /// drawing buffer's.
    pub(super) fn draw_size(&self) -> (u32, u32) {
        match self.framebuffers.get(&self.draw_framebuffer) {
            Some(f) => f.colors.iter().chain([&f.depth, &f.stencil]).find_map(|a| self.attach_size(*a)).unwrap_or((0, 0)),
            None => (self.width, self.height),
        }
    }
    /// Reads a color attachment as RGBA8 in GL orientation.
    fn read_color(&self, a: Attach) -> Option<Image> {
        match a {
            Attach::Renderbuffer(id) => {
                let r = self.renderbuffers.get(&id)?;
                if r.color.len() != r.width as usize * r.height as usize * 4 {
                    // Integer/float storage: only texel paths read it.
                    return Some(Image { width: r.width, height: r.height, bytes: vec![0; r.width as usize * r.height as usize * 4] });
                }
                Some(Image { width: r.width, height: r.height, bytes: r.color.clone() })
            }
            Attach::Texture { id, face, level, layer } => {
                let l = self.textures.get(&id)?.level(face, level)?;
                let plane = (l.w * l.h) as usize;
                let start = layer as usize * plane;
                let bytes = l.texels.get(start..start + plane)?.iter().flat_map(|t| t.map(|c| (f32::from_bits(c).clamp(0.0, 1.0) * 255.0).round() as u8)).collect();
                Some(Image { width: l.w, height: l.h, bytes })
            }
            Attach::None => None,
        }
    }
    /// Writes RGBA8 bytes (GL orientation) back into a color attachment, quantized to its format.
    fn write_color(&mut self, a: Attach, bytes: &[u8]) {
        match a {
            Attach::Renderbuffer(id) => {
                if let Some(r) = self.renderbuffers.get_mut(&id) {
                    let bits = renderbuffer_bits(r.format).unwrap_or([8; 6]);
                    for (dst, src) in r.color.chunks_exact_mut(4).zip(bytes.chunks_exact(4)) {
                        for k in 0..4 {
                            dst[k] = if bits[k] == 0 { if k == 3 { 255 } else { 0 } } else { quantize_bits(src[k], bits[k]) };
                        }
                    }
                }
            }
            Attach::Texture { id, face, level, layer } => {
                if let Some(t) = self.textures.get_mut(&id).map(Arc::make_mut) {
                    if let Some(Some(l)) = t.faces.get_mut(face).and_then(|f| f.get_mut(level as usize)) {
                        let plane = (l.w * l.h) as usize;
                        let start = layer as usize * plane;
                        let fmt = l.fmt;
                        for (t, p) in l.texels[start..start + plane].iter_mut().zip(bytes.chunks_exact(4)) {
                            *t = format::from_rgba(format::rgba8_to_float(p), &fmt);
                        }
                    }
                    t.refresh_surface_public();
                }
            }
            Attach::None => {}
        }
    }
    fn take_depth(&mut self, a: Attach) -> Vec<f32> {
        match a {
            Attach::Renderbuffer(id) => self.renderbuffers.get_mut(&id).map(|r| std::mem::take(&mut r.depth)).unwrap_or_default(),
            Attach::Texture { id, face, level, layer } => self
                .textures
                .get(&id)
                .and_then(|t| t.level(face, level))
                .map(|l| {
                    let plane = (l.w * l.h) as usize;
                    l.texels[layer as usize * plane..(layer as usize + 1) * plane].iter().map(|t| f32::from_bits(t[0])).collect()
                })
                .unwrap_or_default(),
            Attach::None => Vec::new(),
        }
    }
    fn put_depth(&mut self, a: Attach, depth: Vec<f32>) {
        match a {
            Attach::Renderbuffer(id) => {
                if let Some(r) = self.renderbuffers.get_mut(&id) {
                    r.depth = depth;
                }
            }
            Attach::Texture { id, face, level, layer } => {
                if let Some(Some(l)) = self.textures.get_mut(&id).map(Arc::make_mut).and_then(|t| t.faces.get_mut(face)).and_then(|f| f.get_mut(level as usize)) {
                    let plane = (l.w * l.h) as usize;
                    for (t, d) in l.texels[layer as usize * plane..(layer as usize + 1) * plane].iter_mut().zip(depth) {
                        t[0] = d.to_bits();
                    }
                }
            }
            Attach::None => {}
        }
    }
    fn take_stencil(&mut self, a: Attach) -> Vec<u8> {
        match a {
            Attach::Renderbuffer(id) => self.renderbuffers.get_mut(&id).map(|r| std::mem::take(&mut r.stencil)).unwrap_or_default(),
            Attach::Texture { id, face, level, layer } => self
                .textures
                .get(&id)
                .and_then(|t| t.level(face, level))
                .map(|l| {
                    let plane = (l.w * l.h) as usize;
                    l.texels[layer as usize * plane..(layer as usize + 1) * plane].iter().map(|t| t[1] as u8).collect()
                })
                .unwrap_or_default(),
            Attach::None => Vec::new(),
        }
    }
    fn put_stencil(&mut self, a: Attach, stencil: Vec<u8>) {
        match a {
            Attach::Renderbuffer(id) => {
                if let Some(r) = self.renderbuffers.get_mut(&id) {
                    r.stencil = stencil;
                }
            }
            Attach::Texture { id, face, level, layer } => {
                if let Some(Some(l)) = self.textures.get_mut(&id).map(Arc::make_mut).and_then(|t| t.faces.get_mut(face)).and_then(|f| f.get_mut(level as usize)) {
                    let plane = (l.w * l.h) as usize;
                    for (t, s) in l.texels[layer as usize * plane..(layer as usize + 1) * plane].iter_mut().zip(stencil) {
                        t[1] = s as u32;
                    }
                }
            }
            Attach::None => {}
        }
    }

    // ------------------------------------------------------------------ blits
    /// GLES 3.0 §4.3.3 blitFramebuffer for color, depth and stencil.
    pub fn blit_framebuffer(&mut self, source: [i32; 4], destination: [i32; 4], mask: u32, filter: u32) -> Result<()> {
        if self.context_version != 2 {
            return Err(Error::InvalidOperation);
        }
        if mask & !(gl::COLOR_BUFFER_BIT | gl::DEPTH_BUFFER_BIT | gl::STENCIL_BUFFER_BIT) != 0 {
            return Err(Error::InvalidValue);
        }
        if !matches!(filter, gl::NEAREST | gl::LINEAR) {
            return Err(Error::InvalidEnum);
        }
        if filter == gl::LINEAR && mask & (gl::DEPTH_BUFFER_BIT | gl::STENCIL_BUFFER_BIT) != 0 {
            return Err(Error::InvalidOperation);
        }
        for f in [self.read_framebuffer, self.draw_framebuffer] {
            if self.framebuffer_status(f) != gl::FRAMEBUFFER_COMPLETE {
                return Err(Error::InvalidFramebufferOperation);
            }
        }
        let s = source.map(i64::from);
        let d = destination.map(i64::from);
        let spans = [s[2] - s[0], s[3] - s[1], d[2] - d[0], d[3] - d[1]];
        if spans.iter().any(|span| span.abs() > i32::MAX as i64) {
            return Err(Error::InvalidValue);
        }
        let read = self.read_framebuffer;
        let draw = self.draw_framebuffer;
        if read == 0 {
            self.flush_deferred();
        }
        self.before_default_write();
        let src_color = self.read_attachment(read);
        // Destination color images: every enabled draw buffer.
        let dst_colors: Vec<Option<Attach>> = if draw == 0 {
            vec![if self.default_draw_color { None } else { Some(Attach::None) }]
        } else {
            let f = &self.framebuffers[&draw];
            (0..MAX_COLOR_ATTACHMENTS).filter(|i| f.draw_buffers[*i] != gl::NONE).map(|i| Some(f.colors[i])).filter(|a| a.is_some_and(|a| !a.is_none())).collect()
        };
        let color = mask & gl::COLOR_BUFFER_BIT != 0 && !dst_colors.is_empty() && !(draw == 0 && !self.default_draw_color);
        if color && src_color.is_none() && !(read == 0 && self.default_read_color) {
            return Err(Error::InvalidOperation);
        }
        if color {
            if let Some(src) = src_color {
                if dst_colors.iter().any(|d| *d == Some(src) && !src.is_none()) {
                    return Err(Error::InvalidOperation);
                }
            }
        }
        if color && read == 0 && draw == 0 {
            return Err(Error::InvalidOperation);
        }
        if color {
            // ES 3.0 §4.3.3: integer images only blit to images of the same signedness,
            // with NEAREST filtering.
            let src_kind = self.read_buffer_kind();
            for kind in self.draw_buffer_kinds().iter().flatten() {
                let int_src = matches!(src_kind, BufferKind::Int | BufferKind::Uint);
                let int_dst = matches!(kind, BufferKind::Int | BufferKind::Uint);
                if (int_src || int_dst) && *kind != src_kind {
                    return Err(Error::InvalidOperation);
                }
            }
            if matches!(src_kind, BufferKind::Int | BufferKind::Uint) && filter == gl::LINEAR {
                return Err(Error::InvalidOperation);
            }
        }
        let depth_attach = |c: &Context, f: u32| -> Option<Attach> {
            if f == 0 { c.default_depth_channel.then_some(Attach::None) } else { Some(c.framebuffers[&f].depth).filter(|a| !a.is_none()) }
        };
        // Depth format of a framebuffer's depth image (the default one is 24-bit).
        let depth_format = |c: &Context, f: u32| -> u32 {
            match depth_attach(c, f) {
                Some(Attach::Renderbuffer(id)) => c.renderbuffers.get(&id).map_or(0, |r| if r.format == gl::DEPTH_STENCIL { gl::DEPTH24_STENCIL8 } else { r.format }),
                Some(a @ Attach::Texture { .. }) => c.attach_format(a).map_or(0, |f| f.internal),
                Some(Attach::None) => gl::DEPTH_COMPONENT24,
                None => 0,
            }
        };
        let wants_depth = mask & gl::DEPTH_BUFFER_BIT != 0 && depth_attach(self, draw).is_some();
        if wants_depth && depth_attach(self, read).is_none() {
            return Err(Error::InvalidOperation);
        }
        if wants_depth && depth_format(self, read) != depth_format(self, draw) && !(depth_format(self, read) == gl::DEPTH_COMPONENT24 && depth_format(self, draw) == gl::DEPTH24_STENCIL8 || depth_format(self, read) == gl::DEPTH24_STENCIL8 && depth_format(self, draw) == gl::DEPTH_COMPONENT24) {
            return Err(Error::InvalidOperation);
        }
        let depth = wants_depth;
        if depth && read != 0 && draw != 0 && depth_attach(self, read) == depth_attach(self, draw) {
            return Err(Error::InvalidOperation);
        }
        // The same stencil image cannot be both source and destination.
        if mask & gl::STENCIL_BUFFER_BIT != 0 && read != 0 && draw != 0 {
            let (rs, ds) = (self.framebuffers[&read].stencil, self.framebuffers[&draw].stencil);
            if !rs.is_none() && rs == ds {
                return Err(Error::InvalidOperation);
            }
        }
        if (!color && !depth) || spans.contains(&0) {
            return Ok(());
        }
        if self.remote {
            let mask = if color { gl::COLOR_BUFFER_BIT } else { 0 } | if depth { gl::DEPTH_BUFFER_BIT } else { 0 };
            return self.device_call(|d, cx| d.blit(cx, source, destination, mask, filter));
        }
        let src_img = if color {
            self.read_image_of(read)?
        } else {
            let (w, h) = if read == 0 { (self.width, self.height) } else { self.attach_size(self.framebuffers[&read].depth).unwrap_or((0, 0)) };
            Image { width: w, height: h, bytes: Vec::new() }
        };
        let src_depth: Option<(Vec<f32>, bool)> = if depth {
            Some(if read == 0 { (self.depth.clone(), false) } else {
                let a = self.framebuffers[&read].depth;
                let d = self.take_depth(a);
                let copy = d.clone();
                self.put_depth(a, d);
                (copy, true)
            })
        } else { None };
        let ax = BlitAxis { source: s[0], source_span: spans[0], destination: d[0], destination_span: spans[2] };
        let ay = BlitAxis { source: s[1], source_span: spans[1], destination: d[1], destination_span: spans[3] };
        let (scissor_on, scissor) = (self.scissor_enabled, self.scissor);
        let alpha = self.alpha_channel;
        let src_wide = if color { self.read_wide_image() } else { None };
        // sRGB images are decoded before filtering and encoded on write (ES 3.0 §4.3.3).
        let srgb = |c: &Context, a: Attach| c.attach_format(a).is_some_and(|f| f.srgb);
        let src_srgb = src_color.is_some_and(|a| srgb(self, a));
        let mut dst_srgb = [false; MAX_COLOR_ATTACHMENTS];
        if draw != 0 {
            for (i, a) in self.framebuffers[&draw].colors.iter().enumerate() {
                dst_srgb[i] = srgb(self, *a);
            }
        }
        self.with_draw_framebuffer_raw(|ctx| {
            let (w, h) = (ctx.width as i64, ctx.height as i64);
            let mut rect = [d[0].min(d[2]).max(0), d[1].min(d[3]).max(0), d[0].max(d[2]).min(w), d[1].max(d[3]).min(h)];
            if scissor_on {
                rect = [rect[0].max(scissor[0]), rect[1].max(scissor[1]), rect[2].min(scissor[0] + scissor[2]), rect[3].min(scissor[1] + scissor[3])];
            }
            for y in rect[1]..rect[3] {
                let Some(sy) = ay.at(y, src_img.height) else { continue };
                for x in rect[0]..rect[2] {
                    let Some(sx) = ax.at(x, src_img.width) else { continue };
                    let at = ctx.pixel_index(x, y);
                    if color && src_wide.is_some() {
                        // Integer and float sources copy texels (float LINEAR blits sample nearest).
                        let (sw, _, sfmt, stex) = src_wide.as_ref().unwrap();
                        let Some(&texel) = stex.get((sy.0 * *sw as i64 + sx.0) as usize) else { continue };
                        let float = sfmt.kind == Kind::Float;
                        for i in 0..MAX_COLOR_ATTACHMENTS {
                            if let Some(img) = ctx.wide_colors[i].as_mut() {
                                let value = if float { format::from_rgba(texel.map(|c| f32::from_bits(c) as f64), &img.fmt) } else { texel };
                                if let Some(t) = img.texels.get_mut(at) {
                                    *t = value;
                                }
                                continue;
                            }
                            let bytes = texel.map(|c| (f32::from_bits(c).clamp(0.0, 1.0) * 255.0).round() as u8);
                            let target = if i == 0 { Some(&mut ctx.rgba) } else { ctx.extra_colors.get_mut(i - 1).and_then(|e| e.as_mut()) };
                            if let (Some(target), true) = (target, float) {
                                if let Some(dst) = target.get_mut(at * 4..at * 4 + 4) {
                                    dst.copy_from_slice(&bytes);
                                }
                            }
                        }
                    } else if color {
                        let mut value = blit_sample(&src_img, sx, sy, filter == gl::LINEAR, src_srgb);
                        // Images can be empty (zero-sized attachments): write only texels that exist.
                        for img in ctx.wide_colors.iter_mut().flatten() {
                            let texel = color_texel(value.map(|c| (c / 255.0) as f32), &img.fmt);
                            if let Some(t) = img.texels.get_mut(at) {
                                *t = texel;
                            }
                        }
                        if (read == 0 || draw == 0) && !alpha {
                            value[3] = 255.;
                        }
                        if let Some(dst) = ctx.rgba.get_mut(at * 4..at * 4 + 4) {
                            dst.copy_from_slice(&blit_store(value, dst_srgb[0]));
                        }
                        for (i, img) in ctx.extra_colors.iter_mut().enumerate() {
                            if let Some(dst) = img.as_mut().and_then(|img| img.get_mut(at * 4..at * 4 + 4)) {
                                dst.copy_from_slice(&blit_store(value, dst_srgb[i + 1]));
                            }
                        }
                    }
                    if let Some((src, bottom_up)) = &src_depth {
                        let row = if *bottom_up { sy.0 } else { src_img.height as i64 - 1 - sy.0 };
                        let si = (row * src_img.width as i64 + sx.0) as usize;
                        if at < ctx.depth.len() && si < src.len() {
                            ctx.depth[at] = src[si];
                        }
                    }
                }
            }
            Ok(())
        })
    }
    fn read_attachment(&self, f: u32) -> Option<Attach> {
        if f == 0 {
            return None;
        }
        let fb = &self.framebuffers[&f];
        match fb.read_buffer {
            gl::NONE => None,
            b => Some(fb.colors[(b - gl::COLOR_ATTACHMENT0) as usize]).filter(|a| !a.is_none()),
        }
    }
    /// Color image of a read framebuffer in GL orientation.
    fn read_image_of(&self, f: u32) -> Result<Image> {
        if f == 0 {
            let (w, h) = (self.width, self.height);
            let mut bytes = vec![0u8; self.rgba.len()];
            for y in 0..h as usize {
                let src = (h as usize - 1 - y) * w as usize * 4;
                bytes[y * w as usize * 4..(y + 1) * w as usize * 4].copy_from_slice(&self.rgba[src..src + w as usize * 4]);
            }
            if !self.alpha_channel {
                for p in bytes.chunks_exact_mut(4) {
                    p[3] = 255;
                }
            }
            return Ok(Image { width: w, height: h, bytes });
        }
        let a = self.read_attachment(f).ok_or(Error::InvalidOperation)?;
        self.read_color(a).ok_or(Error::InvalidOperation)
    }

    // ------------------------------------------------------------------ buffer selection
    /// Whether the default drawing buffer has depth storage.
    pub fn set_depth_channel(&mut self, enabled: bool) {
        if std::mem::replace(&mut self.default_depth_channel, enabled) != enabled && self.remote {
            self.remote_drawing_buffer();
        }
    }
    pub fn draw_buffers(&mut self, buffers: &[u32]) -> Result<()> {
        self.alive()?;
        if self.context_version != 2 && !self.has_ext("WEBGL_draw_buffers") {
            return Err(Error::InvalidOperation);
        }
        if buffers.len() > MAX_COLOR_ATTACHMENTS {
            return Err(Error::InvalidValue);
        }
        if buffers.iter().any(|b| !matches!(*b, gl::NONE | gl::BACK | 0x8CE0..=0x8CFF)) {
            return Err(Error::InvalidEnum);
        }
        if self.draw_framebuffer == 0 {
            if buffers.len() != 1 || !matches!(buffers[0], gl::BACK | gl::NONE) {
                return Err(Error::InvalidOperation);
            }
            self.default_draw_color = buffers[0] == gl::BACK;
        } else {
            let mut list = [gl::NONE; MAX_COLOR_ATTACHMENTS];
            for (i, b) in buffers.iter().enumerate() {
                if *b != gl::NONE && *b != gl::COLOR_ATTACHMENT0 + i as u32 {
                    return Err(Error::InvalidOperation);
                }
                list[i] = *b;
            }
            self.framebuffers.get_mut(&self.draw_framebuffer).unwrap().draw_buffers = list;
        }
        Ok(())
    }
    pub fn read_buffer_select(&mut self, selection: u32) -> Result<()> {
        self.alive()?;
        if self.context_version != 2 {
            return Err(Error::InvalidOperation);
        }
        if !matches!(selection, gl::NONE | gl::BACK | 0x8CE0..=0x8CFF) {
            return Err(Error::InvalidEnum);
        }
        if self.read_framebuffer == 0 {
            if !matches!(selection, gl::BACK | gl::NONE) {
                return Err(Error::InvalidOperation);
            }
            self.default_read_color = selection == gl::BACK;
        } else {
            if selection == gl::BACK || (selection != gl::NONE && selection >= gl::COLOR_ATTACHMENT0 + MAX_COLOR_ATTACHMENTS as u32) {
                return Err(Error::InvalidOperation);
            }
            self.framebuffers.get_mut(&self.read_framebuffer).unwrap().read_buffer = selection;
        }
        Ok(())
    }
    pub fn read_buffer_selection(&self) -> Result<u32> {
        if self.context_version != 2 {
            return Err(Error::InvalidOperation);
        }
        Ok(if self.read_framebuffer == 0 {
            if self.default_read_color { gl::BACK } else { gl::NONE }
        } else {
            self.framebuffers[&self.read_framebuffer].read_buffer
        })
    }
    pub fn draw_buffer_selection(&self) -> Result<u32> {
        self.draw_buffer_selection_at(0)
    }
    pub fn draw_buffer_selection_at(&self, i: usize) -> Result<u32> {
        if self.context_version != 2 && !self.has_ext("WEBGL_draw_buffers") {
            return Err(Error::InvalidOperation);
        }
        Ok(if self.draw_framebuffer == 0 {
            if i == 0 && self.default_draw_color { gl::BACK } else { gl::NONE }
        } else {
            self.framebuffers[&self.draw_framebuffer].draw_buffers.get(i).copied().unwrap_or(gl::NONE)
        })
    }

    // ------------------------------------------------------------------ objects
    fn framebuffer_target(&self, target: u32) -> Result<u32> {
        match target {
            gl::FRAMEBUFFER => Ok(self.draw_framebuffer),
            gl::DRAW_FRAMEBUFFER if self.context_version == 2 => Ok(self.draw_framebuffer),
            gl::READ_FRAMEBUFFER if self.context_version == 2 => Ok(self.read_framebuffer),
            _ => Err(Error::InvalidEnum),
        }
    }
    pub fn framebuffer_binding(&self, target: u32) -> Result<u32> {
        self.framebuffer_target(target)
    }
    pub fn renderbuffer_binding(&self) -> u32 {
        self.renderbuffer_binding
    }
    pub fn create_framebuffer(&mut self) -> u32 {
        if self.framebuffers.len() >= MAX_OBJECTS {
            return 0;
        }
        let id = self.id();
        if id != 0 {
            self.framebuffers.insert(id, Framebuffer::default());
        }
        id
    }
    pub fn bind_framebuffer(&mut self, target: u32, id: u32) -> Result<()> {
        self.alive()?;
        self.framebuffer_target(target)?;
        if id != 0 && !self.framebuffers.contains_key(&id) {
            return Err(Error::InvalidOperation);
        }
        if target != gl::READ_FRAMEBUFFER {
            self.draw_framebuffer = id;
        }
        if target != gl::DRAW_FRAMEBUFFER {
            self.read_framebuffer = id;
        }
        Ok(())
    }
    pub fn delete_framebuffer(&mut self, id: u32) -> Result<()> {
        self.alive()?;
        if id == 0 {
            return Ok(());
        }
        self.framebuffers.remove(&id).ok_or(Error::InvalidValue)?;
        if self.draw_framebuffer == id {
            self.draw_framebuffer = 0;
        }
        if self.read_framebuffer == id {
            self.read_framebuffer = 0;
        }
        self.collect_framebuffer_resources()
    }
    pub fn create_renderbuffer(&mut self) -> u32 {
        if self.renderbuffers.len() >= MAX_OBJECTS {
            return 0;
        }
        let id = self.id();
        if id != 0 {
            self.renderbuffers.insert(id, Renderbuffer::default());
        }
        id
    }
    pub fn bind_renderbuffer(&mut self, target: u32, id: u32) -> Result<()> {
        self.alive()?;
        if target != gl::RENDERBUFFER {
            return Err(Error::InvalidEnum);
        }
        if id != 0 && self.renderbuffers.get(&id).is_none_or(|r| r.deleted) {
            return Err(Error::InvalidOperation);
        }
        self.renderbuffer_binding = id;
        Ok(())
    }
    pub fn renderbuffer_storage(&mut self, target: u32, format: u32, width: u32, height: u32) -> Result<()> {
        self.alive()?;
        self.renderbuffer_storage_multisample(target, 0, format, width, height)
    }
    pub fn renderbuffer_storage_multisample(&mut self, target: u32, samples: u32, format: u32, width: u32, height: u32) -> Result<()> {
        self.alive()?;
        if target != gl::RENDERBUFFER {
            return Err(Error::InvalidEnum);
        }
        let webgl1_formats = matches!(format, gl::RGBA4 | gl::RGB565 | gl::RGB5_A1 | gl::DEPTH_COMPONENT16 | gl::STENCIL_INDEX8 | gl::DEPTH_STENCIL);
        // Integer formats (WebGL 2) and float formats (EXT_color_buffer_float) store texels.
        // Multisampled packed depth-stencil storage is not available (WebGL 2 §5.x).
        if self.webgl2() && samples > 0 && format == gl::DEPTH_STENCIL {
            return Err(Error::InvalidOperation);
        }
        let wide = format::sized(format).filter(|f| {
            let legacy = format == gl::RGBA32F && self.has_ext("WEBGL_color_buffer_float") || format == gl::RGBA16F && self.has_ext("EXT_color_buffer_half_float");
            legacy && !self.webgl2() || self.webgl2() && wide_format(f) && ((matches!(f.kind, Kind::Int | Kind::Uint) && f.renderable) || (float_renderable(format) && self.has_ext("EXT_color_buffer_float")))
        });
        if wide.is_some_and(|f| matches!(f.kind, Kind::Int | Kind::Uint)) && samples > 0 {
            return Err(Error::InvalidOperation);
        }
        let bits = match wide {
            Some(_) => [0; 6],
            None => renderbuffer_bits(format).ok_or(Error::InvalidEnum)?,
        };
        if !webgl1_formats && !self.webgl2() && wide.is_none() {
            return Err(Error::InvalidEnum);
        }
        if samples > 4 {
            return Err(Error::InvalidOperation);
        }
        if width > MAX_DIMENSION || height > MAX_DIMENSION {
            return Err(Error::InvalidValue);
        }
        let n = dimensions(width, height)?;
        let id = self.renderbuffer_binding;
        let old = self.renderbuffers.get(&id).ok_or(Error::InvalidOperation)?.bytes();
        let color = bits[..4].iter().any(|b| *b > 0);
        let bytes = n * (if color { 4 } else { 0 } + if wide.is_some() { 16 } else { 0 } + if bits[4] > 0 { 4 } else { 0 } + if bits[5] > 0 { 1 } else { 0 });
        if self.renderbuffer_bytes.saturating_sub(old) + bytes > MAX_RENDERBUFFER_BYTES {
            return Err(Error::OutOfMemory);
        }
        let rb = self.renderbuffers.get_mut(&id).unwrap();
        rb.width = width;
        rb.height = height;
        rb.format = format;
        rb.samples = samples;
        if self.remote {
            rb.size = bytes;
            self.renderbuffer_bytes = self.renderbuffer_bytes.saturating_sub(old) + bytes;
            return self.device_call(|d, cx| d.renderbuffer(cx, id));
        }
        rb.color = if color { [0u8, 0, 0, if bits[3] == 0 { 255 } else { 0 }].repeat(n) } else { Vec::new() };
        rb.wide = match wide {
            Some(f) => vec![if matches!(f.kind, Kind::Int | Kind::Uint) { [0, 0, 0, 0] } else { format::from_rgba([0.0; 4], &f) }; n],
            None => Vec::new(),
        };
        rb.depth = if bits[4] > 0 { vec![1.0; n] } else { Vec::new() };
        rb.stencil = if bits[5] > 0 { vec![0; n] } else { Vec::new() };
        rb.size = bytes;
        self.renderbuffer_bytes = self.renderbuffer_bytes.saturating_sub(old) + bytes;
        Ok(())
    }
    pub fn renderbuffer_parameter(&self, target: u32, pname: u32) -> Result<u32> {
        if target != gl::RENDERBUFFER {
            return Err(Error::InvalidEnum);
        }
        let rb = self.renderbuffers.get(&self.renderbuffer_binding).ok_or(Error::InvalidOperation)?;
        let wide_bits = || {
            format::sized(rb.format).filter(wide_format).map(|f| {
                let present = |c: usize| match f.layout {
                    Layout::Red => c == 0,
                    Layout::Rg => c < 2,
                    Layout::Rgb => c < 3,
                    _ => true,
                };
                let size = |c: usize| if !present(c) { 0 } else if f.bits[c] == 0 { 32 } else { f.bits[c] };
                [size(0), size(1), size(2), size(3), 0, 0]
            })
        };
        let bits = if rb.width == 0 && rb.height == 0 && rb.color.is_empty() && rb.depth.is_empty() && rb.wide.is_empty() { [0; 6] } else { renderbuffer_bits(rb.format).or_else(wide_bits).unwrap_or([0; 6]) };
        Ok(match pname {
            gl::RENDERBUFFER_WIDTH => rb.width,
            gl::RENDERBUFFER_HEIGHT => rb.height,
            gl::RENDERBUFFER_INTERNAL_FORMAT => rb.format,
            gl::RENDERBUFFER_RED_SIZE => bits[0] as u32,
            gl::RENDERBUFFER_GREEN_SIZE => bits[1] as u32,
            gl::RENDERBUFFER_BLUE_SIZE => bits[2] as u32,
            gl::RENDERBUFFER_ALPHA_SIZE => bits[3] as u32,
            gl::RENDERBUFFER_DEPTH_SIZE => bits[4] as u32,
            gl::RENDERBUFFER_STENCIL_SIZE => bits[5] as u32,
            0x8CAB if self.webgl2() => rb.samples,
            _ => return Err(Error::InvalidEnum),
        })
    }
    pub fn delete_renderbuffer(&mut self, id: u32) -> Result<()> {
        self.alive()?;
        if id == 0 {
            return Ok(());
        }
        let rb = self.renderbuffers.get_mut(&id).ok_or(Error::InvalidValue)?;
        if rb.deleted {
            return Ok(());
        }
        rb.deleted = true;
        if self.renderbuffer_binding == id {
            self.renderbuffer_binding = 0;
        }
        for fb in [self.draw_framebuffer, self.read_framebuffer] {
            if let Some(f) = self.framebuffers.get_mut(&fb) {
                for a in f.colors.iter_mut().chain([&mut f.depth, &mut f.stencil]) {
                    if *a == Attach::Renderbuffer(id) {
                        *a = Attach::None;
                    }
                }
            }
        }
        self.collect_framebuffer_resources()
    }
    /// Stores `a` at `attachment`; DEPTH_STENCIL_ATTACHMENT sets both points.
    fn attach(&mut self, fb: u32, attachment: u32, a: Attach) -> Result<()> {
        let f = self.framebuffers.get_mut(&fb).unwrap();
        match attachment {
            gl::COLOR_ATTACHMENT0..=0x8CE3 => f.colors[(attachment - gl::COLOR_ATTACHMENT0) as usize] = a,
            gl::DEPTH_ATTACHMENT => f.depth = a,
            gl::STENCIL_ATTACHMENT => f.stencil = a,
            gl::DEPTH_STENCIL_ATTACHMENT => {
                f.depth = a;
                f.stencil = a;
            }
            _ => return Err(Error::InvalidEnum),
        }
        self.collect_framebuffer_resources()
    }
    fn check_attachment_point(&self, attachment: u32) -> Result<()> {
        let max_color = if self.webgl2() || self.has_ext("WEBGL_draw_buffers") { MAX_COLOR_ATTACHMENTS as u32 } else { 1 };
        match attachment {
            a if (gl::COLOR_ATTACHMENT0..gl::COLOR_ATTACHMENT0 + max_color).contains(&a) => Ok(()),
            gl::DEPTH_ATTACHMENT | gl::STENCIL_ATTACHMENT | gl::DEPTH_STENCIL_ATTACHMENT => Ok(()),
            _ => Err(Error::InvalidEnum),
        }
    }
    pub fn framebuffer_texture_2d(&mut self, target: u32, attachment: u32, textarget: u32, texture: u32, level: i32) -> Result<()> {
        self.alive()?;
        let fb = self.framebuffer_target(target)?;
        self.check_attachment_point(attachment)?;
        let face = match textarget {
            gl::TEXTURE_2D => 0,
            gl::TEXTURE_CUBE_MAP_POSITIVE_X..=0x851A => (textarget - gl::TEXTURE_CUBE_MAP_POSITIVE_X) as usize,
            _ => return Err(Error::InvalidEnum),
        };
        if fb == 0 {
            return Err(Error::InvalidOperation);
        }
        if texture == 0 {
            return self.attach(fb, attachment, Attach::None);
        }
        let t = self.textures.get(&texture).filter(|t| !t.deleted && t.bound).ok_or(Error::InvalidOperation)?;
        let expected = if textarget == gl::TEXTURE_2D { gl::TEXTURE_2D } else { gl::TEXTURE_CUBE_MAP };
        if t.target != expected {
            return Err(Error::InvalidOperation);
        }
        if level < 0 || (level != 0 && !self.webgl2()) || level as u32 > 12 {
            return Err(Error::InvalidValue);
        }
        self.attach(fb, attachment, Attach::Texture { id: texture, face, level: level as u32, layer: 0 })
    }
    /// framebufferTextureLayer (WebGL 2): a layer of a 3D or 2D array texture.
    pub fn framebuffer_texture_layer(&mut self, target: u32, attachment: u32, texture: u32, level: i32, layer: i32) -> Result<()> {
        self.alive()?;
        if !self.webgl2() {
            return Err(Error::InvalidOperation);
        }
        let fb = self.framebuffer_target(target)?;
        self.check_attachment_point(attachment)?;
        if fb == 0 {
            return Err(Error::InvalidOperation);
        }
        if texture == 0 {
            return self.attach(fb, attachment, Attach::None);
        }
        let t = self.textures.get(&texture).filter(|t| !t.deleted).ok_or(Error::InvalidOperation)?;
        if !matches!(t.target, gl::TEXTURE_3D | gl::TEXTURE_2D_ARRAY) {
            return Err(Error::InvalidOperation);
        }
        // Level and layer must exist for the texture's target (3D: 2048 deep, arrays: 256 layers).
        let (max_layers, max_levels) = if t.target == gl::TEXTURE_3D { (2048, 12) } else { (256, 13) };
        if level < 0 || level >= max_levels || layer < 0 || layer as u32 >= max_layers {
            return Err(Error::InvalidValue);
        }
        self.attach(fb, attachment, Attach::Texture { id: texture, face: 0, level: level as u32, layer: layer as u32 })
    }
    pub fn framebuffer_renderbuffer(&mut self, target: u32, attachment: u32, rbtarget: u32, renderbuffer: u32) -> Result<()> {
        self.alive()?;
        let fb = self.framebuffer_target(target)?;
        self.check_attachment_point(attachment)?;
        if rbtarget != gl::RENDERBUFFER {
            return Err(Error::InvalidEnum);
        }
        if fb == 0 {
            return Err(Error::InvalidOperation);
        }
        if renderbuffer != 0 && self.renderbuffers.get(&renderbuffer).is_none_or(|r| r.deleted) {
            return Err(Error::InvalidOperation);
        }
        let a = if renderbuffer == 0 { Attach::None } else { Attach::Renderbuffer(renderbuffer) };
        self.attach(fb, attachment, a)
    }
    /// Framebuffer completeness (GLES 2.0 §4.4.5, GLES 3.0 §4.4.4, WebGL 1 §6.6).
    pub(super) fn framebuffer_status(&self, id: u32) -> u32 {
        if id == 0 {
            return gl::FRAMEBUFFER_COMPLETE;
        }
        let fb = &self.framebuffers[&id];
        let attached: Vec<Attach> = fb.colors.iter().copied().chain([fb.depth, fb.stencil]).filter(|a| !a.is_none()).collect();
        if attached.is_empty() {
            return gl::FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT;
        }
        let mut sizes = Vec::new();
        for (i, a) in fb.colors.iter().enumerate() {
            if a.is_none() {
                continue;
            }
            let _ = i;
            match self.attach_size(*a) {
                Some((w, h)) if w > 0 && h > 0 && self.color_renderable(*a) => sizes.push((w, h)),
                _ => return gl::FRAMEBUFFER_INCOMPLETE_ATTACHMENT,
            }
            if let Attach::Texture { id, layer, face, level } = a {
                let l = self.textures[id].level(*face, *level).unwrap();
                if *layer >= l.d {
                    return gl::FRAMEBUFFER_INCOMPLETE_ATTACHMENT;
                }
            }
        }
        if !fb.depth.is_none() {
            match self.attach_size(fb.depth) {
                // WEBGL_depth_texture: a DEPTH_STENCIL texture only goes to DEPTH_STENCIL_ATTACHMENT.
                Some(_) if !self.webgl2() && fb.depth.texture().is_some() && fb.stencil != fb.depth && self.stencil_renderable(fb.depth) => return gl::FRAMEBUFFER_INCOMPLETE_ATTACHMENT,
                Some((w, h)) if w > 0 && h > 0 && self.depth_renderable(fb.depth) && self.attachment_exists(fb.depth) => sizes.push((w, h)),
                _ => return gl::FRAMEBUFFER_INCOMPLETE_ATTACHMENT,
            }
        }
        if !fb.stencil.is_none() {
            match self.attach_size(fb.stencil) {
                Some(_) if !self.webgl2() && fb.stencil.texture().is_some() && fb.stencil != fb.depth => return gl::FRAMEBUFFER_INCOMPLETE_ATTACHMENT,
                Some((w, h)) if w > 0 && h > 0 && self.stencil_renderable(fb.stencil) && self.attachment_exists(fb.stencil) => sizes.push((w, h)),
                _ => return gl::FRAMEBUFFER_INCOMPLETE_ATTACHMENT,
            }
        }
        if sizes.windows(2).any(|p| p[0] != p[1]) {
            // WebGL 2 keeps WebGL 1's rule: all attachments have the same size.
            return gl::FRAMEBUFFER_INCOMPLETE_DIMENSIONS;
        }
        // Separate depth and stencil images are unsupported (WebGL requires one depth-stencil image).
        if !fb.depth.is_none() && !fb.stencil.is_none() && fb.depth != fb.stencil {
            return gl::FRAMEBUFFER_UNSUPPORTED;
        }
        // Color attachments must not be the same image twice.
        let colors: Vec<Attach> = fb.colors.iter().copied().filter(|a| !a.is_none()).collect();
        for (i, a) in colors.iter().enumerate() {
            if colors[..i].contains(a) {
                return gl::FRAMEBUFFER_UNSUPPORTED;
            }
        }
        gl::FRAMEBUFFER_COMPLETE
    }
    pub fn check_framebuffer_status(&self, target: u32) -> Result<u32> {
        Ok(self.framebuffer_status(self.framebuffer_target(target)?))
    }
    pub fn framebuffer_attachment_parameter(&self, target: u32, attachment: u32, pname: u32) -> Result<u32> {
        let id = self.framebuffer_target(target)?;
        if id == 0 {
            // Default framebuffer queries (WebGL 2): BACK, DEPTH, STENCIL.
            if !self.webgl2() {
                return Err(Error::InvalidOperation);
            }
            // A depth or stencil buffer the context was created without is
            // an attachment of type NONE: only its type and name (zero) can
            // be queried (OpenGL ES 3.0 §6.1.13).
            let present = match attachment {
                gl::BACK => true,
                gl::DEPTH => self.default_depth_channel,
                gl::STENCIL => self.stencil_channel,
                _ => return Err(Error::InvalidEnum),
            };
            if !present {
                return match pname {
                    gl::FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE => Ok(gl::NONE),
                    gl::FRAMEBUFFER_ATTACHMENT_OBJECT_NAME => Ok(0),
                    0x8210..=0x8217 => Err(Error::InvalidOperation),
                    _ => Err(Error::InvalidEnum),
                };
            }
            return match (attachment, pname) {
                (gl::BACK | gl::DEPTH | gl::STENCIL, gl::FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE) => Ok(0x8218),
                (gl::BACK, 0x8212..=0x8215) => Ok(if pname == 0x8215 && !self.alpha_channel { 0 } else { 8 }),
                (gl::DEPTH, 0x8216) => Ok(if self.default_depth_channel { 24 } else { 0 }),
                (gl::STENCIL, 0x8217) => Ok(if self.has_default_stencil() { 8 } else { 0 }),
                (gl::BACK | gl::DEPTH | gl::STENCIL, 0x8211) => Ok(gl::UNSIGNED_NORMALIZED),
                (gl::BACK | gl::DEPTH | gl::STENCIL, 0x8210) => Ok(gl::LINEAR),
                (gl::BACK | gl::DEPTH | gl::STENCIL, _) => Err(Error::InvalidEnum),
                _ => Err(Error::InvalidEnum),
            };
        }
        self.check_attachment_point(attachment).map_err(|_| Error::InvalidEnum)?;
        let f = &self.framebuffers[&id];
        // FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE
        let component_type = self.webgl2() || self.has_ext("WEBGL_color_buffer_float") || self.has_ext("EXT_color_buffer_half_float");
        let a = match attachment {
            gl::COLOR_ATTACHMENT0..=0x8CE3 => f.colors[(attachment - gl::COLOR_ATTACHMENT0) as usize],
            gl::DEPTH_ATTACHMENT => f.depth,
            gl::STENCIL_ATTACHMENT => f.stencil,
            _ => {
                // DEPTH_STENCIL_ATTACHMENT: one image for both, and no single
                // component type (OpenGL ES 3.0 §6.1.13).
                if f.depth != f.stencil || (pname == 0x8211 && component_type) {
                    return Err(Error::InvalidOperation);
                }
                f.depth
            }
        };
        let fmt = self.attach_format(a);
        let rb_bits = a.renderbuffer().and_then(|r| self.renderbuffers.get(&r)).and_then(|r| renderbuffer_bits(r.format));
        Ok(match (a, pname) {
            (_, gl::FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE) => match a {
                Attach::None => gl::NONE,
                Attach::Texture { .. } => gl::TEXTURE,
                Attach::Renderbuffer(_) => gl::RENDERBUFFER,
            },
            (Attach::None, gl::FRAMEBUFFER_ATTACHMENT_OBJECT_NAME) => 0,
            (Attach::None, _) => return Err(if self.webgl2() { Error::InvalidOperation } else { Error::InvalidEnum }),
            (Attach::Texture { id, .. }, gl::FRAMEBUFFER_ATTACHMENT_OBJECT_NAME) => id,
            (Attach::Renderbuffer(id), gl::FRAMEBUFFER_ATTACHMENT_OBJECT_NAME) => id,
            (Attach::Texture { level, .. }, gl::FRAMEBUFFER_ATTACHMENT_TEXTURE_LEVEL) => level,
            (Attach::Texture { id, face, .. }, gl::FRAMEBUFFER_ATTACHMENT_TEXTURE_CUBE_MAP_FACE) => {
                if self.textures.get(&id).is_some_and(|t| t.target == gl::TEXTURE_CUBE_MAP) { gl::TEXTURE_CUBE_MAP_POSITIVE_X + face as u32 } else { 0 }
            }
            (Attach::Texture { layer, .. }, 0x8CD4) if self.webgl2() => layer,
            (_, 0x8212..=0x8217) if self.webgl2() => {
                let k = (pname - 0x8212) as usize;
                match rb_bits {
                    Some(b) => b[k] as u32,
                    None => fmt.map_or(0, |f| match k {
                        0..=3 => match f.layout {
                            Layout::Depth | Layout::DepthStencil => 0,
                            Layout::Red => (k == 0) as u32 * f.bits[0].max(8) as u32,
                            Layout::Rg => (k < 2) as u32 * f.bits[k].max(8) as u32,
                            Layout::Rgb => (k < 3) as u32 * f.bits[k].max(8) as u32,
                            _ => if f.bits[k] == 0 { 32 } else { f.bits[k] as u32 },
                        },
                        4 => if f.kind == Kind::Depth { if f.bits[0] == 0 { 32 } else { f.bits[0] as u32 } } else { 0 },
                        _ => (f.layout == Layout::DepthStencil) as u32 * 8,
                    }),
                }
            }
            (_, 0x8211) if component_type => match fmt {
                Some(f) if f.kind == Kind::Int => gl::INT,
                Some(f) if f.kind == Kind::Uint => gl::UNSIGNED_INT,
                Some(f) if f.float => gl::FLOAT,
                Some(f) if f.signed => 0x8F9C,
                _ => gl::UNSIGNED_NORMALIZED,
            },
            (_, 0x8210) if self.webgl2() => if fmt.is_some_and(|f| f.srgb) { 0x8C40 } else { gl::LINEAR },
            _ => return Err(Error::InvalidEnum),
        })
    }
    pub fn framebuffer_bits(&self, pname: u32) -> Result<u32> {
        let f = self.framebuffers.get(&self.draw_framebuffer).ok_or(Error::InvalidOperation)?;
        let color = f.colors[0];
        Ok(match pname {
            0x0D52..=0x0D55 => {
                let k = (pname - 0x0D52) as usize;
                match color {
                    Attach::None => 0,
                    Attach::Renderbuffer(id) => self.renderbuffers.get(&id).and_then(|r| renderbuffer_bits(r.format)).map_or(0, |b| b[k] as u32),
                    _ => self.attach_format(color).map_or(0, |f| if f.layout == Layout::Rgb && k == 3 { 0 } else { f.bits[k].max(1) as u32 }),
                }
            }
            0x0D56 => {
                if f.depth.is_none() { 0 } else { f.depth.renderbuffer().and_then(|r| self.renderbuffers.get(&r)).and_then(|r| renderbuffer_bits(r.format)).map_or(24, |b| b[4] as u32) }
            }
            0x0D57 => if f.stencil.is_none() { 0 } else { 8 },
            _ => return Err(Error::InvalidEnum),
        })
    }
    pub fn read_dimensions(&self) -> Result<(u32, u32)> {
        if self.remote {
            return self.read_source_size();
        }
        let (w, h, _, _) = self.read_buffer()?;
        Ok((w, h))
    }
    /// Whether the default drawing buffer holds a stencil value per pixel.
    fn has_default_stencil(&self) -> bool {
        self.stencil_channel && self.width != 0 && self.height != 0
    }
    /// Whether the draw framebuffer has a stencil image.
    pub(super) fn draw_has_stencil(&self) -> bool {
        if self.draw_framebuffer == 0 {
            return self.stencil_channel;
        }
        self.framebuffers.get(&self.draw_framebuffer).is_some_and(|f| !f.stencil.is_none())
    }
    /// Format of the color image copies read from (the default framebuffer is RGBA8 or RGB8).
    pub(super) fn read_color_format(&self) -> Option<format::Format> {
        if self.read_framebuffer == 0 {
            return format::sized(if self.alpha_channel { gl::RGBA8 } else { gl::RGB8 });
        }
        self.read_attachment(self.read_framebuffer).and_then(|a| self.attach_format(a))
    }
    pub fn reads_default_framebuffer(&self) -> bool {
        self.read_framebuffer == 0
    }
    /// The color image readPixels/copyTex read: (width, height, RGBA8 bytes, bottom-up).
    pub(super) fn read_buffer(&self) -> Result<(u32, u32, Cow<'_, [u8]>, bool)> {
        if self.framebuffer_status(self.read_framebuffer) != gl::FRAMEBUFFER_COMPLETE {
            return Err(Error::InvalidFramebufferOperation);
        }
        if self.read_framebuffer == 0 {
            if !self.default_read_color {
                return Err(Error::InvalidOperation);
            }
            return Ok((self.width, self.height, Cow::Borrowed(&self.rgba), false));
        }
        let a = self.read_attachment(self.read_framebuffer).ok_or(Error::InvalidOperation)?;
        let img = self.read_color(a).ok_or(Error::InvalidOperation)?;
        Ok((img.width, img.height, Cow::Owned(img.bytes), true))
    }
    /// Textures currently attached for drawing (sampling them is a feedback loop).
    pub(super) fn draw_color_texture(&self) -> Option<u32> {
        let f = self.framebuffers.get(&self.draw_framebuffer)?;
        f.colors.iter().find_map(|a| a.texture())
    }
    pub(super) fn draw_textures(&self) -> Vec<u32> {
        let Some(f) = self.framebuffers.get(&self.draw_framebuffer) else { return Vec::new() };
        f.colors.iter().chain([&f.depth, &f.stencil]).filter_map(|a| a.texture()).collect()
    }
    pub(super) fn pixel_index(&self, x: i64, y: i64) -> usize {
        let row = if self.drawing_to_texture { y } else { self.height as i64 - 1 - y };
        (row * self.width as i64 + x) as usize
    }
    pub(super) fn stored_depth(&self, value: f32) -> f32 {
        match self.depth_bits {
            16 => (clamp(value) * 65535.).round() / 65535.,
            24 => (clamp(value) * 16777215.).round() / 16777215.,
            _ => value,
        }
    }
    /// Makes the draw framebuffer's images current for the operation.
    pub(super) fn with_draw_framebuffer<T>(&mut self, op: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        if self.drawing_to_texture {
            return op(self);
        }
        if self.draw_framebuffer == 0 {
            let saved = (self.depth_test, self.depth_mask, self.color_mask);
            self.depth_test &= self.default_depth_channel;
            self.depth_mask &= self.default_depth_channel;
            if !self.default_draw_color {
                self.color_mask = [false; 4];
            }
            let result = op(self);
            (self.depth_test, self.depth_mask, self.color_mask) = saved;
            return result;
        }
        if self.framebuffer_status(self.draw_framebuffer) != gl::FRAMEBUFFER_COMPLETE {
            return Err(Error::InvalidFramebufferOperation);
        }
        self.with_draw_framebuffer_raw(op)
    }
    fn with_draw_framebuffer_raw<T>(&mut self, op: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let fbid = self.draw_framebuffer;
        // The device draws into the attachments themselves.
        if fbid == 0 || self.remote {
            return op(self);
        }
        let f = &self.framebuffers[&fbid];
        let (colors, depth_a, stencil_a, draw_buffers) = (f.colors, f.depth, f.stencil, f.draw_buffers);
        let size = colors.iter().chain([&depth_a, &stencil_a]).find_map(|a| self.attach_size(*a)).unwrap_or((0, 0));
        // Images for each draw buffer that selects an attached color image.
        let mut images: Vec<Option<(Attach, Vec<u8>)>> = Vec::new();
        // Integer and float images are drawn as texels instead of RGBA8 bytes.
        let mut wide: [Option<WideImage>; MAX_COLOR_ATTACHMENTS] = Default::default();
        let mut wide_attach = [Attach::None; MAX_COLOR_ATTACHMENTS];
        for i in 0..MAX_COLOR_ATTACHMENTS {
            let a = colors[i];
            let selected = draw_buffers[i] != gl::NONE && !a.is_none();
            if let Some(fmt) = self.attach_format(a).filter(|f| selected && wide_format(f)) {
                wide[i] = self.take_wide(a).map(|texels| WideImage { fmt, texels });
                wide_attach[i] = a;
                images.push(None);
                continue;
            }
            images.push(if selected { self.read_color(a).map(|img| (a, img.bytes)) } else { None });
        }
        let n = size.0 as usize * size.1 as usize;
        let primary = images[0].as_ref().map(|(_, b)| b.clone());
        let mut extra: Vec<Option<Vec<u8>>> = images[1..].iter().map(|i| i.as_ref().map(|(_, b)| b.clone())).collect();
        let depth = if depth_a.is_none() { Vec::new() } else { self.take_depth(depth_a) };
        let depth_bits = match depth_a {
            Attach::Renderbuffer(id) => self.renderbuffers.get(&id).and_then(|r| renderbuffer_bits(r.format)).map_or(24, |b| b[4]),
            Attach::Texture { .. } => self.attach_format(depth_a).map_or(24, |f| if f.bits[0] == 16 { 16 } else if f.float { 32 } else { 24 }),
            Attach::None => 32,
        };
        let stencil = if stencil_a.is_none() { Vec::new() } else if stencil_a == depth_a && matches!(stencil_a, Attach::Texture { .. }) { self.take_stencil(stencil_a) } else { self.take_stencil(stencil_a) };
        let old_rgba = std::mem::replace(&mut self.rgba, primary.clone().unwrap_or_else(|| vec![0; n * 4]));
        let old_depth = std::mem::replace(&mut self.depth, depth);
        let old_stencil = std::mem::replace(&mut self.stencil, stencil);
        std::mem::swap(&mut self.extra_colors, &mut extra);
        std::mem::swap(&mut self.wide_colors, &mut wide);
        let old_size = (self.width, self.height);
        let old_state = (self.alpha_channel, self.depth_test, self.depth_mask, self.color_mask, self.depth_bits);
        self.width = size.0;
        self.height = size.1;
        self.alpha_channel = true;
        self.depth_test &= !depth_a.is_none();
        self.depth_mask &= !depth_a.is_none();
        self.depth_bits = depth_bits;
        // Without any color image nothing is written (draw buffer 0 may be NONE while
        // later ones still take outputs).
        if primary.is_none() && self.extra_colors.iter().all(|e| e.is_none()) && self.wide_colors.iter().all(|w| w.is_none()) {
            self.color_mask = [false; 4];
        }
        self.drawing_to_texture = true;
        // A panic while the images are taken out (WebGL calls catch them and the
        // page keeps running) must still put them back.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| op(self)));
        self.drawing_to_texture = false;
        self.width = old_size.0;
        self.height = old_size.1;
        (self.alpha_channel, self.depth_test, self.depth_mask, self.color_mask, self.depth_bits) = old_state;
        let rgba = std::mem::replace(&mut self.rgba, old_rgba);
        let depth = std::mem::replace(&mut self.depth, old_depth);
        let stencil = std::mem::replace(&mut self.stencil, old_stencil);
        std::mem::swap(&mut self.extra_colors, &mut extra);
        std::mem::swap(&mut self.wide_colors, &mut wide);
        for (attach, image) in wide_attach.into_iter().zip(wide) {
            if let Some(image) = image {
                self.write_wide(attach, image.texels);
            }
        }
        if let Some(a) = images[0].as_ref().map(|(a, _)| *a) {
            self.write_color(a, &rgba);
        }
        for (i, img) in extra.into_iter().enumerate() {
            if let (Some(bytes), Some(a)) = (img, images[i + 1].as_ref().map(|(a, _)| *a)) {
                self.write_color(a, &bytes);
            }
        }
        if !depth_a.is_none() {
            self.put_depth(depth_a, depth);
        }
        if !stencil_a.is_none() {
            self.put_stencil(stencil_a, stencil);
        }
        result.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    }
    pub(super) fn detach_deleted_texture(&mut self, id: u32) {
        for fb in [self.draw_framebuffer, self.read_framebuffer] {
            if let Some(f) = self.framebuffers.get_mut(&fb) {
                for a in f.colors.iter_mut().chain([&mut f.depth, &mut f.stencil]) {
                    if a.texture() == Some(id) {
                        *a = Attach::None;
                    }
                }
            }
        }
    }
    pub(super) fn collect_framebuffer_resources(&mut self) -> Result<()> {
        let used = |c: &Context, f: &dyn Fn(Attach) -> bool| c.framebuffers.values().any(|fb| fb.colors.iter().chain([&fb.depth, &fb.stencil]).any(|a| f(*a)));
        let textures: Vec<u32> = self.textures.iter().filter(|(id, t)| t.deleted && !used(self, &|a| a.texture() == Some(**id))).map(|(&id, _)| id).collect();
        for id in textures {
            self.texture_bytes = self.texture_bytes.saturating_sub(self.textures.remove(&id).unwrap().bytes());
            self.release(device::Resource::Texture(id))?;
        }
        let renderbuffers: Vec<u32> = self.renderbuffers.iter().filter(|(id, r)| r.deleted && !used(self, &|a| a.renderbuffer() == Some(**id))).map(|(&id, _)| id).collect();
        for id in renderbuffers {
            self.renderbuffer_bytes = self.renderbuffer_bytes.saturating_sub(self.renderbuffers.remove(&id).unwrap().bytes());
            self.release(device::Resource::Renderbuffer(id))?;
        }
        Ok(())
    }
}

fn srgb_decode8(v: u8) -> f64 {
    let c = v as f64 / 255.;
    255. * if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}
fn srgb_encode8(v: f64) -> u8 {
    let l = (v / 255.).clamp(0., 1.);
    ((if l <= 0.0031308 { l * 12.92 } else { 1.055 * l.powf(1. / 2.4) - 0.055 }) * 255.).round() as u8
}
/// A blit source sample in linear space, 0..255 per channel.
fn blit_sample(img: &Image, x: (i64, f64), y: (i64, f64), linear: bool, srgb: bool) -> [f64; 4] {
    let texel = |px: i64, py: i64| -> [f64; 4] {
        let p = img.at(px, py);
        std::array::from_fn(|k| if srgb && k < 3 { srgb_decode8(p[k]) } else { p[k] as f64 })
    };
    if !linear {
        return texel(x.0, y.0);
    }
    let axis = |(pixel, fraction): (i64, f64), limit: u32| {
        let (lo, weight) = if fraction < 0.5 { (pixel - 1, fraction + 0.5) } else { (pixel, fraction - 0.5) };
        (lo.clamp(0, limit as i64 - 1), (lo + 1).clamp(0, limit as i64 - 1), weight)
    };
    let (x0, x1, fx) = axis(x, img.width);
    let (y0, y1, fy) = axis(y, img.height);
    let c = [texel(x0, y0), texel(x1, y0), texel(x0, y1), texel(x1, y1)];
    std::array::from_fn(|k| {
        let bottom = c[0][k] * (1. - fx) + c[1][k] * fx;
        let top = c[2][k] * (1. - fx) + c[3][k] * fx;
        bottom * (1. - fy) + top * fy
    })
}
fn blit_store(v: [f64; 4], srgb: bool) -> [u8; 4] {
    std::array::from_fn(|k| if srgb && k < 3 { srgb_encode8(v[k]) } else { v[k].round().clamp(0., 255.) as u8 })
}

#[cfg(test)]
impl Context {
    /// The format rules of a renderbuffer against what its planes say.
    pub(crate) fn check_renderbuffer_rules(&self, id: u32) {
        let r = &self.renderbuffers[&id];
        let what = format!("{:#x} {}x{}", r.format, r.width, r.height);
        assert_eq!(r.has_color(), !r.color.is_empty() || !r.wide.is_empty(), "color {what}");
        assert_eq!(r.has_depth(), !r.depth.is_empty(), "depth {what}");
        assert_eq!(r.has_stencil(), !r.stencil.is_empty(), "stencil {what}");
        assert_eq!(r.bytes(), r.color.len() + r.wide.len() * 16 + r.depth.len() * 4 + r.stencil.len(), "bytes {what}");
    }
}
