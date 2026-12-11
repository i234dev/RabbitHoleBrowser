//! Rasterized page frames sent from content threads to the UI.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use rabbithole_engine::layout::paint::{LayerProps, PageLayer, VideoPlane};
use rabbithole_engine::script::{perf::{self, Counter}, FrameTiming, VideoReader};

/// Where a video layer's pictures come from.
#[derive(Clone)]
enum VideoSource {
    /// The decoder in this process (the player holds a weak callback;
    /// dropping the displayed frame releases its subscription even when the
    /// decoder is waiting for input).
    Local { reader: VideoReader, _wake: Arc<dyn Fn() + Send + Sync> },
    /// Pictures a renderer process sent through shared memory.
    Remote(Arc<RemoteVideo>),
}

#[derive(Clone)]
pub struct VideoLayer {
    plane: VideoPlane,
    source: VideoSource,
    size: (u32, u32),
    pending: Arc<AtomicBool>,
}

/// Memory holding one decoded picture (straight RGBA, `width * height * 4`
/// bytes at the start). The contents may change while it is shown if the
/// other process misbehaves (a torn picture, never a memory-safety problem).
pub trait PictureSource: Send + Sync {
    fn bytes(&self) -> &[u8];
}

/// The latest picture of a video stream a renderer process sent. Shared by
/// every frame that shows the stream; the lease of the previous picture is
/// returned to the renderer when the next one replaces it (and nobody is
/// still compositing it).
pub struct RemoteVideo {
    latest: Mutex<Option<(Arc<dyn PictureSource>, (u32, u32))>>,
    /// A redraw was requested and `present` did not run yet.
    pending: AtomicBool,
}

impl RemoteVideo {
    pub fn new() -> RemoteVideo {
        RemoteVideo { latest: Mutex::new(None), pending: AtomicBool::new(false) }
    }

    /// Show `picture` (`size` pixels) from now on. True when the UI must be
    /// told to redraw (no redraw is already waiting).
    pub fn set(&self, picture: Arc<dyn PictureSource>, size: (u32, u32)) -> bool {
        let old = self.latest.lock().unwrap_or_else(|e| e.into_inner()).replace((picture, size));
        drop(old);
        !self.pending.swap(true, Ordering::AcqRel)
    }

    fn current(&self) -> Option<(Arc<dyn PictureSource>, (u32, u32))> {
        self.latest.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl Default for RemoteVideo {
    fn default() -> Self {
        Self::new()
    }
}

impl VideoLayer {
    pub(super) fn new(plane: VideoPlane, reader: VideoReader, size: (u32, u32), redraw: impl Fn() + Send + Sync + 'static) -> Self {
        let pending = Arc::new(AtomicBool::new(false));
        let flag = pending.clone();
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            perf::add(Counter::Wakes, 1);
            if !flag.swap(true, Ordering::AcqRel) {
                perf::add(Counter::WakesSent, 1);
                redraw();
            }
        });
        reader.listen(&wake);
        Self { plane, source: VideoSource::Local { reader, _wake: wake }, size, pending }
    }

    /// A layer showing the pictures of a renderer process's stream.
    pub fn remote(plane: VideoPlane, size: (u32, u32), video: Arc<RemoteVideo>) -> Self {
        Self { plane, source: VideoSource::Remote(video), size, pending: Arc::new(AtomicBool::new(false)) }
    }

    /// What a renderer needs to forward the pictures: the plane, the size of
    /// the pictures and the decoder's reader. None for a remote layer.
    pub(crate) fn local_parts(&self) -> Option<(&VideoPlane, (u32, u32), &VideoReader)> {
        match &self.source {
            VideoSource::Local { reader, .. } => Some((&self.plane, self.size, reader)),
            VideoSource::Remote(_) => None,
        }
    }

    /// Allow the next picture to request a redraw again (the owner of a
    /// local layer that never calls `present`).
    pub(crate) fn rearm(&self) {
        self.pending.store(false, Ordering::Release);
    }

    /// The plane this layer composites.
    pub(crate) fn plane(&self) -> &VideoPlane {
        &self.plane
    }

    /// The picture `present` would composite now (and the same side
    /// effects: the next picture may request a redraw again). None when
    /// there is none or it is not the size the plane was built for.
    pub(crate) fn picture(&self) -> Option<Picture> {
        match &self.source {
            VideoSource::Local { reader, .. } => {
                self.pending.store(false, Ordering::Release);
                let (serial, pic) = reader.current()?;
                if (pic.width, pic.height) != self.size { return None; }
                Some(Picture { key: PictureKey::Local(reader.clone(), serial), size: self.size, timing: pic.timing, bytes: PictureBytes::Local(pic.rgba) })
            }
            VideoSource::Remote(video) => {
                video.pending.store(false, Ordering::Release);
                let (picture, size) = video.current()?;
                if size != self.size { return None; }
                Some(Picture { key: PictureKey::Remote(Arc::downgrade(&picture)), size, timing: None, bytes: PictureBytes::Remote(picture) })
            }
        }
    }

    fn present(&self, dst: &mut Canvas, area: Rect, scroll: (f32, f32), scale: f32) -> Option<FrameTiming> {
        match &self.source {
            VideoSource::Local { reader, .. } => {
                self.pending.store(false, Ordering::Release);
                let (_, pic) = reader.current()?;
                if (pic.width, pic.height) != self.size { return None; }
                perf::add(Counter::VideoLayers, 1);
                let _t = perf::timer(Counter::VideoLayerNs);
                if self.plane.composite(dst, &pic.rgba, self.size, area, scroll, scale) {
                    return pic.timing;
                }
                None
            }
            VideoSource::Remote(video) => {
                video.pending.store(false, Ordering::Release);
                let (picture, size) = video.current()?;
                if size != self.size { return None; }
                perf::add(Counter::VideoLayers, 1);
                let _t = perf::timer(Counter::VideoLayerNs);
                let bytes = picture.bytes();
                let len = (size.0 as usize).checked_mul(size.1 as usize)?.checked_mul(4)?;
                // The renderer's timing diagnostics do not cross processes.
                self.plane.composite(dst, bytes.get(..len)?, size, area, scroll, scale);
                None
            }
        }
    }
}

use rabbithole_engine::gfx::{Canvas, Color, Rect};

/// Which picture of which stream a [`Picture`] is, to tell a new one from
/// the one already uploaded.
#[derive(Clone)]
pub(crate) enum PictureKey {
    /// The decoder's picture serial (the reader tells the player).
    Local(VideoReader, u64),
    /// The shared memory of the picture (a weak reference keeps its address
    /// from being reused while this key lives, without keeping the lease).
    Remote(std::sync::Weak<dyn PictureSource>),
}

impl PictureKey {
    pub(crate) fn same(&self, other: &PictureKey) -> bool {
        match (self, other) {
            (PictureKey::Local(a, x), PictureKey::Local(b, y)) => x == y && a.same_player(b),
            (PictureKey::Remote(a), PictureKey::Remote(b)) => std::sync::Weak::ptr_eq(a, b),
            _ => false,
        }
    }
}

enum PictureBytes {
    Local(Arc<Vec<u8>>),
    Remote(Arc<dyn PictureSource>),
}

/// A video layer's current picture.
pub(crate) struct Picture {
    pub key: PictureKey,
    pub size: (u32, u32),
    /// The decoder's timing record (local pictures only).
    pub timing: Option<FrameTiming>,
    bytes: PictureBytes,
}

impl Picture {
    /// Straight RGBA, `width * height * 4` bytes.
    pub fn rgba(&self) -> Option<&[u8]> {
        match &self.bytes {
            PictureBytes::Local(v) => Some(v.as_slice()),
            PictureBytes::Remote(p) => {
                let len = (self.size.0 as usize).checked_mul(self.size.1 as usize)?.checked_mul(4)?;
                p.bytes().get(..len)
            }
        }
    }
}

/// Device pixels (0x00RRGGBB, row-major). Unlike a `Canvas` this can
/// cross threads.
#[derive(Clone, Default)]
pub struct Pixels {
    pub width: u32,
    pub height: u32,
    pub data: PixelData,
}

/// Where a frame's pixels live: an owned vector, or memory shared with a
/// renderer process (read-only here; the lease gives the buffer back when
/// the last reference to the frame goes away).
#[derive(Clone)]
pub enum PixelData {
    Owned(Vec<u32>),
    Shared(Arc<dyn PixelSource>, usize),
}

/// Memory a frame can borrow its pixels from. The contents may change
/// while the frame is on screen if the other process misbehaves (a torn
/// image, never a memory-safety problem for readers).
pub trait PixelSource: Send + Sync {
    fn pixels(&self) -> &[u32];
}

impl Default for PixelData {
    fn default() -> PixelData {
        PixelData::Owned(Vec::new())
    }
}

impl From<Vec<u32>> for PixelData {
    fn from(v: Vec<u32>) -> PixelData {
        PixelData::Owned(v)
    }
}

impl PixelData {
    /// The first `len` pixels of a shared source (`len` is checked against
    /// the source: a shorter source gives an empty image).
    pub fn shared(source: Arc<dyn PixelSource>, len: usize) -> PixelData {
        let len = if len <= source.pixels().len() { len } else { 0 };
        PixelData::Shared(source, len)
    }
}

impl std::ops::Deref for PixelData {
    type Target = [u32];
    fn deref(&self) -> &[u32] {
        match self {
            PixelData::Owned(v) => v,
            PixelData::Shared(source, len) => &source.pixels()[..*len],
        }
    }
}

impl Pixels {
    /// A copy of `data` (`width` x `height` device px) in one pass.
    pub fn from_slice(width: u32, height: u32, data: &[u32]) -> Pixels {
        Pixels { width, height, data: data.to_vec().into() }
    }

    /// Take the pixels of a painted canvas.
    pub fn from_canvas(canvas: &mut Canvas) -> Pixels {
        Pixels { width: canvas.width, height: canvas.height, data: std::mem::take(&mut canvas.data).into() }
    }
}

/// A painted region of the page, taller than the viewport (overscan) so
/// the UI can scroll it before the content thread repaints.
#[derive(Clone)]
pub struct Frame {
    /// Increases with every frame of a tab.
    pub seq: u64,
    /// Videos the window composites from their players (live pictures).
    pub video: Vec<VideoLayer>,
    /// Fixed and sticky content, and what is painted above it, composited
    /// over the canvas in order (each moves its own way while scrolling).
    pub layers: Vec<Arc<PageLayer>>,
    /// Compositor properties of `layers` (same order; empty or shorter
    /// means the identity). Updated by `FromContent::LayerProps`.
    pub layer_props: Vec<LayerProps>,
    pub raster_timing: Option<FrameTiming>,
    /// Pixels (device px).
    pub canvas: Arc<Pixels>,
    /// Document position (CSS px) of the canvas' top-left corner.
    pub origin: (f32, f32),
    /// Device pixels per CSS pixel.
    pub scale: f32,
    /// Page scroll the frame was painted for (fixed boxes sit there).
    pub scroll: (f32, f32),
    /// Document size (CSS px).
    pub content: (f32, f32),
    /// Page background (fills what the frame does not cover).
    pub background: Color,
    /// Scroll containers (document rect, `position: fixed`, can scroll
    /// horizontally, can scroll vertically): wheel events over them go to
    /// the page instead of scrolling it on the UI side, and so do touch
    /// drags along an axis they can scroll.
    pub scroll_containers: Arc<Vec<ScrollContainer>>,
}

impl std::fmt::Debug for Frame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Frame")
            .field("seq", &self.seq)
            .field("size", &(self.canvas.width, self.canvas.height))
            .field("origin", &self.origin)
            .field("scale", &self.scale)
            .field("scroll", &self.scroll)
            .field("content", &self.content)
            .finish()
    }
}

impl Frame {
    /// Document rect (CSS px) covered by the pixels.
    #[allow(dead_code)]
    pub fn covered(&self) -> Rect {
        Rect::new(self.origin.0, self.origin.1, self.canvas.width as f32 / self.scale, self.canvas.height as f32 / self.scale)
    }

    /// Where the canvas and the layers go when the frame is shown at
    /// `scroll` in `area` (device px). Shared by `present` and the GPU
    /// compositor so that both land on the same pixels.
    pub fn placement(&self, area: Rect, scroll: (f32, f32), scale: f32) -> Placement {
        // A zoom change is shown at the old scale until the repaint.
        let s = if (scale - self.scale).abs() < 1e-3 { scale } else { self.scale };
        let x = area.x + ((self.origin.0 - scroll.0) * s).round();
        let y = area.y + ((self.origin.1 - scroll.1) * s).round();
        let painted = (area.x + ((self.origin.0 - self.scroll.0) * s).round(), area.y + ((self.origin.1 - self.scroll.1) * s).round());
        Placement {
            scale: s,
            x,
            y,
            canvas: ((x as i32) as f32, (y as i32) as f32),
            painted: ((painted.0 as i32) as f32, (painted.1 as i32) as f32),
        }
    }

    /// Will `present` overwrite every pixel of `area` with frame pixels in a
    /// `width` x `height` window (so nothing needs to be cleared under it)?
    pub fn covers_area(&self, width: u32, height: u32, area: Rect, scroll: (f32, f32), scale: f32) -> bool {
        let place = self.placement(area, scroll, scale);
        covers(width, height, &self.canvas, place.x as i32, place.y as i32, area)
    }

    /// Paint the part of the frame visible at `scroll` into `area` of
    /// `dst` (device px): the frame shifted by the scroll difference, the
    /// page background where it has no pixels.
    pub fn present(&self, dst: &mut Canvas, area: Rect, scroll: (f32, f32), scale: f32) -> Option<(FrameTiming, &'static str)> {
        let place = self.placement(area, scroll, scale);
        if !covers(dst.width, dst.height, &self.canvas, place.x as i32, place.y as i32, area) {
            dst.fill_rect(area, if self.background.a > 0 { Color { a: 255, ..self.background } } else { Color::WHITE });
        }
        blit_clipped(dst, &self.canvas, place.x as i32, place.y as i32, area);
        for layer in &self.layers {
            layer.paint(dst, area, layer.position(area, place.canvas, place.painted, scroll, place.scale));
        }
        if scroll == self.scroll && scale == self.scale {
            let mut timing = None;
            for v in &self.video {
                timing = v.present(dst, area, scroll, scale).or(timing);
            }
            if let Some(timing) = timing {
                return Some((timing, "layer"));
            }
            return self.raster_timing.clone().map(|t| (t, "content"));
        }
        None
    }

    /// Device px of a viewport `vh` CSS px tall at vertical `scroll` that the
    /// frame's canvas does not cover (page edges do not count).
    pub fn missing_px(&self, vh: f32, scroll: f32, scale: f32) -> f32 {
        let s = if (scale - self.scale).abs() < 1e-3 { scale } else { self.scale };
        let top = if self.origin.1 <= 0.0 { 0.0 } else { (self.origin.1 - scroll).max(0.0) };
        let covered_bottom = self.origin.1 + self.canvas.height as f32 / s;
        let bottom = if covered_bottom >= self.content.1 - 0.5 { 0.0 } else { (scroll + vh - covered_bottom).max(0.0) };
        (top + bottom) * s
    }

    /// Is a wheel at viewport point `css` (CSS px) over a scroll container?
    pub fn scroll_container_at(&self, css: (f32, f32), scroll: (f32, f32)) -> bool {
        container_at(&self.scroll_containers, css, scroll, None)
    }

    /// Is there a scroll container at `css` that can scroll along the
    /// vertical (or horizontal) axis?
    pub fn scroll_container_at_axis(&self, css: (f32, f32), scroll: (f32, f32), vertical: bool) -> bool {
        container_at(&self.scroll_containers, css, scroll, Some(vertical))
    }
}

/// Where a frame's canvas and layers are drawn (see [`Frame::placement`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    /// Scale the frame is shown at.
    pub scale: f32,
    /// Canvas top-left corner (whole device px).
    pub x: f32,
    pub y: f32,
    /// The same, truncated to integers (what layers are placed from).
    pub canvas: (f32, f32),
    /// Where the canvas went at the frame's own scroll.
    pub painted: (f32, f32),
}

/// (document rect, fixed, can scroll x, can scroll y).
pub type ScrollContainer = (Rect, bool, bool, bool);

fn container_at(list: &[ScrollContainer], css: (f32, f32), scroll: (f32, f32), axis: Option<bool>) -> bool {
    list.iter().any(|(r, fixed, can_x, can_y)| {
        let inside = if *fixed { r.contains(css.0, css.1) } else { r.contains(css.0 + scroll.0, css.1 + scroll.1) };
        inside && match axis {
            None => true,
            Some(true) => *can_y,
            Some(false) => *can_x,
        }
    })
}

/// Does [`blit_clipped`] overwrite every pixel `fill_rect(clip)` would touch
/// (both cover the whole pixels the rect reaches) in a `dw` x `dh` canvas?
fn covers(dw: u32, dh: u32, src: &Pixels, x: i32, y: i32, clip: Rect) -> bool {
    if clip.is_empty() {
        return false;
    }
    let cx0 = (clip.x.floor() as i32).max(0);
    let cy0 = (clip.y.floor() as i32).max(0);
    let cx1 = (clip.right().ceil() as i32).min(dw as i32);
    let cy1 = (clip.bottom().ceil() as i32).min(dh as i32);
    x <= cx0 && y <= cy0 && x + src.width as i32 >= cx1 && y + src.height as i32 >= cy1
}

/// Copy `src` to `dst` at (x, y), only inside `clip` (device px).
pub fn blit_clipped(dst: &mut Canvas, src: &Pixels, x: i32, y: i32, clip: Rect) {
    let cx0 = (clip.x.floor() as i32).max(0);
    let cy0 = (clip.y.floor() as i32).max(0);
    let cx1 = (clip.right().ceil() as i32).min(dst.width as i32);
    let cy1 = (clip.bottom().ceil() as i32).min(dst.height as i32);
    let x0 = x.max(cx0);
    let y0 = y.max(cy0);
    let x1 = (x + src.width as i32).min(cx1);
    let y1 = (y + src.height as i32).min(cy1);
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let sw = src.width as usize;
    let dw = dst.width as usize;
    let n = (x1 - x0) as usize;
    for py in y0..y1 {
        let srow = (py - y) as usize * sw + (x0 - x) as usize;
        let drow = py as usize * dw + x0 as usize;
        dst.data[drow..drow + n].copy_from_slice(&src.data[srow..srow + n]);
    }
}

#[cfg(test)]
mod container_tests {
    use super::*;

    #[test]
    fn containers_match_by_axis() {
        // A wide strip that only scrolls horizontally, and a tall box.
        let list = vec![(Rect::new(0.0, 100.0, 300.0, 50.0), false, true, false), (Rect::new(0.0, 300.0, 100.0, 100.0), true, false, true)];
        assert!(container_at(&list, (10.0, 20.0), (0.0, 100.0), None));
        assert!(container_at(&list, (10.0, 20.0), (0.0, 100.0), Some(false)));
        assert!(!container_at(&list, (10.0, 20.0), (0.0, 100.0), Some(true)));
        // The fixed one ignores the page scroll.
        assert!(container_at(&list, (10.0, 310.0), (0.0, 999.0), Some(true)));
        assert!(!container_at(&list, (10.0, 310.0), (0.0, 999.0), Some(false)));
        assert!(!container_at(&list, (200.0, 20.0), (0.0, 0.0), None));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blit_respects_clip_and_offsets() {
        let mut c = Canvas::new(4, 4);
        c.clear(Color::rgb(255, 0, 0));
        let src = Pixels::from_canvas(&mut c);
        let mut dst = Canvas::new(10, 10);
        dst.clear(Color::rgb(0, 0, 0));
        blit_clipped(&mut dst, &src, -2, 3, Rect::new(0.0, 0.0, 10.0, 5.0));
        let red = Color::rgb(255, 0, 0).to_u32();
        assert_eq!(dst.data[3 * 10], red);
        assert_eq!(dst.data[3 * 10 + 1], red);
        assert_eq!(dst.data[3 * 10 + 2], 0);
        assert_eq!(dst.data[4 * 10], red);
        assert_eq!(dst.data[5 * 10], 0, "clipped below y=5");
    }

    #[test]
    fn present_shifts_by_scroll_difference() {
        let mut c = Pixels { width: 2, height: 100, data: vec![0; 200].into() };
        for y in 0..100u32 {
            if let PixelData::Owned(v) = &mut c.data {
                v[(y * 2) as usize] = y;
                v[(y * 2 + 1) as usize] = y;
            }
        }
        let f = Frame {
            seq: 1,
            canvas: Arc::new(c),
            origin: (0.0, 50.0),
            scale: 1.0,
            scroll: (0.0, 60.0),
            content: (2.0, 1000.0),
            background: Color::WHITE,
            layers: Vec::new(), layer_props: Vec::new(), video: Vec::new(), raster_timing: None, scroll_containers: Arc::new(Vec::new()),
        };
        let mut dst = Canvas::new(2, 20);
        // Scrolled to 70: the frame row 20 (doc y=70) is at the top.
        f.present(&mut dst, Rect::new(0.0, 0.0, 2.0, 20.0), (0.0, 70.0), 1.0);
        assert_eq!(dst.data[0], 20);
        assert_eq!(dst.data[19 * 2], 39);
        // Scrolled past the covered region: background.
        f.present(&mut dst, Rect::new(0.0, 0.0, 2.0, 20.0), (0.0, 140.0), 1.0);
        assert_eq!(dst.data[0], 90);
        assert_eq!(dst.data[19 * 2], Color::WHITE.to_u32());
    }

    #[test]
    fn covering_frame_skips_the_background_fill() {
        let frame = |origin_y: f32| Frame {
            seq: 1,
            canvas: Arc::new(Pixels { width: 2, height: 100, data: vec![0x00aa_bbcc; 200].into() }),
            origin: (0.0, origin_y),
            scale: 1.0,
            scroll: (0.0, 0.0),
            content: (2.0, 1000.0),
            background: Color::rgb(1, 2, 3),
            layers: Vec::new(), layer_props: Vec::new(), video: Vec::new(), raster_timing: None, scroll_containers: Arc::new(Vec::new()),
        };
        // A fractional area whose whole pixels the frame covers: stale pixels
        // inside are overwritten without the (slow) background fill.
        let area = Rect::new(0.0, 2.5, 2.0, 15.3);
        let f = frame(0.0);
        assert!(f.covers_area(2, 40, area, (0.0, 0.0), 1.0));
        let mut dst = Canvas::new(2, 40);
        dst.clear(Color::rgb(9, 9, 9));
        f.present(&mut dst, area, (0.0, 0.0), 1.0);
        let want = 0x00aa_bbcc;
        assert_eq!(dst.data[2 * 2], want, "row 2 is reached by the fractional edge");
        assert_eq!(dst.data[17 * 2], want);
        assert_eq!(dst.data[18 * 2], Color::rgb(9, 9, 9).to_u32(), "outside the area untouched");
        // Scrolled so that the frame starts below the top of the area: not covered.
        let f = frame(5.0);
        assert!(!f.covers_area(2, 40, area, (0.0, 0.0), 1.0));
        f.present(&mut dst, area, (0.0, 0.0), 1.0);
        assert_eq!(dst.data[4 * 2], Color::rgb(1, 2, 3).to_u32(), "background where the frame has no pixels");
    }
}
