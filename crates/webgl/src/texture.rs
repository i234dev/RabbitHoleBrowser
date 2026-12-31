//! Texture objects (GLES 3.0 §3.8): 2D, cube map, 3D and 2D array textures
//! with mipmap levels in any WebGL format, and sampling for shaders.
//!
//! Every level keeps canonical texels (see [`crate::format`]). A level-0
//! RGBA8 2D texture also keeps a byte mirror in `pixels`, which framebuffers
//! render into; rendering marks the texels stale and they are rebuilt.
use super::*;
use crate::format::{self, Format, Kind, Layout};
use crate::glsl::types::SamplerDim;

pub const MAX_TEXTURE_UNITS: u32 = 16;
pub(crate) const MAX_TEXTURE_BYTES: usize = 256 * 1024 * 1024;
/// MAX_3D_TEXTURE_SIZE, as browsers report it; memory stays bounded by MAX_TEXTURE_BYTES.
pub(crate) const MAX_3D: u32 = 2048;
pub(crate) const MAX_LAYERS: u32 = 256;

#[derive(Clone, Debug)]
pub(super) struct Level {
    pub w: u32,
    pub h: u32,
    pub d: u32,
    pub fmt: Format,
    pub texels: Vec<[u32; 4]>,
}

impl Level {
    /// Size and format, without the texels.
    fn shape(&self) -> Level {
        Level { texels: Vec::new(), ..*self }
    }
}

/// Pixel-store state for uploads (WebGL 1 §5.14.8, WebGL 2 §5.36).
#[derive(Clone, Copy, Debug)]
pub struct Unpack {
    pub alignment: u32,
    pub row_length: u32,
    pub image_height: u32,
    pub skip_pixels: u32,
    pub skip_rows: u32,
    pub skip_images: u32,
    pub flip_y: bool,
    pub premultiply: bool,
}
/// ES 3.0 §3.8.3: the skipped pixels and rows must fit in UNPACK_ROW_LENGTH and
/// (for 3D uploads) UNPACK_IMAGE_HEIGHT when those are set.
fn check_unpack_rect(w: u32, h: u32, three: bool, unpack: &Unpack) -> Result<()> {
    // A zero ROW_LENGTH / IMAGE_HEIGHT means the width / height of the upload.
    let row_length = if unpack.row_length > 0 { unpack.row_length } else { w };
    if unpack.skip_pixels as u64 + w as u64 > row_length as u64 {
        return Err(Error::InvalidOperation);
    }
    let image_height = if unpack.image_height > 0 { unpack.image_height } else { h };
    if three && unpack.skip_rows as u64 + h as u64 > image_height as u64 {
        return Err(Error::InvalidOperation);
    }
    Ok(())
}
impl Unpack {
    /// IMAGE_HEIGHT and SKIP_IMAGES only apply to 3D and array uploads.
    fn for_target(&self, three: bool) -> Unpack {
        if three { *self } else { Unpack { image_height: 0, skip_images: 0, ..*self } }
    }
}
impl Default for Unpack {
    fn default() -> Self {
        Unpack { alignment: 4, row_length: 0, image_height: 0, skip_pixels: 0, skip_rows: 0, skip_images: 0, flip_y: false, premultiply: false }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Texture {
    /// TEXTURE_2D, TEXTURE_CUBE_MAP, TEXTURE_3D or TEXTURE_2D_ARRAY; 0 until first bound.
    pub(super) target: u32,
    /// `faces[face][level]`; cube maps have six faces.
    pub(super) faces: Vec<Vec<Option<Level>>>,
    /// Render surface mirror of 2D level 0 (RGBA8), used by framebuffers.
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) pixels: Vec<u8>,
    pub(super) deleted: bool,
    pub(super) bound: bool,
    pub(super) min: u32,
    pub(super) mag: u32,
    pub(super) wrap_s: u32,
    pub(super) wrap_t: u32,
    pub(super) wrap_r: u32,
    pub(super) base_level: u32,
    pub(super) max_level: u32,
    pub(super) min_lod: f32,
    pub(super) max_lod: f32,
    pub(super) compare_mode: u32,
    pub(super) compare_func: u32,
    pub(super) immutable_levels: u32,
    pub(super) anisotropy: f32,
}
impl Default for Texture {
    fn default() -> Self {
        Self {
            target: 0,
            faces: vec![Vec::new()],
            width: 0,
            height: 0,
            pixels: Vec::new(),
            deleted: false,
            bound: false,
            min: gl::NEAREST_MIPMAP_LINEAR,
            mag: gl::LINEAR,
            wrap_s: gl::REPEAT,
            wrap_t: gl::REPEAT,
            wrap_r: gl::REPEAT,
            base_level: 0,
            max_level: 1000,
            min_lod: -1000.0,
            max_lod: 1000.0,
            compare_mode: gl::NONE,
            compare_func: gl::LEQUAL,
            immutable_levels: 0,
            anisotropy: 1.0,
        }
    }
}

/// Sampling state: a texture's own parameters or a bound sampler object's.
#[derive(Clone, Copy, Debug)]
pub(super) struct Params {
    pub min: u32,
    pub mag: u32,
    pub wrap_s: u32,
    pub wrap_t: u32,
    pub wrap_r: u32,
    pub min_lod: f32,
    pub max_lod: f32,
    pub compare_mode: u32,
    pub compare_func: u32,
    pub anisotropy: f32,
}
/// State shared by texture binding and the translated shader's private
/// sampler uniform. A missing binding uses a black texture and has no levels.
#[cfg(any(feature = "gles", test))]
#[derive(Clone, Copy, Debug)]
pub(crate) struct Sampling {
    pub texture: u32,
    pub base: u32,
    pub max: u32,
    pub kind: Kind,
    pub params: Params,
}

#[cfg(any(feature = "gles", test))]
impl Sampling {
    /// Last relative level, lower and upper LOD clamps, mipmap filter
    /// (base only, nearest level or linear interpolation).
    pub fn uniform(binding: Option<&Self>) -> [f32; 4] {
        let Some(s) = binding else { return [-1.0, 0.0, 0.0, 0.0] };
        let p = s.params;
        let mode = match p.min {
            gl::NEAREST | gl::LINEAR => 0.0,
            gl::NEAREST_MIPMAP_NEAREST | gl::LINEAR_MIPMAP_NEAREST => 1.0,
            _ => 2.0,
        };
        [(s.max - s.base) as f32, p.min_lod.max(-1000.0), p.max_lod.min(1000.0), mode]
    }
}

impl Params {
    fn mipmapped(&self) -> bool {
        !matches!(self.min, gl::NEAREST | gl::LINEAR)
    }
}

impl Default for Params {
    fn default() -> Self {
        Params { min: gl::NEAREST_MIPMAP_LINEAR, mag: gl::LINEAR, wrap_s: gl::REPEAT, wrap_t: gl::REPEAT, wrap_r: gl::REPEAT, min_lod: -1000.0, max_lod: 1000.0, compare_mode: gl::NONE, compare_func: gl::LEQUAL, anisotropy: 1.0 }
    }
}

impl Texture {
    pub(super) fn params(&self) -> Params {
        Params { min: self.min, mag: self.mag, wrap_s: self.wrap_s, wrap_t: self.wrap_t, wrap_r: self.wrap_r, min_lod: self.min_lod, max_lod: self.max_lod, compare_mode: self.compare_mode, compare_func: self.compare_func, anisotropy: self.anisotropy }
    }
    pub(super) fn level(&self, face: usize, level: u32) -> Option<&Level> {
        self.faces.get(face)?.get(level as usize)?.as_ref()
    }
    /// Bytes counted against the texture budget, from the sizes: a remote
    /// context counts the same without holding the texels.
    pub(super) fn bytes(&self) -> usize {
        let levels = self.faces.iter().flatten().flatten().map(|l| l.w as usize * l.h as usize * l.d as usize * 16).sum::<usize>();
        levels + self.level(0, 0).filter(|l| self.mirrored(l)).map_or(0, |l| l.w as usize * l.h as usize * 4)
    }
    /// Whether level 0 has a byte mirror in `pixels`.
    fn mirrored(&self, l: &Level) -> bool {
        self.target == gl::TEXTURE_2D && l.fmt.kind == Kind::Float && !l.fmt.float && !l.fmt.signed && l.fmt.layout == Layout::Rgba && l.fmt.bits == [8; 4]
    }
    /// Rebuilds the byte mirror of level 0 for framebuffers.
    fn refresh_surface(&mut self) {
        let mut pixels = std::mem::take(&mut self.pixels);
        (self.width, self.height) = self.level(0, 0).map_or((0, 0), |l| (l.w, l.h));
        match self.level(0, 0).filter(|l| self.mirrored(l)) {
            Some(l) => {
                pixels.resize(l.texels.len() * 4, 0);
                mirror_texels(&l.texels, &mut pixels);
            }
            None => pixels.clear(),
        }
        self.pixels = pixels;
    }
    /// The same after a change in one rectangle of level 0 alone.
    fn refresh_surface_region(&mut self, at: [usize; 2], size: [usize; 2]) {
        let whole = self.width as usize * self.height as usize * 4;
        if self.level(0, 0).is_none_or(|l| !self.mirrored(l) || l.texels.len() * 4 != whole) || self.pixels.len() != whole {
            return self.refresh_surface();
        }
        let mut pixels = std::mem::take(&mut self.pixels);
        if let Some(l) = self.level(0, 0) {
            for y in at[1]..at[1] + size[1] {
                let from = y * l.w as usize + at[0];
                mirror_texels(&l.texels[from..from + size[0]], &mut pixels[from * 4..(from + size[0]) * 4]);
            }
        }
        self.pixels = pixels;
    }
    pub(super) fn refresh_surface_public(&mut self) {
        self.refresh_surface();
    }
    /// Copies rendered bytes back into level 0 texels.
    pub(super) fn pull_surface(&mut self) {
        let pixels = std::mem::take(&mut self.pixels);
        if let Some(Some(l)) = self.faces.get_mut(0).and_then(|f| f.get_mut(0)) {
            for (t, p) in l.texels.iter_mut().zip(pixels.chunks_exact(4)) {
                *t = [0, 1, 2, 3].map(|i| (p[i] as f32 / 255.0).to_bits());
            }
        }
        self.pixels = pixels;
    }
    fn effective_max_level(&self) -> u32 {
        if self.immutable_levels > 0 {
            self.max_level.min(self.immutable_levels - 1)
        } else {
            self.max_level
        }
    }
    fn min_base_filter(p: &Params) -> u32 {
        match p.min {
            gl::LINEAR | gl::LINEAR_MIPMAP_NEAREST | gl::LINEAR_MIPMAP_LINEAR => gl::LINEAR,
            _ => gl::NEAREST,
        }
    }
    /// Texture completeness (GLES 3.0 §3.8.13) for the given context version.
    pub(super) fn complete(&self, p: &Params, webgl1: bool) -> bool {
        #[cfg(test)]
        COMPLETE_CALLS.with(|c| c.set(c.get() + 1));
        let Some(b) = self.sampled_base(p, webgl1) else { return false };
        !p.mipmapped() || self.mipmap_range(b).1
    }

    /// The nonempty base image shared by generation and sampling.
    fn base_image(&self) -> Option<&Level> {
        let b = self.level(0, self.base_level)?;
        if b.w == 0 || b.h == 0 || b.d == 0 {
            return None;
        }
        if self.target == gl::TEXTURE_CUBE_MAP {
            for f in 0..6 {
                let l = self.level(f, self.base_level)?;
                if l.w != b.w || l.h != b.h || l.w != l.h || l.fmt != b.fmt {
                    return None;
                }
            }
        }
        Some(b)
    }

    /// Completeness apart from the mipmap chain.
    fn sampled_base(&self, p: &Params, webgl1: bool) -> Option<&Level> {
        let b = self.base_image()?;
        let filtered = p.mag == gl::LINEAR || matches!(p.min, gl::LINEAR | gl::LINEAR_MIPMAP_LINEAR | gl::LINEAR_MIPMAP_NEAREST | gl::NEAREST_MIPMAP_LINEAR);
        let compare = p.compare_mode == gl::COMPARE_REF_TO_TEXTURE && b.fmt.kind == Kind::Depth;
        if filtered && !b.fmt.filterable && !compare {
            return None;
        }
        if webgl1 {
            let npot = !b.w.is_power_of_two() || !b.h.is_power_of_two();
            if npot && (p.mipmapped() || p.wrap_s != gl::CLAMP_TO_EDGE || p.wrap_t != gl::CLAMP_TO_EDGE) {
                return None;
            }
        }
        Some(b)
    }

    /// Last contiguous, correctly sized image and whether the chain reaches
    /// its required end. A 2D array keeps its layer count at every level.
    fn mipmap_range(&self, b: &Level) -> (u32, bool) {
        let (mut w, mut h, mut d) = (b.w, b.h, b.d);
        let mut level = self.base_level;
        let last = self.effective_max_level();
        let three = self.target == gl::TEXTURE_3D;
        while (w > 1 || h > 1 || (three && d > 1)) && level < last {
            w = (w / 2).max(1);
            h = (h / 2).max(1);
            if three {
                d = (d / 2).max(1);
            }
            for face in 0..self.faces.len() {
                match self.level(face, level + 1) {
                    Some(l) if l.w == w && l.h == h && l.d == d && l.fmt == b.fmt => {}
                    _ => return (level, false),
                }
            }
            level += 1;
        }
        (level, true)
    }
}

/// Canonical texels as the bytes of the mirror.
fn mirror_texels(texels: &[[u32; 4]], bytes: &mut [u8]) {
    for (t, b) in texels.iter().zip(bytes.chunks_exact_mut(4)) {
        for (c, b) in t.iter().zip(b) {
            *b = (f32::from_bits(*c).clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }
}

fn target_slot(target: u32) -> Option<usize> {
    match target {
        gl::TEXTURE_2D => Some(0),
        gl::TEXTURE_CUBE_MAP => Some(1),
        gl::TEXTURE_3D => Some(2),
        gl::TEXTURE_2D_ARRAY => Some(3),
        _ => None,
    }
}

/// Bytes a client image of w×h×d occupies under `unpack` (GLES 3.0 §3.7.2).
pub(crate) fn image_layout(w: u32, h: u32, d: u32, format: u32, ty: u32, u: &Unpack) -> (usize, usize, usize, usize) {
    let bpp = format::pixel_bytes(format, ty);
    let row_pixels = if u.row_length > 0 { u.row_length } else { w } as usize;
    let a = u.alignment.max(1) as usize;
    let row = (row_pixels * bpp).div_ceil(a) * a;
    let rows = if u.image_height > 0 { u.image_height } else { h } as usize;
    // Saturating: a size nothing can hold must stay one (no data is that long).
    let image = row.saturating_mul(rows);
    let start = (u.skip_images as usize).saturating_mul(image).saturating_add((u.skip_rows as usize).saturating_mul(row)).saturating_add(u.skip_pixels as usize * bpp);
    let needed = if w == 0 || h == 0 || d == 0 { 0 } else { start.saturating_add((d as usize - 1).saturating_mul(image)).saturating_add((h as usize - 1).saturating_mul(row)).saturating_add(w as usize * bpp) };
    (bpp, row, image, needed.max(start))
}

/// Which of R, G, B and A a layout stores (luminance is read from red).
fn channels(layout: Layout) -> [bool; 4] {
    match layout {
        Layout::Red | Layout::Luminance => [true, false, false, false],
        Layout::Rg => [true, true, false, false],
        Layout::Rgb => [true, true, true, false],
        Layout::Rgba => [true; 4],
        Layout::Alpha => [false, false, false, true],
        Layout::LuminanceAlpha => [true, false, false, true],
        _ => [false; 4],
    }
}

/// Texels of a DOM source, which must all be there.
fn rgba8_texels(w: u32, h: u32, d: u32, rgba: &[u8]) -> Result<usize> {
    let n = (w as usize).saturating_mul(h as usize).saturating_mul(d as usize);
    if rgba.len() < n.saturating_mul(4) {
        return Err(Error::InvalidOperation);
    }
    Ok(n)
}

/// The texel of a pixel of a DOM source, its color multiplied by its alpha.
fn premultiplied(p: [u8; 4], fmt: &Format) -> [u32; 4] {
    let mut v = format::rgba8_to_float(&p);
    for c in 0..3 {
        v[c] *= v[3];
    }
    format::from_framebuffer_rgba(v, fmt)
}

/// ES 3.0 §3.8.5: integer copies to the same signedness, float to float, with
/// the sizes of the source's channels.
fn check_wide_copy(fmt: &Format, source: &Format) -> Result<()> {
    let compatible = match source.kind {
        Kind::Int | Kind::Uint => fmt.kind == source.kind,
        _ => fmt.kind == Kind::Float && fmt.float,
    };
    let (need, have) = (channels(fmt.layout), channels(source.layout));
    if !compatible || (0..4).any(|c| need[c] && (!have[c] || fmt.bits[c] != source.bits[c])) {
        return Err(Error::InvalidOperation);
    }
    Ok(())
}

/// An integer or float read buffer's texel as one of `fmt`.
fn wide_texel(t: [u32; 4], fmt: &Format) -> [u32; 4] {
    if fmt.float {
        return format::from_framebuffer_rgba(t.map(|c| f32::from_bits(c) as f64), fmt);
    }
    let signed = fmt.kind == Kind::Int;
    let mut v: [u32; 4] = std::array::from_fn(|c| {
        let bits = fmt.bits[c];
        if bits == 0 || bits >= 32 { return t[c]; }
        let mask = (1u32 << bits) - 1;
        let x = t[c] & mask;
        if signed && x & (1 << (bits - 1)) != 0 { x | !mask } else { x }
    });
    format::mask_layout(&mut v, fmt.layout, 0, 1);
    v
}

fn err_from(code: u32) -> Error {
    match code {
        gl::INVALID_ENUM => Error::InvalidEnum,
        gl::INVALID_VALUE => Error::InvalidValue,
        _ => Error::InvalidOperation,
    }
}

impl Context {
    pub(super) fn webgl2(&self) -> bool {
        self.max_glsl_version >= 300
    }
    pub fn create_texture(&mut self) -> u32 {
        if self.textures.len() >= 4096 {
            return 0;
        }
        let id = self.id();
        if id != 0 {
            self.textures.insert(id, Arc::default());
        }
        id
    }
    pub fn active_texture(&mut self, unit: u32) -> Result<()> {
        self.alive()?;
        if !(gl::TEXTURE0..gl::TEXTURE0 + MAX_TEXTURE_UNITS).contains(&unit) {
            return Err(Error::InvalidEnum);
        }
        self.active_texture_unit = (unit - gl::TEXTURE0) as usize;
        Ok(())
    }
    fn check_target(&self, target: u32) -> Result<usize> {
        match target_slot(target) {
            Some(s) if s < 2 || self.webgl2() => Ok(s),
            _ => Err(Error::InvalidEnum),
        }
    }
    pub fn bind_texture(&mut self, target: u32, id: u32) -> Result<()> {
        self.alive()?;
        let slot = self.check_target(target)?;
        if id != 0 {
            let t = self.textures.get_mut(&id).filter(|t| !t.deleted).ok_or(Error::InvalidOperation)?;
            if t.target != 0 && t.target != target {
                return Err(Error::InvalidOperation);
            }
            // (Binding what is bound already changes nothing: no copy of a
            // texture a recorded draw holds.)
            if t.target == 0 || !t.bound {
                let t = Arc::make_mut(t);
                if t.target == 0 {
                    t.target = target;
                    if target == gl::TEXTURE_CUBE_MAP {
                        t.faces = vec![Vec::new(); 6];
                    }
                }
                t.bound = true;
            }
        }
        let unit = self.active_texture_unit;
        if slot == 0 {
            self.bound_textures[unit] = id;
        } else {
            self.bound_other[unit][slot - 1] = id;
        }
        Ok(())
    }
    fn unit_texture(&self, unit: usize, slot: usize) -> u32 {
        if slot == 0 {
            self.bound_textures.get(unit).copied().unwrap_or(0)
        } else {
            self.bound_other.get(unit).map_or(0, |b| b[slot - 1])
        }
    }
    /// Evaluates the completeness of the sampled texture of every active sampler once,
    /// before a draw; shading then reads the result instead of re-checking every level
    /// for every sample.
    pub(super) fn prime_completeness(&mut self, e: &Executable, memory: &Memory) {
        let mut cache = std::mem::take(&mut self.complete_cache);
        cache.clear();
        for (unit, ty) in e.samplers(memory) {
            let slot = sampler_slot(&ty);
            if cache.iter().any(|&(u, s, _)| u == unit && s == slot) {
                continue;
            }
            let id = self.unit_texture(unit as usize, slot);
            if let Some(t) = self.textures.get(&id) {
                let ok = t.complete(&self.unit_params(unit, t), !self.webgl2());
                cache.push((unit, slot, ok));
            }
        }
        self.complete_cache = cache;
    }
    /// Completeness of `t` as sampled on `unit`: the value computed for the current draw
    /// when there is one.
    fn texture_complete(&self, unit: u32, slot: usize, t: &Texture, p: &Params) -> bool {
        match self.complete_cache.iter().find(|&&(u, s, _)| u == unit && s == slot) {
            Some(&(_, _, ok)) => ok,
            None => t.complete(p, !self.webgl2()),
        }
    }
    /// Sampling parameters on `unit`: the bound sampler object's, else the texture's.
    pub(super) fn unit_params(&self, unit: u32, t: &Texture) -> Params {
        match self.bound_samplers.get(unit as usize).and_then(|id| self.samplers.get(id)) {
            Some(sampler) => *sampler,
            None => t.params(),
        }
    }
    /// The driver needs the last defined image even when a non-mipmapped
    /// filter lets the texture pass completeness with only a base image.
    /// Get that limit and the completeness verdict in one walk.
    #[cfg(any(feature = "gles", test))]
    fn held_mipmaps(&self, id: u32, t: &Texture, b: &Level) -> Option<(u32, bool)> {
        let base = t.base_level;
        if base > t.effective_max_level() {
            return None;
        }
        // Immutable allocation is sent as a whole based on level zero.
        let held = |level, image: &Level| {
            self.device_holds(device::Image { texture: id, face: 0, level }, image)
        };
        if !held(base, b) || (base != 0 && t.immutable_levels != 0 && !held(0, t.level(0, 0)?)) {
            return None;
        }
        let (last, complete) = t.mipmap_range(b);
        if last != base && !held(last, t.level(0, last)?) {
            return None;
        }
        Some((last, complete))
    }

    #[cfg(any(feature = "gles", test))]
    pub(crate) fn device_levels(&self, id: u32) -> Option<(u32, u32)> {
        let t = self.textures.get(&id)?;
        let (last, _) = self.held_mipmaps(id, t, t.base_image()?)?;
        Some((t.base_level, last))
    }

    #[cfg(any(feature = "gles", test))]
    pub(crate) fn device_sampling(&self, unit: u32, slot: usize) -> Option<Sampling> {
        if slot > 3 {
            return None;
        }
        let texture = self.unit_texture(unit as usize, slot);
        let t = self.textures.get(&texture)?;
        let params = self.unit_params(unit, t);
        let b = t.sampled_base(&params, !self.webgl2())?;
        let (max, complete) = self.held_mipmaps(texture, t, b)?;
        if params.mipmapped() && !complete {
            return None;
        }
        Some(Sampling { texture, base: t.base_level, max, kind: b.fmt.kind, params })
    }

    /// Texture bound to the active unit for `target` (a cube face selects the cube map).
    /// What the texture bound to `target` holds, as budgets count it.
    pub(crate) fn bound_texture_bytes(&self, target: u32) -> usize {
        self.bound_texture(target).ok().and_then(|(id, _)| self.textures.get(&id)).map_or(0, |t| t.bytes())
    }
    pub(crate) fn bound_texture(&self, target: u32) -> Result<(u32, usize)> {
        let (bind, face) = match target {
            gl::TEXTURE_CUBE_MAP_POSITIVE_X..=0x851A => (gl::TEXTURE_CUBE_MAP, (target - gl::TEXTURE_CUBE_MAP_POSITIVE_X) as usize),
            _ => (target, 0),
        };
        let slot = self.check_target(bind)?;
        let id = self.unit_texture(self.active_texture_unit, slot);
        if id == 0 {
            return Err(Error::InvalidOperation);
        }
        Ok((id, face))
    }
    fn max_levels(&self, target: u32) -> u32 {
        let size = if target == gl::TEXTURE_3D { MAX_3D } else { MAX_DIMENSION };
        32 - size.leading_zeros()
    }

    /// texImage2D/texImage3D with client data (`None` allocates zeroed storage).
    #[allow(clippy::too_many_arguments)]
    pub fn tex_image(&mut self, target: u32, level: i32, internal: u32, w: i32, h: i32, d: i32, border: i32, format: u32, ty: u32, data: Option<&[u8]>, unpack: &Unpack) -> Result<()> {
        self.alive()?;
        let three = matches!(target, gl::TEXTURE_3D | gl::TEXTURE_2D_ARRAY);
        let face_target = matches!(target, gl::TEXTURE_CUBE_MAP_POSITIVE_X..=0x851A);
        if !(face_target || target == gl::TEXTURE_2D || three) {
            return Err(Error::InvalidEnum);
        }
        let (id, face) = self.bound_texture(target)?;
        let fmt = self.resolve_format(internal, format, ty)?;
        if level < 0 || w < 0 || h < 0 || d < 0 || border != 0 || level as u32 >= self.max_levels(target) {
            return Err(Error::InvalidValue);
        }
        // WEBGL_depth_texture: one 2D level, and only rendering fills it.
        if fmt.kind == Kind::Depth && !self.webgl2() && (target != gl::TEXTURE_2D || level != 0 || data.is_some()) {
            return Err(Error::InvalidOperation);
        }
        let (w, h, d) = (w as u32, h as u32, if three { d as u32 } else { 1 });
        if data.is_some() {
            check_unpack_rect(w, h, three, unpack)?;
        }
        let max = if target == gl::TEXTURE_3D { MAX_3D } else { MAX_DIMENSION } >> level;
        if w > max || h > max || (target == gl::TEXTURE_3D && d > max) || (target == gl::TEXTURE_2D_ARRAY && d > MAX_LAYERS) {
            return Err(Error::InvalidValue);
        }
        if face_target && w != h {
            return Err(Error::InvalidValue);
        }
        if !self.webgl2() && level > 0 && (!w.is_power_of_two() || !h.is_power_of_two()) {
            return Err(Error::InvalidValue);
        }
        if fmt.kind == Kind::Depth && target == gl::TEXTURE_3D {
            return Err(Error::InvalidOperation);
        }
        if self.textures[&id].immutable_levels > 0 {
            return Err(Error::InvalidOperation);
        }
        let unpack = unpack.for_target(three);
        if self.remote {
            let n = self.check_client(w, h, d, format, ty, data, &unpack)?;
            let pixels = match data.filter(|_| n > 0) {
                Some(data) => Some(self.client_pixels(w, h, d, format, ty, &fmt, data, &unpack)?),
                None => None,
            };
            return self.store_remote_level(id, face, level as u32, Level { w, h, d, fmt, texels: Vec::new() }, pixels);
        }
        let texels = self.decode(w, h, d, format, ty, &fmt, data, &unpack)?;
        self.store_level(id, face, level as u32, Level { w, h, d, fmt, texels })
    }
    /// The checks `decode` makes, without the texels; returns their number.
    #[allow(clippy::too_many_arguments)]
    fn check_client(&self, w: u32, h: u32, d: u32, format: u32, ty: u32, data: Option<&[u8]>, unpack: &Unpack) -> Result<usize> {
        let n = (w as usize).checked_mul(h as usize).and_then(|x| x.checked_mul(d as usize)).ok_or(Error::OutOfMemory)?;
        if n.saturating_mul(16) > MAX_TEXTURE_BYTES {
            return Err(Error::OutOfMemory);
        }
        if data.is_some_and(|data| data.len() < image_layout(w, h, d, format, ty, unpack).3) {
            return Err(Error::InvalidOperation);
        }
        Ok(n)
    }
    /// `store_level`, then the device. A level past the budget is kept by the
    /// state, so the device gets it too.
    fn store_remote_level(&mut self, id: u32, face: usize, level: u32, l: Level, data: Option<device::Pixels>) -> Result<()> {
        let stored = self.store_level(id, face, level, l);
        self.device_level(device::Image { texture: id, face: face as u32, level }, data)?;
        stored
    }
    /// Sends a region of an allocated level.
    fn device_region(&mut self, id: u32, face: usize, level: u32, offset: [i32; 3], size: [u32; 3], data: impl FnOnce(&Self) -> Result<device::Pixels>) -> Result<()> {
        let at = device::Image { texture: id, face: face as u32, level };
        let held = self.textures[&id].level(face, level).is_some_and(|l| self.device_holds(at, l));
        if !held || size.contains(&0) {
            return self.alive();
        }
        let data = data(self)?;
        let offset = offset.map(|v| v as u32);
        self.device_call(|d, cx| d.tex_region(cx, at, offset, size, data))
    }
    /// copyTexImage into a level just stored: zeroed, then copied.
    fn copy_remote_level(&mut self, id: u32, face: usize, level: u32, l: Level, source: [i32; 4]) -> Result<()> {
        let (w, h) = (l.w, l.h);
        let at = device::Image { texture: id, face: face as u32, level };
        // An image of the read framebuffer itself: redefining it first would
        // lose the source (and may leave the framebuffer incomplete), so it is
        // read back and uploaded. So is what a device would copy wrong.
        if (self.read_framebuffer_holds(id, face, level) || self.copied_by_hand(&l.fmt)) && self.device_holds(at, &l) && w != 0 && h != 0 && self.wants_data() {
            let data = self.read_back_copy(&l, source)?;
            return self.store_remote_level(id, face, level, l, Some(data));
        }
        let stored = self.store_level(id, face, level, l);
        self.device_level(at, None)?;
        self.device_copy(at, [0; 3], source, w, h)?;
        stored
    }
    /// The upload copyTexImage would make of `source`, as the software path
    /// converts it.
    fn read_back_copy(&mut self, l: &Level, source: [i32; 4]) -> Result<device::Pixels> {
        let wide = self.read_buffer_kind() != framebuffer::BufferKind::Normalized;
        let n = l.w as usize * l.h as usize;
        let bytes = self.device_bytes(n * if wide { 16 } else { 4 }, |d, cx| d.read(cx, source, wide))?;
        let mut texels = filled(n, [0u32; 4])?;
        if wide {
            for (t, p) in texels.iter_mut().zip(bytes.chunks_exact(16)) {
                let v: [u32; 4] = std::array::from_fn(|c| u32::from_le_bytes([p[c * 4], p[c * 4 + 1], p[c * 4 + 2], p[c * 4 + 3]]));
                *t = wide_texel(v, &l.fmt);
            }
        } else {
            for (t, p) in texels.iter_mut().zip(bytes.chunks_exact(4)) {
                *t = format::from_framebuffer_rgba(format::rgba8_to_float(&[p[0], p[1], p[2], p[3]]), &l.fmt);
            }
        }
        Ok(remote::encode(&l.fmt, &texels))
    }
    fn device_copy(&mut self, at: device::Image, offset: [i32; 3], source: [i32; 4], w: u32, h: u32) -> Result<()> {
        let held = self.textures[&at.texture].level(at.face as usize, at.level).is_some_and(|l| self.device_holds(at, l));
        if !held || w == 0 || h == 0 {
            return self.alive();
        }
        let offset = offset.map(|v| v as u32);
        self.device_call(|d, cx| d.tex_copy(cx, at, offset, source))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn decode(&self, w: u32, h: u32, d: u32, format: u32, ty: u32, fmt: &Format, data: Option<&[u8]>, unpack: &Unpack) -> Result<Vec<[u32; 4]>> {
        let n = (w as usize).checked_mul(h as usize).and_then(|x| x.checked_mul(d as usize)).ok_or(Error::OutOfMemory)?;
        if n.saturating_mul(16) > MAX_TEXTURE_BYTES {
            return Err(Error::OutOfMemory);
        }
        let zero = match fmt.kind {
            Kind::Float => format::from_rgba([0.0; 4], fmt),
            _ => [0; 4],
        };
        let mut out = filled(n, zero)?;
        let Some(data) = data else { return Ok(out) };
        let (bpp, row, image, needed) = image_layout(w, h, d, format, ty, unpack);
        if data.len() < needed {
            return Err(Error::InvalidOperation);
        }
        let start = unpack.skip_images as usize * image + unpack.skip_rows as usize * row + unpack.skip_pixels as usize * bpp;
        for z in 0..d as usize {
            for y in 0..h as usize {
                let sy = if unpack.flip_y { h as usize - 1 - y } else { y };
                for x in 0..w as usize {
                    let at = start + z * image + sy * row + x * bpp;
                    let mut t = format::texel(&data[at..at + bpp], format, ty, fmt);
                    if unpack.premultiply && fmt.kind == Kind::Float {
                        let a = f32::from_bits(t[3]);
                        for c in t.iter_mut().take(3) {
                            *c = (f32::from_bits(*c) * a).to_bits();
                        }
                    }
                    out[(z * h as usize + y) * w as usize + x] = t;
                }
            }
        }
        Ok(out)
    }

    fn store_level(&mut self, id: u32, face: usize, level: u32, l: Level) -> Result<()> {
        let t = Arc::make_mut(self.textures.get_mut(&id).unwrap());
        let old = t.bytes();
        if t.faces.len() <= face {
            t.faces.resize(face + 1, Vec::new());
        }
        let levels = &mut t.faces[face];
        if levels.len() <= level as usize {
            levels.resize(level as usize + 1, None);
        }
        levels[level as usize] = Some(l);
        // (The mirror is of level 0 alone.)
        if (face, level) == (0, 0) {
            t.refresh_surface();
        }
        let new = t.bytes();
        self.texture_bytes = self.texture_bytes.saturating_sub(old) + new;
        if self.texture_bytes > MAX_TEXTURE_BYTES {
            return Err(Error::OutOfMemory);
        }
        Ok(())
    }

    /// Internal format of an upload, including WebGL 1 float texture extensions.
    fn resolve_format(&self, internal: u32, format: u32, ty: u32) -> Result<Format> {
        if self.legacy_depth(internal) {
            return format::resolve_depth_texture(internal, format, ty).map_err(err_from);
        }
        let float = ty == gl::FLOAT && self.has_ext("OES_texture_float");
        let half = ty == gl::HALF_FLOAT_OES && self.has_ext("OES_texture_half_float");
        // Without their extension these types are unknown to WebGL 1.
        if !self.webgl2() && !float && !half && matches!(ty, gl::FLOAT | gl::HALF_FLOAT_OES) {
            return Err(Error::InvalidEnum);
        }
        if !self.webgl2() && (float || half) && internal == format && matches!(format, gl::RGBA | gl::RGB | gl::LUMINANCE | gl::LUMINANCE_ALPHA | gl::ALPHA) {
            let mut f = format::resolve(internal, format, gl::UNSIGNED_BYTE, false).map_err(err_from)?;
            f.float = true;
            f.bits = if half { [16; 4] } else { [0; 4] };
            f.filterable = half && self.has_ext("OES_texture_half_float_linear") || float && self.has_ext("OES_texture_float_linear");
            f.renderable = false;
            return Ok(f);
        }
        let mut f = format::resolve(internal, format, ty, self.webgl2()).map_err(err_from)?;
        if f.float && f.bits[0] == 0 && self.has_ext("OES_texture_float_linear") {
            f.filterable = true;
        }
        Ok(f)
    }
    /// The format copyTexImage2D gives an image of a WebGL 1 float target: the
    /// floats of the target.
    fn legacy_float_copy(&self, internal: u32) -> Option<Format> {
        let source = self.read_color_format().filter(|f| f.float && !self.webgl2())?;
        let mut fmt = format::resolve(internal, internal, gl::UNSIGNED_BYTE, false).ok()?;
        (fmt.float, fmt.bits, fmt.renderable) = (true, source.bits, false);
        fmt.filterable = self.has_ext(if source.bits[0] == 16 { "OES_texture_half_float_linear" } else { "OES_texture_float_linear" });
        Some(fmt)
    }
    /// Whether a device would copy the wrong channel into an image of `fmt`: it
    /// holds the alpha of these in red or green.
    fn copied_by_hand(&self, fmt: &Format) -> bool {
        fmt.float && matches!(fmt.layout, Layout::Alpha | Layout::LuminanceAlpha)
    }
    /// Whether `format` is one WEBGL_depth_texture gives to a WebGL 1 context.
    fn legacy_depth(&self, format: u32) -> bool {
        !self.webgl2() && matches!(format, gl::DEPTH_COMPONENT | gl::DEPTH_STENCIL) && self.has_ext("WEBGL_depth_texture")
    }
    /// Checks the client format and type of a sub-image against its level.
    fn check_sub_format(&self, fmt: &Format, format: u32, ty: u32) -> Result<()> {
        if self.webgl2() {
            return format::resolve(fmt.internal, format, ty, true).map(|_| ()).map_err(err_from);
        }
        // WEBGL_depth_texture: only rendering writes a depth texture.
        if fmt.kind == Kind::Depth {
            return Err(Error::InvalidOperation);
        }
        // The type of a float image is part of it (OES_texture_float).
        let client = self.resolve_format(fmt.internal, format, ty)?;
        if client.float != fmt.float || (fmt.float && client.bits != fmt.bits) {
            return Err(Error::InvalidOperation);
        }
        Ok(())
    }
    /// texImage from a DOM source already decoded to straight RGBA8, row 0 at the top.
    #[allow(clippy::too_many_arguments)]
    pub fn tex_image_rgba8(&mut self, target: u32, level: i32, internal: u32, format: u32, ty: u32, w: u32, h: u32, d: u32, rgba: &[u8], flip_y: bool, premultiply: bool) -> Result<()> {
        self.alive()?;
        // The first source row becomes texture row 0, as with client arrays.
        let unpack = Unpack { alignment: 1, flip_y, premultiply, ..Unpack::default() };
        let fmt = self.resolve_format(internal, format, ty)?;
        if !matches!(fmt.kind, Kind::Float | Kind::Uint) {
            return Err(Error::InvalidOperation);
        }
        let (id, face) = self.bound_texture(target)?;
        if self.textures[&id].immutable_levels > 0 {
            return Err(Error::InvalidOperation);
        }
        if level < 0 || level as u32 >= self.max_levels(target) {
            return Err(Error::InvalidValue);
        }
        if matches!(target, gl::TEXTURE_CUBE_MAP_POSITIVE_X..=0x851A) && w != h {
            return Err(Error::InvalidValue);
        }
        if self.remote {
            let n = rgba8_texels(w, h, d, rgba)?;
            let pixels = if n > 0 { Some(self.dom_pixels(w, h, d, &fmt, rgba, &unpack)?) } else { None };
            return self.store_remote_level(id, face, level as u32, Level { w, h, d, fmt, texels: Vec::new() }, pixels);
        }
        let texels = self.decode_rgba8(w, h, d, &fmt, rgba, &unpack)?;
        self.store_level(id, face, level as u32, Level { w, h, d, fmt, texels })
    }

    pub(crate) fn decode_rgba8(&self, w: u32, h: u32, d: u32, fmt: &Format, rgba: &[u8], unpack: &Unpack) -> Result<Vec<[u32; 4]>> {
        let n = rgba8_texels(w, h, d, rgba)?;
        let mut out = filled(n, [0u32; 4])?;
        let table = (fmt.kind == Kind::Float && n >= 1024).then(|| format::Rgba8Table::new(fmt));
        for z in 0..d as usize {
            for y in 0..h as usize {
                let sy = if unpack.flip_y { h as usize - 1 - y } else { y };
                if let Some(table) = &table {
                    let (from, to) = ((z * h as usize + sy) * w as usize, (z * h as usize + y) * w as usize);
                    for (p, t) in rgba[from * 4..(from + w as usize) * 4].chunks_exact(4).zip(&mut out[to..to + w as usize]) {
                        let p = [p[0], p[1], p[2], p[3]];
                        *t = match p[3] {
                            1..=254 if unpack.premultiply => premultiplied(p, fmt),
                            0 if unpack.premultiply => table.texel([0; 4]),
                            _ => table.texel(p),
                        };
                    }
                    continue;
                }
                for x in 0..w as usize {
                    let at = ((z * h as usize + sy) * w as usize + x) * 4;
                    if fmt.kind == Kind::Uint {
                        // WebGL 2 §5.14.8: integer formats take the 8-bit values as is.
                        let p = &rgba[at..at + 4];
                        let a = p[3] as u32;
                        let c = |i: usize| if unpack.premultiply { (p[i] as u32 * a + 127) / 255 } else { p[i] as u32 };
                        let mut v = [c(0), c(1), c(2), a];
                        format::mask_layout(&mut v, fmt.layout, 0, 1);
                        out[(z * h as usize + y) * w as usize + x] = v;
                        continue;
                    }
                    let p = [rgba[at], rgba[at + 1], rgba[at + 2], rgba[at + 3]];
                    out[(z * h as usize + y) * w as usize + x] = if unpack.premultiply { premultiplied(p, fmt) } else { format::from_framebuffer_rgba(format::rgba8_to_float(&p), fmt) };
                }
            }
        }
        Ok(out)
    }

    /// texSubImage2D/3D with client data.
    #[allow(clippy::too_many_arguments)]
    pub fn tex_sub_image(&mut self, target: u32, level: i32, x: i32, y: i32, z: i32, w: i32, h: i32, d: i32, format: u32, ty: u32, data: &[u8], unpack: &Unpack) -> Result<()> {
        self.alive()?;
        let (id, face, l) = self.sub_target(target, level, x, y, z, w, h, d)?;
        self.check_sub_format(&l.fmt, format, ty)?;
        check_unpack_rect(w as u32, h as u32, matches!(target, gl::TEXTURE_3D | gl::TEXTURE_2D_ARRAY), unpack)?;
        let three = matches!(target, gl::TEXTURE_3D | gl::TEXTURE_2D_ARRAY);
        let unpack = unpack.for_target(three);
        if self.remote {
            let size = [w as u32, h as u32, d.max(1) as u32];
            self.check_client(size[0], size[1], size[2], format, ty, Some(data), &unpack)?;
            return self.device_region(id, face, level as u32, [x, y, z], size, |c| c.client_pixels(size[0], size[1], size[2], format, ty, &l.fmt, data, &unpack));
        }
        let texels = self.decode(w as u32, h as u32, d.max(1) as u32, format, ty, &l.fmt, Some(data), &unpack)?;
        self.write_region(id, face, level as u32, [x, y, z], [w as u32, h as u32, d.max(1) as u32], &texels);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn tex_sub_image_rgba8(&mut self, target: u32, level: i32, x: i32, y: i32, z: i32, w: u32, h: u32, d: u32, format: u32, ty: u32, rgba: &[u8], flip_y: bool, premultiply: bool) -> Result<()> {
        self.alive()?;
        let d = d.max(1);
        let (id, face, l) = self.sub_target(target, level, x, y, z, w as i32, h as i32, d as i32)?;
        self.check_sub_format(&l.fmt, format, ty)?;
        if !matches!(l.fmt.kind, Kind::Float | Kind::Uint) {
            return Err(Error::InvalidOperation);
        }
        let unpack = Unpack { alignment: 1, flip_y, premultiply, ..Unpack::default() };
        if self.remote {
            rgba8_texels(w, h, d, rgba)?;
            return self.device_region(id, face, level as u32, [x, y, z], [w, h, d], |c| c.dom_pixels(w, h, d, &l.fmt, rgba, &unpack));
        }
        let texels = self.decode_rgba8(w, h, d, &l.fmt, rgba, &unpack)?;
        self.write_region(id, face, level as u32, [x, y, z], [w, h, d], &texels);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    /// The bound texture and face, and the size and format of the level.
    fn sub_target(&self, target: u32, level: i32, x: i32, y: i32, z: i32, w: i32, h: i32, d: i32) -> Result<(u32, usize, Level)> {
        let (id, face) = self.bound_texture(target)?;
        if level < 0 || x < 0 || y < 0 || z < 0 || w < 0 || h < 0 || d < 0 {
            return Err(Error::InvalidValue);
        }
        let l = self.textures[&id].level(face, level as u32).ok_or(Error::InvalidOperation)?.shape();
        if x as u64 + w as u64 > l.w as u64 || y as u64 + h as u64 > l.h as u64 || z as u64 + d.max(1) as u64 > l.d as u64 {
            return Err(Error::InvalidValue);
        }
        Ok((id, face, l))
    }

    fn write_region(&mut self, id: u32, face: usize, level: u32, at: [i32; 3], size: [u32; 3], texels: &[[u32; 4]]) {
        let t = Arc::make_mut(self.textures.get_mut(&id).unwrap());
        let Some(Some(l)) = t.faces.get_mut(face).and_then(|f| f.get_mut(level as usize)) else { return };
        let (at, size) = (at.map(|v| v as usize), size.map(|v| v as usize));
        if size.contains(&0) {
            return;
        }
        for (i, row) in texels.chunks_exact(size[0]).take(size[1] * size[2]).enumerate() {
            let (z, y) = (i / size[1], i % size[1]);
            let dst = ((at[2] + z) * l.h as usize + at[1] + y) * l.w as usize + at[0];
            l.texels[dst..dst + size[0]].copy_from_slice(row);
        }
        if (face, level) == (0, 0) {
            t.refresh_surface_region([at[0], at[1]], [size[0], size[1]]);
        }
    }

    /// texStorage2D/3D (WebGL 2): immutable storage for `levels` levels.
    pub fn tex_storage(&mut self, target: u32, levels: i32, internal: u32, w: i32, h: i32, d: i32) -> Result<()> {
        self.alive()?;
        if !self.webgl2() || !matches!(target, gl::TEXTURE_2D | gl::TEXTURE_CUBE_MAP | gl::TEXTURE_3D | gl::TEXTURE_2D_ARRAY) {
            return Err(Error::InvalidEnum);
        }
        let fmt = format::sized(internal).ok_or(Error::InvalidEnum)?;
        if levels < 1 || w < 1 || h < 1 || d < 1 {
            return Err(Error::InvalidValue);
        }
        let (id, _) = self.bound_texture(target)?;
        if self.textures[&id].immutable_levels > 0 {
            return Err(Error::InvalidOperation);
        }
        let three = matches!(target, gl::TEXTURE_3D | gl::TEXTURE_2D_ARRAY);
        let (mut w, mut h, mut d) = (w as u32, h as u32, if three { d as u32 } else { 1 });
        let biggest = if target == gl::TEXTURE_3D { w.max(h).max(d) } else { w.max(h) };
        if levels as u32 > 32 - biggest.leading_zeros() {
            return Err(Error::InvalidOperation);
        }
        if target == gl::TEXTURE_CUBE_MAP && w != h {
            return Err(Error::InvalidValue);
        }
        if fmt.kind == Kind::Depth && target == gl::TEXTURE_3D {
            return Err(Error::InvalidOperation);
        }
        let faces = if target == gl::TEXTURE_CUBE_MAP { 6 } else { 1 };
        // Levels stored, for the device if the storage fails half way.
        let mut stored = Vec::new();
        for level in 0..levels as u32 {
            for face in 0..faces {
                let texels = if self.remote { self.check_client(w, h, d, 0, 0, None, &Unpack::default()).map(|_| Vec::new()) } else { self.decode(w, h, d, 0, 0, &fmt, None, &Unpack::default()) };
                let result = texels.and_then(|texels| {
                    stored.push(device::Image { texture: id, face: face as u32, level });
                    self.store_level(id, face, level, Level { w, h, d, fmt, texels })
                });
                if let Err(error) = result {
                    if self.remote {
                        for at in stored {
                            self.device_level(at, None)?;
                        }
                    }
                    return Err(error);
                }
            }
            w = (w / 2).max(1);
            h = (h / 2).max(1);
            if target == gl::TEXTURE_3D {
                d = (d / 2).max(1);
            }
        }
        Arc::make_mut(self.textures.get_mut(&id).unwrap()).immutable_levels = levels as u32;
        if self.remote {
            // (Levels only shrink: the first of each face tells.)
            if stored.first().and_then(|at| Some((*at, self.textures[&id].level(at.face as usize, at.level)?))).is_some_and(|(at, l)| self.device_holds(at, l)) {
                self.device_call(|d, cx| d.tex_storage(cx, id))?;
            }
        }
        Ok(())
    }

    /// The read framebuffer's color image in GL orientation, and a reader that returns zero outside it.
    fn read_framebuffer_image(&self) -> Result<(u32, u32, Vec<u8>)> {
        let (w, h, bytes, bottom_up) = self.read_buffer()?;
        let mut out = vec![0u8; w as usize * h as usize * 4];
        for y in 0..h as usize {
            let src = if bottom_up { y } else { h as usize - 1 - y } * w as usize * 4;
            out[y * w as usize * 4..(y + 1) * w as usize * 4].copy_from_slice(&bytes[src..src + w as usize * 4]);
        }
        Ok((w, h, out))
    }
    #[allow(clippy::too_many_arguments)]
    pub fn copy_tex_image_2d(&mut self, target: u32, level: i32, internal: u32, x: i32, y: i32, w: i32, h: i32, border: i32) -> Result<()> {
        self.alive()?;
        if self.read_framebuffer == 0 {
            self.flush_deferred();
        }
        self.check_read_buffer()?;
        if level < 0 || w < 0 || h < 0 || border != 0 {
            return Err(Error::InvalidValue);
        }
        if self.legacy_depth(internal) {
            return Err(Error::InvalidOperation);
        }
        let format = format::sized(internal).map_or(internal, |f| format::client_format(&f));
        let fmt = match format::sized(internal).filter(|f| self.webgl2() && (matches!(f.kind, Kind::Int | Kind::Uint) || f.float)) {
            Some(f) => f,
            None => self.legacy_float_copy(internal).unwrap_or(format::resolve(internal, format, gl::UNSIGNED_BYTE, self.webgl2()).map_err(err_from)?),
        };
        if matches!(fmt.kind, Kind::Depth) || matches!(fmt.layout, Layout::Depth | Layout::DepthStencil) {
            return Err(Error::InvalidOperation);
        }
        let (id, face) = self.bound_texture(target)?;
        if self.textures[&id].immutable_levels > 0 {
            return Err(Error::InvalidOperation);
        }
        if matches!(target, gl::TEXTURE_CUBE_MAP_POSITIVE_X..=0x851A) && w != h {
            return Err(Error::InvalidValue);
        }
        if self.read_buffer_kind() != framebuffer::BufferKind::Normalized {
            if self.remote {
                let (_, _, sfmt) = self.read_wide_info().ok_or(Error::InvalidOperation)?;
                check_wide_copy(&fmt, &sfmt)?;
                // Far past the budget the software path cannot allocate either.
                if (w as usize).saturating_mul(h as usize).saturating_mul(16) > MAX_TEXTURE_BYTES * 4 {
                    return Err(Error::OutOfMemory);
                }
                return self.copy_remote_level(id, face, level as u32, Level { w: w as u32, h: h as u32, d: 1, fmt, texels: Vec::new() }, [x, y, w, h]);
            }
            // Integer and float read buffers copy texels into a matching format.
            let texels = self.copy_wide_texels(&fmt, x, y, w as u32, h as u32, None)?;
            return self.store_level(id, face, level as u32, Level { w: w as u32, h: h as u32, d: 1, fmt, texels });
        }
        if fmt.kind != Kind::Float || fmt.float {
            return Err(Error::InvalidOperation);
        }
        if let Some(src) = self.read_color_format() {
            // ES 3.0 §3.8.5: the destination may only take channels the source has, and a
            // sized destination must match the source's channel sizes and encoding.
            let (need, have) = (channels(fmt.layout), channels(src.layout));
            if (0..4).any(|i| need[i] && !have[i]) {
                return Err(Error::InvalidOperation);
            }
            let base_format = matches!(internal, gl::RGB | gl::RGBA | gl::LUMINANCE | gl::LUMINANCE_ALPHA | gl::ALPHA);
            if self.webgl2() && !base_format && (fmt.srgb != src.srgb || (0..4).any(|i| need[i] && fmt.bits[i] != src.bits[i])) {
                return Err(Error::InvalidOperation);
            }
        }
        if self.remote {
            if (w as usize).saturating_mul(h as usize).saturating_mul(16) > MAX_TEXTURE_BYTES * 4 {
                return Err(Error::OutOfMemory);
            }
            return self.copy_remote_level(id, face, level as u32, Level { w: w as u32, h: h as u32, d: 1, fmt, texels: Vec::new() }, [x, y, w, h]);
        }
        let (w, h) = (w as u32, h as u32);
        let (fw, fh, img) = self.read_framebuffer_image()?;
        let pixel = |px: i64, py: i64| -> [u8; 4] {
            if px < 0 || py < 0 || px >= fw as i64 || py >= fh as i64 { return [0; 4]; }
            let i = ((py * fw as i64 + px) * 4) as usize;
            [img[i], img[i + 1], img[i + 2], img[i + 3]]
        };
        let mut texels = filled(w as usize * h as usize, [0u32; 4])?;
        for j in 0..h {
            for i in 0..w {
                let p = pixel(x as i64 + i as i64, y as i64 + j as i64);
                texels[(j * w + i) as usize] = format::from_framebuffer_rgba(format::rgba8_to_float(&p), &fmt);
            }
        }
        self.store_level(id, face, level as u32, Level { w, h, d: 1, fmt, texels })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn copy_tex_sub_image(&mut self, target: u32, level: i32, xoff: i32, yoff: i32, zoff: i32, x: i32, y: i32, w: i32, h: i32) -> Result<()> {
        self.alive()?;
        if self.read_framebuffer == 0 {
            self.flush_deferred();
        }
        self.check_read_buffer()?;
        let (id, face, l) = self.sub_target(target, level, xoff, yoff, zoff, w, h, 1)?;
        let at = device::Image { texture: id, face: face as u32, level: level as u32 };
        if self.read_buffer_kind() != framebuffer::BufferKind::Normalized {
            if self.remote {
                let (sw, sh, sfmt) = self.read_wide_info().ok_or(Error::InvalidOperation)?;
                check_wide_copy(&l.fmt, &sfmt)?;
                if self.copied_by_hand(&l.fmt) && self.wants_data() {
                    // The part of the rectangle inside the read buffer.
                    let clip = |at: i32, n: i32, size: u32| ((at as i64).max(0), (at as i64 + n as i64).min(size as i64));
                    let ((x0, x1), (y0, y1)) = (clip(x, w, sw), clip(y, h, sh));
                    if x0 >= x1 || y0 >= y1 {
                        return self.alive();
                    }
                    let (w, h) = ((x1 - x0) as u32, (y1 - y0) as u32);
                    let part = Level { w, h, d: 1, fmt: l.fmt, texels: Vec::new() };
                    let data = self.read_back_copy(&part, [x0 as i32, y0 as i32, w as i32, h as i32])?;
                    let to = [xoff + (x0 - x as i64) as i32, yoff + (y0 - y as i64) as i32, zoff];
                    return self.device_region(id, face, level as u32, to, [w, h, 1], |_| Ok(data));
                }
                return self.device_copy(at, [xoff, yoff, zoff], [x, y, w, h], w as u32, h as u32);
            }
            let kept = self.textures[&id].level(face, level as u32).ok_or(Error::InvalidOperation)?;
            let at = |i: u32, j: u32| ((zoff as usize * l.h as usize + yoff as usize + j as usize) * l.w as usize) + xoff as usize + i as usize;
            let texels = self.copy_wide_texels(&l.fmt, x, y, w as u32, h as u32, Some(&|i, j| kept.texels[at(i, j)]))?;
            self.write_region(id, face, level as u32, [xoff, yoff, zoff], [w as u32, h as u32, 1], &texels);
            return Ok(());
        }
        if l.fmt.kind != Kind::Float || l.fmt.float {
            return Err(Error::InvalidOperation);
        }
        if let Some(src) = self.read_color_format() {
            let (need, have) = (channels(l.fmt.layout), channels(src.layout));
            if (0..4).any(|i| need[i] && !have[i]) {
                return Err(Error::InvalidOperation);
            }
        }
        if self.remote {
            return self.device_copy(at, [xoff, yoff, zoff], [x, y, w, h], w as u32, h as u32);
        }
        let (w, h) = (w as u32, h as u32);
        let (fw, fh, img) = self.read_framebuffer_image()?;
        let pixel = |px: i64, py: i64| -> [u8; 4] {
            if px < 0 || py < 0 || px >= fw as i64 || py >= fh as i64 { return [0; 4]; }
            let i = ((py * fw as i64 + px) * 4) as usize;
            [img[i], img[i + 1], img[i + 2], img[i + 3]]
        };
        let kept = self.textures[&id].level(face, level as u32).ok_or(Error::InvalidOperation)?;
        let mut texels = Vec::with_capacity(w as usize * h as usize);
        for j in 0..h {
            for i in 0..w {
                let (px, py) = (x as i64 + i as i64, y as i64 + j as i64);
                if px < 0 || py < 0 || px >= fw as i64 || py >= fh as i64 {
                    // Texels whose source lies outside the read framebuffer keep their contents.
                    let at = ((zoff as usize * l.h as usize + yoff as usize + j as usize) * l.w as usize) + xoff as usize + i as usize;
                    texels.push(kept.texels[at]);
                    continue;
                }
                texels.push(format::from_framebuffer_rgba(format::rgba8_to_float(&pixel(px, py)), &l.fmt));
            }
        }
        self.write_region(id, face, level as u32, [xoff, yoff, zoff], [w, h, 1], &texels);
        Ok(())
    }

    /// Texels for copyTex*Image from an integer or float read buffer into `fmt`
    /// (ES 3.0 §3.8.5: integer to integer of the same signedness, float to float).
    /// Texels outside the read buffer keep `keep` (sub-image copies) or are zero.
    fn copy_wide_texels(&self, fmt: &Format, x: i32, y: i32, w: u32, h: u32, keep: Option<&dyn Fn(u32, u32) -> [u32; 4]>) -> Result<Vec<[u32; 4]>> {
        let (sw, sh, sfmt, src) = self.read_wide_image().ok_or(Error::InvalidOperation)?;
        check_wide_copy(fmt, &sfmt)?;
        let mut out = filled(w as usize * h as usize, [0u32; 4])?;
        for j in 0..h {
            for i in 0..w {
                let (px, py) = (x as i64 + i as i64, y as i64 + j as i64);
                let dst = &mut out[(j * w + i) as usize];
                if px < 0 || py < 0 || px >= sw as i64 || py >= sh as i64 {
                    if let Some(keep) = keep {
                        *dst = keep(i, j);
                    }
                    continue;
                }
                let t = src[(py * sw as i64 + px) as usize];
                *dst = wide_texel(t, fmt);
            }
        }
        let _ = sh;
        Ok(out)
    }

    /// The checks `read_buffer` makes; a remote context reads nothing for them.
    fn check_read_buffer(&self) -> Result<()> {
        if self.remote {
            self.read_source_size().map(|_| ())
        } else {
            self.read_buffer().map(|_| ())
        }
    }

    pub fn generate_mipmap(&mut self, target: u32) -> Result<()> {
        self.alive()?;
        if !matches!(target, gl::TEXTURE_2D | gl::TEXTURE_CUBE_MAP | gl::TEXTURE_3D | gl::TEXTURE_2D_ARRAY) {
            return Err(Error::InvalidEnum);
        }
        let (id, _) = self.bound_texture(target)?;
        let webgl1 = !self.webgl2();
        let t = &self.textures[&id];
        let base = t.base_level;
        let b = t.level(0, base).ok_or(Error::InvalidOperation)?;
        // GLES also requires a color-renderable base for sized storage. The
        // images of WebGL 1 are unsized, those of floats included; a device
        // has to hold floats in a sized format, and its driver would refuse.
        let legacy = !b.fmt.float && matches!(b.fmt.layout, Layout::Luminance | Layout::LuminanceAlpha | Layout::Alpha)
            || webgl1 && b.fmt.float && !self.remote;
        if b.fmt.kind != Kind::Float || !b.fmt.filterable || !(legacy || self.texture_color_renderable(&b.fmt)) {
            return Err(Error::InvalidOperation);
        }
        if webgl1 && (!b.w.is_power_of_two() || !b.h.is_power_of_two()) {
            return Err(Error::InvalidOperation);
        }
        if target == gl::TEXTURE_CUBE_MAP && !(0..6).all(|f| t.level(f, base).is_some_and(|l| l.w == b.w && l.h == b.h && l.fmt == b.fmt)) {
            return Err(Error::InvalidOperation);
        }
        let b = b.shape();
        let faces = t.faces.len();
        let last = t.effective_max_level();
        let three = target == gl::TEXTURE_3D;
        for face in 0..faces {
            let mut level = base;
            while let Some(cur) = self.textures[&id].level(face, level).filter(|cur| (cur.w > 1 || cur.h > 1 || (three && cur.d > 1)) && level < last) {
                let (w, h, d) = ((cur.w / 2).max(1), (cur.h / 2).max(1), if three { (cur.d / 2).max(1) } else { cur.d });
                // (The device makes the texels of a remote context.)
                // A side of zero has nothing to average (3D with no depth would
                // still make a level of depth one).
                if (cur.w == 0 || cur.h == 0 || cur.d == 0) && (three || cur.d > 0) {
                    break;
                }
                let made = if self.remote { 0 } else { d };
                let mut texels = Vec::with_capacity((w * h * made) as usize);
                for z in 0..made {
                    for y in 0..h {
                        for x in 0..w {
                            let mut sum = [0f32; 4];
                            let mut n = 0.0;
                            let zs = if three { [z * 2, (z * 2 + 1).min(cur.d - 1)] } else { [z, z] };
                            for (i, sz) in zs.into_iter().enumerate() {
                                if !three && i == 1 {
                                    continue;
                                }
                                for sy in [y * 2, (y * 2 + 1).min(cur.h - 1)] {
                                    for sx in [x * 2, (x * 2 + 1).min(cur.w - 1)] {
                                        let t = cur.texels[((sz * cur.h + sy) * cur.w + sx) as usize];
                                        for c in 0..4 {
                                            sum[c] += f32::from_bits(t[c]);
                                        }
                                        n += 1.0;
                                    }
                                }
                            }
                            texels.push(sum.map(|s| (s / n).to_bits()));
                        }
                    }
                }
                level += 1;
                let next = Level { w, h, d, fmt: cur.fmt, texels };
                if let Err(error) = self.store_level(id, face, level, next) {
                    if self.remote {
                        // GL generates all six faces together. The context
                        // records images one face at a time, including the
                        // image that exhausted its budget. Clear any new
                        // images outside the common chain before an upload
                        // to another face can make them accessible.
                        let t = &self.textures[&id];
                        if target == gl::TEXTURE_CUBE_MAP && t.immutable_levels == 0 {
                            let common = t.mipmap_range(&b).0;
                            let end = last.min(base + b.w.max(b.h).max(1).ilog2());
                            for f in 0..=face {
                                let through = if f == face { level } else { end };
                                for l in common + 1..=through {
                                    self.device_level(device::Image { texture: id, face: f as u32, level: l }, None)?;
                                }
                            }
                        }
                        self.device_mipmap(id, base, &b)?;
                    }
                    return Err(error);
                }
            }
        }
        if self.remote {
            self.device_mipmap(id, base, &b)?;
        }
        Ok(())
    }
    fn device_mipmap(&mut self, id: u32, base: u32, b: &Level) -> Result<()> {
        let at = device::Image { texture: id, face: 0, level: base };
        if !self.device_holds(at, b) {
            return self.alive();
        }
        self.device_call(|d, cx| d.mipmap(cx, id))
    }

    pub fn tex_parameter_i(&mut self, target: u32, pname: u32, value: i32) -> Result<()> {
        self.alive()?;
        self.tex_parameter(target, pname, value as f32, value)
    }
    pub fn tex_parameter(&mut self, target: u32, pname: u32, fvalue: f32, ivalue: i32) -> Result<()> {
        self.alive()?;
        if !matches!(target, gl::TEXTURE_2D | gl::TEXTURE_CUBE_MAP | gl::TEXTURE_3D | gl::TEXTURE_2D_ARRAY) {
            return Err(Error::InvalidEnum);
        }
        let webgl2 = self.webgl2();
        let anisotropic = self.has_ext("EXT_texture_filter_anisotropic");
        let (id, _) = self.bound_texture(target)?;
        let t = Arc::make_mut(self.textures.get_mut(&id).unwrap());
        let value = ivalue as u32;
        let wrap = |v: u32| matches!(v, gl::CLAMP_TO_EDGE | gl::REPEAT | gl::MIRRORED_REPEAT);
        match pname {
            gl::TEXTURE_MIN_FILTER => {
                if !matches!(value, gl::NEAREST | gl::LINEAR | gl::NEAREST_MIPMAP_NEAREST | gl::LINEAR_MIPMAP_NEAREST | gl::NEAREST_MIPMAP_LINEAR | gl::LINEAR_MIPMAP_LINEAR) {
                    return Err(Error::InvalidEnum);
                }
                t.min = value;
            }
            gl::TEXTURE_MAG_FILTER => {
                if !matches!(value, gl::NEAREST | gl::LINEAR) {
                    return Err(Error::InvalidEnum);
                }
                t.mag = value;
            }
            gl::TEXTURE_WRAP_S | gl::TEXTURE_WRAP_T => {
                if !wrap(value) {
                    return Err(Error::InvalidEnum);
                }
                if pname == gl::TEXTURE_WRAP_S {
                    t.wrap_s = value
                } else {
                    t.wrap_t = value
                }
            }
            gl::TEXTURE_WRAP_R if webgl2 => {
                if !wrap(value) {
                    return Err(Error::InvalidEnum);
                }
                t.wrap_r = value;
            }
            gl::TEXTURE_BASE_LEVEL if webgl2 => {
                if ivalue < 0 {
                    return Err(Error::InvalidValue);
                }
                t.base_level = ivalue as u32;
            }
            gl::TEXTURE_MAX_LEVEL if webgl2 => {
                if ivalue < 0 {
                    return Err(Error::InvalidValue);
                }
                t.max_level = ivalue as u32;
            }
            0x84FE if anisotropic => {
                if fvalue < 1.0 {
                    return Err(Error::InvalidValue);
                }
                t.anisotropy = fvalue;
            }
            gl::TEXTURE_MIN_LOD if webgl2 => t.min_lod = fvalue,
            gl::TEXTURE_MAX_LOD if webgl2 => t.max_lod = fvalue,
            gl::TEXTURE_COMPARE_MODE if webgl2 => {
                if !matches!(value, gl::NONE | gl::COMPARE_REF_TO_TEXTURE) {
                    return Err(Error::InvalidEnum);
                }
                t.compare_mode = value;
            }
            gl::TEXTURE_COMPARE_FUNC if webgl2 => {
                if !(gl::NEVER..=gl::ALWAYS).contains(&value) {
                    return Err(Error::InvalidEnum);
                }
                t.compare_func = value;
            }
            _ => return Err(Error::InvalidEnum),
        }
        Ok(())
    }
    pub fn texture_parameter(&self, target: u32, pname: u32) -> Result<i32> {
        self.texture_parameter_value(target, pname).map(|v| v as i32)
    }
    /// getTexParameter; float parameters come back unrounded.
    pub fn texture_parameter_value(&self, target: u32, pname: u32) -> Result<f64> {
        if !matches!(target, gl::TEXTURE_2D | gl::TEXTURE_CUBE_MAP | gl::TEXTURE_3D | gl::TEXTURE_2D_ARRAY) {
            return Err(Error::InvalidEnum);
        }
        let webgl2 = self.webgl2();
        let (id, _) = self.bound_texture(target)?;
        let t = &self.textures[&id];
        Ok(match pname {
            gl::TEXTURE_MIN_FILTER => t.min as f64,
            gl::TEXTURE_MAG_FILTER => t.mag as f64,
            gl::TEXTURE_WRAP_S => t.wrap_s as f64,
            gl::TEXTURE_WRAP_T => t.wrap_t as f64,
            gl::TEXTURE_WRAP_R if webgl2 => t.wrap_r as f64,
            gl::TEXTURE_BASE_LEVEL if webgl2 => t.base_level as f64,
            gl::TEXTURE_MAX_LEVEL if webgl2 => t.max_level as f64,
            gl::TEXTURE_MIN_LOD if webgl2 => t.min_lod as f64,
            gl::TEXTURE_MAX_LOD if webgl2 => t.max_lod as f64,
            gl::TEXTURE_COMPARE_MODE if webgl2 => t.compare_mode as f64,
            gl::TEXTURE_COMPARE_FUNC if webgl2 => t.compare_func as f64,
            gl::TEXTURE_IMMUTABLE_FORMAT if webgl2 => (t.immutable_levels > 0) as u32 as f64,
            gl::TEXTURE_IMMUTABLE_LEVELS if webgl2 => t.immutable_levels as f64,
            0x84FE if self.has_ext("EXT_texture_filter_anisotropic") => t.anisotropy as f64,
            _ => return Err(Error::InvalidEnum),
        })
    }
    pub fn texture_dimensions(&self, id: u32) -> Result<(u32, u32)> {
        let t = self.textures.get(&id).ok_or(Error::InvalidValue)?;
        Ok((t.width, t.height))
    }
    pub fn delete_texture(&mut self, id: u32) -> Result<()> {
        self.alive()?;
        if id == 0 {
            return Ok(());
        }
        let t = self.textures.get_mut(&id).ok_or(Error::InvalidValue)?;
        if t.deleted {
            return Ok(());
        }
        Arc::make_mut(t).deleted = true;
        for bound in self.bound_textures.iter_mut().chain(self.bound_other.iter_mut().flatten()) {
            if *bound == id {
                *bound = 0;
            }
        }
        self.detach_deleted_texture(id);
        self.collect_framebuffer_resources()
    }
    pub fn uniform_i32(&mut self, location: i32, values: &[i32]) -> Result<()> {
        self.alive()?;
        let v: Vec<f64> = values.iter().map(|x| *x as f64).collect();
        self.uniform_values(location, 1, gl::INT, &v)
    }
    pub(super) fn validate_samplers(&self, e: &Executable, memory: &Memory) -> Result<()> {
        // A texture that is both sampled and the draw target is a feedback loop.
        for (unit, ty) in e.samplers(memory) {
            let slot = sampler_slot(&ty);
            let id = self.unit_texture(unit as usize, slot);
            if id != 0 && self.draw_textures().contains(&id) {
                return Err(Error::InvalidOperation);
            }
        }
        Ok(())
    }
    /// Size of level `lod` of the texture a sampler of `dim` reads on `unit`.
    pub(super) fn unit_level_size(&self, unit: u32, dim: SamplerDim, lod: i32) -> [i32; 3] {
        let id = self.unit_texture(unit as usize, dim_slot(dim));
        let Some(t) = self.textures.get(&id) else { return [0; 3] };
        let level = t.base_level as i32 + lod;
        if level < 0 {
            return [0; 3];
        }
        t.level(0, level as u32).map_or([0; 3], |l| [l.w as i32, l.h as i32, l.d as i32])
    }
    /// texelFetch: no filtering or wrapping; out of range reads zero.
    pub(super) fn fetch(&self, unit: u32, dim: SamplerDim, p: [i32; 3], lod: i32) -> [u32; 4] {
        let id = self.unit_texture(unit as usize, dim_slot(dim));
        let Some(t) = self.textures.get(&id) else { return [0; 4] };
        if !self.texture_complete(unit, dim_slot(dim), t, &self.unit_params(unit, t)) {
            return [0; 4];
        }
        let level = t.base_level as i32 + lod;
        let Some(l) = (level >= 0).then(|| t.level(0, level as u32)).flatten() else { return [0; 4] };
        if p[0] < 0 || p[1] < 0 || p[2] < 0 || p[0] >= l.w as i32 || p[1] >= l.h as i32 || p[2] >= l.d as i32 {
            return [0; 4];
        }
        decode_texel(l, l.texels[((p[2] as u32 * l.h + p[1] as u32) * l.w + p[0] as u32) as usize])
    }

    /// Filtered lookup for a sampler of `dim` on `unit`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sample(&self, unit: u32, dim: SamplerDim, coord: [f32; 3], lod: Option<f32>, bias: f32, offset: [i32; 3], compare: Option<f32>, grad: Option<([f32; 3], [f32; 3])>) -> [u32; 4] {
        let black = [0, 0, 0, 1f32.to_bits()];
        let id = self.unit_texture(unit as usize, dim_slot(dim));
        let Some(t) = self.textures.get(&id) else { return black };
        let p = self.unit_params(unit, t);
        if !self.texture_complete(unit, dim_slot(dim), t, &p) {
            return match t.level(0, t.base_level).map(|l| l.fmt.kind) {
                Some(Kind::Int | Kind::Uint) => [0, 0, 0, 1],
                _ => black,
            };
        }
        if coord.iter().any(|v| v.is_nan()) {
            return black;
        }
        let (face, uv) = if dim == SamplerDim::Cube { cube_face(coord) } else { (0, coord) };
        // Level of detail: explicit, or log2 of the larger screen-space footprint (GLES 3.0 §3.8.10.1).
        let implicit = match (lod, grad, t.level(face, t.base_level)) {
            (None, Some((dx, dy)), Some(b)) => {
                let size = [b.w as f32, b.h as f32, if dim == SamplerDim::D3 { b.d as f32 } else { 0.0 }];
                let len = |d: [f32; 3]| (0..3).map(|i| (d[i] * size[i]).powi(2)).sum::<f32>().sqrt();
                let rho = len(dx).max(len(dy));
                if rho > 0.0 && rho.is_finite() { rho.log2() } else { 0.0 }
            }
            _ => 0.0,
        };
        let lambda = lod.unwrap_or(implicit) + bias;
        // A page may set a minimum above the maximum (or NaN), which `clamp`
        // does not take.
        let lambda = if p.min_lod <= p.max_lod { lambda.clamp(p.min_lod, p.max_lod) } else { lambda.max(p.min_lod).min(p.max_lod) };
        let base = t.base_level;
        let max = t.effective_max_level();
        let mipmapped = p.mipmapped();
        let (filter, levels): (u32, [(u32, f32); 2]) = if lambda <= 0.0 || !mipmapped {
            (if lambda <= 0.0 { p.mag } else { Texture::min_base_filter(&p) }, [(base, 1.0), (base, 0.0)])
        } else {
            let last_defined = (base..=max.min(base + 32)).take_while(|l| t.level(face, *l).is_some()).last().unwrap_or(base);
            let lmax = last_defined as f32;
            match p.min {
                gl::NEAREST_MIPMAP_NEAREST | gl::LINEAR_MIPMAP_NEAREST => {
                    let level = (base as f32 + (lambda + 0.5).ceil() - 1.0).min(lmax) as u32;
                    (if p.min == gl::LINEAR_MIPMAP_NEAREST { gl::LINEAR } else { gl::NEAREST }, [(level, 1.0), (level, 0.0)])
                }
                _ => {
                    let l0 = (base as f32 + lambda.floor()).min(lmax) as u32;
                    let l1 = (l0 + 1).min(lmax as u32);
                    let frac = lambda.fract();
                    (if p.min == gl::LINEAR_MIPMAP_LINEAR { gl::LINEAR } else { gl::NEAREST }, [(l0, 1.0 - frac), (l1, frac)])
                }
            }
        };
        let mut out = [0f32; 4];
        for (level, weight) in levels {
            if weight == 0.0 {
                continue;
            }
            let Some(l) = t.level(face, level) else { continue };
            let v = sample_level(&p, l, dim, uv, filter, offset, compare);
            if matches!(l.fmt.kind, Kind::Int | Kind::Uint) {
                return v;
            }
            for c in 0..4 {
                out[c] += f32::from_bits(v[c]) * weight;
            }
        }
        out.map(f32::to_bits)
    }
    /// Legacy WebGL 1 typed-array upload.
    #[allow(clippy::too_many_arguments)]
    pub fn tex_image_2d(&mut self, target: u32, level: i32, internal_format: u32, width: u32, height: u32, border: i32, format: u32, kind: u32, pixels: Option<&[u8]>) -> Result<()> {
        self.alive()?;
        self.tex_image(target, level, internal_format, width as i32, height as i32, 1, border, format, kind, pixels, &Unpack { alignment: 1, ..Unpack::default() })
    }
    #[allow(clippy::too_many_arguments)]
    pub fn tex_sub_image_2d(&mut self, target: u32, level: i32, x: i32, y: i32, width: u32, height: u32, format: u32, kind: u32, pixels: &[u8]) -> Result<()> {
        self.alive()?;
        self.tex_sub_image(target, level, x, y, 0, width as i32, height as i32, 1, format, kind, pixels, &Unpack { alignment: 1, ..Unpack::default() })
    }
    /// Rebuilds the texels of a texture that was rendered into.
    pub(super) fn pull_texture_surface(&mut self, id: u32) {
        if let Some(t) = self.textures.get_mut(&id) {
            Arc::make_mut(t).pull_surface();
        }
    }
}

fn dim_slot(dim: SamplerDim) -> usize {
    match dim {
        SamplerDim::D2 => 0,
        SamplerDim::Cube => 1,
        SamplerDim::D3 => 2,
        SamplerDim::D2Array => 3,
    }
}
pub(crate) fn sampler_slot(t: &crate::glsl::types::Type) -> usize {
    match t.base {
        crate::glsl::types::Base::Sampler { dim, .. } => dim_slot(dim),
        _ => 0,
    }
}

/// Selects the cube face and its (s, t) for a direction (GLES 3.0 Table 3.21).
fn cube_face(c: [f32; 3]) -> (usize, [f32; 3]) {
    let [x, y, z] = c;
    let (ax, ay, az) = (x.abs(), y.abs(), z.abs());
    let (face, sc, tc, ma) = if ax >= ay && ax >= az {
        if x >= 0.0 { (0, -z, -y, ax) } else { (1, z, -y, ax) }
    } else if ay >= az {
        if y >= 0.0 { (2, x, z, ay) } else { (3, x, -z, ay) }
    } else if z >= 0.0 {
        (4, x, -y, az)
    } else {
        (5, -x, -y, az)
    };
    if ma == 0.0 {
        return (0, [0.5, 0.5, 0.0]);
    }
    (face, [(sc / ma + 1.0) / 2.0, (tc / ma + 1.0) / 2.0, 0.0])
}

fn wrap_coord(i: i64, size: u32, wrap: u32) -> u32 {
    let s = size as i64;
    match wrap {
        gl::REPEAT => i.rem_euclid(s) as u32,
        gl::MIRRORED_REPEAT => {
            let m = i.rem_euclid(2 * s);
            (if m >= s { 2 * s - 1 - m } else { m }) as u32
        }
        _ => i.clamp(0, s - 1) as u32,
    }
}

fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

/// Applies sRGB decoding to a stored texel.
fn decode_texel(l: &Level, t: [u32; 4]) -> [u32; 4] {
    if !l.fmt.srgb {
        return t;
    }
    [srgb_to_linear(f32::from_bits(t[0])).to_bits(), srgb_to_linear(f32::from_bits(t[1])).to_bits(), srgb_to_linear(f32::from_bits(t[2])).to_bits(), t[3]]
}

fn compare_depth(func: u32, r: f32, d: f32) -> f32 {
    let pass = match func {
        gl::LEQUAL => r <= d,
        gl::GEQUAL => r >= d,
        gl::LESS => r < d,
        gl::GREATER => r > d,
        gl::EQUAL => r == d,
        gl::NOTEQUAL => r != d,
        gl::ALWAYS => true,
        _ => false,
    };
    pass as u32 as f32
}

fn sample_level(t: &Params, l: &Level, dim: SamplerDim, uv: [f32; 3], filter: u32, offset: [i32; 3], compare: Option<f32>) -> [u32; 4] {
    let integer = matches!(l.fmt.kind, Kind::Int | Kind::Uint);
    let filter = if integer { gl::NEAREST } else { filter };
    let (wrap_s, wrap_t) = if dim == SamplerDim::Cube { (gl::CLAMP_TO_EDGE, gl::CLAMP_TO_EDGE) } else { (t.wrap_s, t.wrap_t) };
    let layer = if dim == SamplerDim::D2Array { (uv[2] + 0.5).floor().clamp(0.0, l.d as f32 - 1.0) as u32 } else { 0 };
    let shadow = compare.is_some() && t.compare_mode == gl::COMPARE_REF_TO_TEXTURE && l.fmt.kind == Kind::Depth;
    // Raw texel at integer coordinates (bits; float formats hold f32 bits).
    let fetch = |x: i64, y: i64, z: i64| -> [u32; 4] {
        let (x, y) = (wrap_coord(x, l.w, wrap_s), wrap_coord(y, l.h, wrap_t));
        let z = if dim == SamplerDim::D3 { wrap_coord(z, l.d, t.wrap_r) } else { layer };
        let texel = decode_texel(l, l.texels[((z * l.h + y) * l.w + x) as usize]);
        if shadow {
            let v = compare_depth(t.compare_func, compare.unwrap().clamp(0.0, 1.0), f32::from_bits(texel[0]));
            return [v.to_bits(), 0, 0, 1f32.to_bits()];
        }
        if l.fmt.kind == Kind::Depth {
            return [texel[0], 0, 0, 1f32.to_bits()];
        }
        texel
    };
    // Bound huge coordinates so integer texel arithmetic cannot overflow.
    let lim = |x: f32| x.clamp(-1.0e8, 1.0e8);
    let (u, v, w) = (lim(uv[0] * l.w as f32), lim(uv[1] * l.h as f32), lim(uv[2] * l.d as f32));
    if filter == gl::NEAREST {
        return fetch(u.floor() as i64 + offset[0] as i64, v.floor() as i64 + offset[1] as i64, w.floor() as i64 + offset[2] as i64);
    }
    let (fu, fv, fw) = (u - 0.5, v - 0.5, w - 0.5);
    let (x0, y0, z0) = (fu.floor() as i64 + offset[0] as i64, fv.floor() as i64 + offset[1] as i64, fw.floor() as i64 + offset[2] as i64);
    let (a, b, c) = (fu - fu.floor(), fv - fv.floor(), fw - fw.floor());
    let mut out = [0f32; 4];
    let zs: &[(i64, f32)] = if dim == SamplerDim::D3 { &[(z0, 1.0 - c), (z0 + 1, c)] } else { &[(0, 1.0)] };
    for &(z, wz) in zs {
        for (y, wy) in [(y0, 1.0 - b), (y0 + 1, b)] {
            for (x, wx) in [(x0, 1.0 - a), (x0 + 1, a)] {
                let s = fetch(x, y, z);
                for k in 0..4 {
                    out[k] += f32::from_bits(s[k]) * wx * wy * wz;
                }
            }
        }
    }
    out.map(f32::to_bits)
}

impl Context {
    pub fn create_sampler(&mut self) -> u32 {
        let id = self.id();
        if id != 0 {
            self.samplers.insert(id, Params::default());
        }
        id
    }
    pub fn delete_sampler(&mut self, id: u32) {
        self.samplers.remove(&id);
        for b in &mut self.bound_samplers {
            if *b == id {
                *b = 0;
            }
        }
    }
    pub fn is_sampler(&self, id: u32) -> bool {
        self.samplers.contains_key(&id)
    }
    pub fn bind_sampler(&mut self, unit: u32, id: u32) -> Result<()> {
        self.alive()?;
        if unit >= MAX_TEXTURE_UNITS {
            return Err(Error::InvalidValue);
        }
        if id != 0 && !self.samplers.contains_key(&id) {
            return Err(Error::InvalidOperation);
        }
        self.bound_samplers[unit as usize] = id;
        Ok(())
    }
    pub fn sampler_parameter(&mut self, id: u32, pname: u32, fvalue: f32, ivalue: i32) -> Result<()> {
        self.alive()?;
        let anisotropic = self.has_ext("EXT_texture_filter_anisotropic");
        let p = self.samplers.get_mut(&id).ok_or(Error::InvalidOperation)?;
        let value = ivalue as u32;
        let wrap = |v: u32| matches!(v, gl::CLAMP_TO_EDGE | gl::REPEAT | gl::MIRRORED_REPEAT);
        match pname {
            gl::TEXTURE_MIN_FILTER if matches!(value, gl::NEAREST | gl::LINEAR | gl::NEAREST_MIPMAP_NEAREST | gl::LINEAR_MIPMAP_NEAREST | gl::NEAREST_MIPMAP_LINEAR | gl::LINEAR_MIPMAP_LINEAR) => p.min = value,
            gl::TEXTURE_MAG_FILTER if matches!(value, gl::NEAREST | gl::LINEAR) => p.mag = value,
            gl::TEXTURE_WRAP_S if wrap(value) => p.wrap_s = value,
            gl::TEXTURE_WRAP_T if wrap(value) => p.wrap_t = value,
            gl::TEXTURE_WRAP_R if wrap(value) => p.wrap_r = value,
            gl::TEXTURE_MIN_LOD => p.min_lod = fvalue,
            gl::TEXTURE_MAX_LOD => p.max_lod = fvalue,
            gl::TEXTURE_COMPARE_MODE if matches!(value, gl::NONE | gl::COMPARE_REF_TO_TEXTURE) => p.compare_mode = value,
            gl::TEXTURE_COMPARE_FUNC if (gl::NEVER..=gl::ALWAYS).contains(&value) => p.compare_func = value,
            0x84FE if anisotropic => {
                if fvalue < 1.0 {
                    return Err(Error::InvalidValue);
                }
                p.anisotropy = fvalue;
            }
            gl::TEXTURE_MIN_FILTER | gl::TEXTURE_MAG_FILTER | gl::TEXTURE_WRAP_S | gl::TEXTURE_WRAP_T | gl::TEXTURE_WRAP_R | gl::TEXTURE_COMPARE_MODE | gl::TEXTURE_COMPARE_FUNC => return Err(Error::InvalidEnum),
            _ => return Err(Error::InvalidEnum),
        }
        Ok(())
    }
    pub fn sampler_parameter_value(&self, id: u32, pname: u32) -> Result<f64> {
        let p = self.samplers.get(&id).ok_or(Error::InvalidOperation)?;
        Ok(match pname {
            gl::TEXTURE_MIN_FILTER => p.min as f64,
            gl::TEXTURE_MAG_FILTER => p.mag as f64,
            gl::TEXTURE_WRAP_S => p.wrap_s as f64,
            gl::TEXTURE_WRAP_T => p.wrap_t as f64,
            gl::TEXTURE_WRAP_R => p.wrap_r as f64,
            gl::TEXTURE_MIN_LOD => p.min_lod as f64,
            gl::TEXTURE_MAX_LOD => p.max_lod as f64,
            gl::TEXTURE_COMPARE_MODE => p.compare_mode as f64,
            gl::TEXTURE_COMPARE_FUNC => p.compare_func as f64,
            0x84FE if self.has_ext("EXT_texture_filter_anisotropic") => p.anisotropy as f64,
            _ => return Err(Error::InvalidEnum),
        })
    }
}

#[cfg(test)]
rabbithole_tls::thread_local! {
    pub(crate) static COMPLETE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod completeness_tests {
    use super::*;
    use crate::gl::*;

    #[test]
    fn completeness_is_evaluated_once_per_draw_not_per_sample() {
        let mut c = Context::new_webgl2(32, 32).unwrap();
        let p = c.create_program();
        for (kind, src) in [
            (VERTEX_SHADER, "#version 300 es\nlayout(location=0) in vec2 a;out vec2 uv;void main(){uv=a*0.5+0.5;gl_Position=vec4(a,0.0,1.0);}"),
            (FRAGMENT_SHADER, "#version 300 es\nprecision mediump float;uniform sampler2D t;in vec2 uv;out vec4 o;void main(){o=texture(t,uv);}"),
        ] {
            let s = c.create_shader(kind).unwrap();
            c.shader_source(s, src).unwrap();
            c.compile_shader(s).unwrap();
            c.attach_shader(p, s).unwrap();
        }
        c.link_program(p).unwrap();
        c.use_program(p).unwrap();
        let t = c.create_texture();
        c.bind_texture(TEXTURE_2D, t).unwrap();
        c.tex_image_2d(TEXTURE_2D, 0, RGBA, 4, 4, 0, RGBA, UNSIGNED_BYTE, Some(&[200u8; 64])).unwrap();
        c.generate_mipmap(TEXTURE_2D).unwrap();
        let b = c.create_buffer();
        c.bind_buffer(ARRAY_BUFFER, b).unwrap();
        let v: Vec<u8> = [-1f32, -1., 1., -1., -1., 1., 1., -1., 1., 1., -1., 1.].iter().flat_map(|x| x.to_le_bytes()).collect();
        c.buffer_data(ARRAY_BUFFER, &v).unwrap();
        c.vertex_attrib_pointer(0, 2, FLOAT, false, 0, 0).unwrap();
        c.enable_vertex_attrib_array(0, true).unwrap();
        COMPLETE_CALLS.with(|n| n.set(0));
        c.draw_arrays(TRIANGLES, 0, 6).unwrap();
        let calls = COMPLETE_CALLS.with(|n| n.get());
        assert_eq!(c.read_pixels(5, 5, 1, 1).unwrap(), [200, 200, 200, 200]);
        assert!(calls <= 1, "completeness was evaluated {calls} times for one draw of 1024 samples");
    }
}

#[cfg(test)]
mod mirror_tests {
    use super::*;
    use crate::gl::*;

    /// The byte mirror after `step`, against one made anew from the texels.
    fn check(c: &Context, id: u32, step: &str) {
        let t = &c.textures[&id];
        let l = t.level(0, 0).unwrap();
        let mut whole = vec![0; l.texels.len() * 4];
        mirror_texels(&l.texels, &mut whole);
        assert_eq!((t.width, t.height), (l.w, l.h), "{step}");
        assert!(t.pixels == whole, "{step}");
    }

    #[test]
    fn the_mirror_follows_each_upload() {
        let bytes = |n: usize| (0..n).map(|i| (i * 37 + i / 251) as u8).collect::<Vec<_>>();
        let mut c = Context::new_webgl2(16, 16).unwrap();
        let t = c.create_texture();
        c.bind_texture(TEXTURE_2D, t).unwrap();
        c.tex_storage(TEXTURE_2D, 7, RGBA8, 64, 48, 1).unwrap();
        check(&c, t, "storage");
        for (x, y, w, h) in [(0, 0, 64, 48), (3, 5, 40, 30), (63, 47, 1, 1), (0, 10, 64, 1), (10, 0, 0, 4), (10, 4, 3, 0)] {
            for (flip, premultiply) in [(false, false), (true, false), (false, true)] {
                c.tex_sub_image_rgba8(TEXTURE_2D, 0, x, y, 0, w, h, 1, RGBA, UNSIGNED_BYTE, &bytes((w * h * 4) as usize), flip, premultiply).unwrap();
                check(&c, t, &format!("{x},{y} {w}x{h} {flip} {premultiply}"));
            }
        }
        let (level, before) = (|c: &Context, l| c.textures[&t].level(0, l).unwrap().texels.clone(), c.textures[&t].pixels.clone());
        c.tex_sub_image_rgba8(TEXTURE_2D, 1, 2, 2, 0, 8, 8, 1, RGBA, UNSIGNED_BYTE, &bytes(256), false, false).unwrap();
        assert!(c.textures[&t].pixels == before, "another level");
        c.generate_mipmap(TEXTURE_2D).unwrap();
        check(&c, t, "mipmap");
        // Each level is the average of the one above it.
        for l in 1..7 {
            let (above, made) = (level(&c, l - 1), level(&c, l));
            let (w, h) = ((64u32 >> (l - 1)).max(1) as usize, (48u32 >> (l - 1)).max(1) as usize);
            let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
            assert_eq!(made.len(), nw * nh);
            for y in 0..nh {
                for x in 0..nw {
                    let sum: f32 = [(0, 0), (1, 0), (0, 1), (1, 1)].iter().map(|(dx, dy)| f32::from_bits(above[(y * 2 + dy).min(h - 1) * w + (x * 2 + dx).min(w - 1)][0])).sum();
                    assert_eq!(f32::from_bits(made[y * nw + x][0]), sum / 4.0, "level {l} at {x},{y}");
                }
            }
        }
    }

    /// A large upload takes the table, a small one works each pixel out.
    #[test]
    fn large_and_small_uploads_give_the_same_texels() {
        let rgba: Vec<u8> = (0..64 * 64 * 4).map(|i: u32| (i.wrapping_mul(2654435761) >> 23) as u8).collect();
        for (internal, format) in [(RGBA, RGBA), (RGB, RGB), (LUMINANCE, LUMINANCE), (LUMINANCE_ALPHA, LUMINANCE_ALPHA), (ALPHA, ALPHA)] {
            let c = Context::new(16, 16).unwrap();
            let fmt = c.resolve_format(internal, format, UNSIGNED_BYTE).unwrap();
            for premultiply in [false, true] {
                for flip_y in [false, true] {
                    let unpack = Unpack { alignment: 1, premultiply, flip_y, ..Unpack::default() };
                    let whole = c.decode_rgba8(64, 64, 1, &fmt, &rgba, &unpack).unwrap();
                    for y in 0..64usize {
                        let from = if flip_y { 63 - y } else { y } * 256;
                        let row = c.decode_rgba8(64, 1, 1, &fmt, &rgba[from..from + 256], &Unpack { flip_y: false, ..unpack }).unwrap();
                        assert!(whole[y * 64..(y + 1) * 64] == row[..], "{format:#x} row {y} premultiply {premultiply} flip {flip_y}");
                    }
                }
            }
        }
    }
}
