//! The drawing interface the compositor needs. `gl.rs` implements it with
//! OpenGL / OpenGL ES; another implementation (Metal) can replace it
//! without touching the compositor.

use super::plan::IRect;

/// A texture owned by a backend.
pub type TextureId = u32;

/// A textured quad. Textures hold `u32` ARGB pixels (premultiplied, or
/// opaque when `opaque` is set), as the software rasterizer produces them.
#[derive(Debug, Clone, Copy)]
pub struct Quad {
    pub texture: TextureId,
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

pub trait Backend {
    /// Largest texture edge.
    fn max_texture_size(&self) -> u32;
    /// A `w` x `h` texture with undefined contents.
    fn create_texture(&mut self, w: u32, h: u32) -> Result<TextureId, String>;
    /// Replace the `w` x `h` rectangle at (`x`, `y`) with rows of `pixels`
    /// (`stride` pixels apart).
    fn upload(&mut self, tex: TextureId, x: u32, y: u32, w: u32, h: u32, pixels: &[u32], stride: usize);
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
}
