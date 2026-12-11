//! The drawing interface the compositor needs. `gl.rs` implements it with
//! OpenGL / OpenGL ES; another implementation (Metal) can replace it
//! without touching the compositor.

use super::plan::IRect;

/// A texture (or texture array) owned by a backend.
pub type TextureId = u32;

/// A textured quad. Textures hold `u32` ARGB pixels (premultiplied, or
/// opaque when `opaque` is set), as the software rasterizer produces them.
#[derive(Debug, Clone, Copy)]
pub struct Quad {
    pub texture: TextureId,
    /// Layer of a texture array (0 for plain textures).
    pub layer: u32,
    /// The part of the texture (or of the layer) the quad shows, in
    /// texels; `None` is all of it. Sampling never leaves this rectangle.
    pub src: Option<IRect>,
    /// Top-left, top-right, bottom-left, bottom-right in device px
    /// (origin at the top-left of the target).
    pub corners: [[f32; 2]; 4],
    /// Multiplies every channel (source-over of premultiplied colour).
    pub opacity: f32,
    /// Ignore the texture's alpha (the page canvas has none).
    pub opaque: bool,
    /// Bilinear filtering (rotated or scaled layers). Whole-pixel
    /// placements use nearest and stay exact.
    pub smooth: bool,
}

impl Quad {
    /// A quad of a whole plain texture.
    pub fn new(texture: TextureId, corners: [[f32; 2]; 4], opacity: f32, opaque: bool, smooth: bool) -> Quad {
        Quad { texture, layer: 0, src: None, corners, opacity, opaque, smooth }
    }
}

/// Texture binds and draw calls since the last [`Backend::take_counts`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DrawCounts {
    pub binds: u32,
    pub draws: u32,
}

pub trait Backend {
    /// Largest texture edge.
    fn max_texture_size(&self) -> u32;
    /// Most layers of a texture array; 0 when arrays are not supported.
    fn max_array_layers(&self) -> u32;
    /// A `w` x `h` texture with undefined contents.
    fn create_texture(&mut self, w: u32, h: u32) -> Result<TextureId, String>;
    /// A texture array of `layers` layers of `w` x `h`, undefined contents.
    fn create_array(&mut self, w: u32, h: u32, layers: u32) -> Result<TextureId, String>;
    /// Replace the `w` x `h` rectangle at (`x`, `y`) of layer `layer` (0
    /// for a plain texture) with rows of `pixels` (`stride` pixels apart).
    #[allow(clippy::too_many_arguments)]
    fn upload(&mut self, tex: TextureId, layer: u32, x: u32, y: u32, w: u32, h: u32, pixels: &[u32], stride: usize);
    fn delete_texture(&mut self, tex: TextureId);
    /// Start drawing into a `width` x `height` target. `offset` shifts
    /// everything drawn (Android's status bar inset). `clear` is an
    /// opaque colour the whole target is cleared to.
    fn begin_frame(&mut self, width: u32, height: u32, offset: (i32, i32), clear: [f32; 4]);
    /// Restrict drawing to `rect` (device px, before the offset).
    fn set_scissor(&mut self, rect: Option<IRect>);
    /// Source-over of a premultiplied colour.
    fn fill(&mut self, rect: IRect, rgba: [f32; 4]);
    fn draw(&mut self, quad: &Quad);
    /// Read `rect` of the target as 0xAARRGGBB, top row first.
    fn read_pixels(&mut self, rect: IRect) -> Vec<u32>;
    /// Wait for the GPU to finish what was drawn (measurement).
    fn finish(&mut self);
    /// Show the frame. An error means the presenter is no longer usable.
    fn present(&mut self) -> Result<(), String>;
    /// Counters for the instrumentation; reset by the call.
    fn take_counts(&mut self) -> DrawCounts;
    /// Upload through a pixel buffer (`true`) or directly. Backends
    /// without the option ignore it.
    fn set_pbo_uploads(&mut self, _on: bool) {}
    /// Whether this backend is using pixel unpack buffers.
    fn pbo_uploads_enabled(&self) -> bool {
        false
    }
}
