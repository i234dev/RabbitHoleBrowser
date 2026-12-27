//! Rasterized page frames sent from content threads to the UI.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use rabbithole_engine::layout::paint::{PageLayer, VideoPlane};
use rabbithole_engine::script::{perf::{self, Counter}, FrameTiming, VideoReader};
use super::tiles::TiledFrame;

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

    /// Where it is drawn: CSS px of the page.
    pub(super) fn place(&self) -> Rect { self.plane.clip }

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

/// A canvas buffer the paint cache and the frames sent from it can both
/// hold: the content thread takes it back (no copy) once the frames are gone.
pub struct SharedBuf(pub Vec<u32>);

impl PixelSource for SharedBuf {
    fn pixels(&self) -> &[u32] {
        &self.0
    }
}

impl Pixels {
    /// Pixels backed by `buf` (`width` x `height` device px), without a copy.
    pub fn from_shared(width: u32, height: u32, buf: Arc<SharedBuf>) -> Pixels {
        let len = buf.0.len();
        Pixels { width, height, data: PixelData::Shared(buf, len) }
    }

    /// A copy of `data` (`width` x `height` device px) in one pass.
    pub fn from_slice(width: u32, height: u32, data: &[u32]) -> Pixels {
        Pixels { width, height, data: data.to_vec().into() }
    }

    /// No picture.
    pub fn none() -> Pixels {
        Pixels { width: 0, height: 0, data: Vec::new().into() }
    }

    /// Take the pixels of a painted canvas.
    pub fn from_canvas(canvas: &mut Canvas) -> Pixels {
        Pixels { width: canvas.width, height: canvas.height, data: std::mem::take(&mut canvas.data).into() }
    }
}

/// Raster bytes of all overlay layers of one Android frame (8 MiB: a
/// sticky advert box and a fixed banner fit beside each other).
#[cfg(any(test, target_os = "android"))]
pub(crate) const MOBILE_LAYER_BYTES: usize = 8 << 20;

/// The same overlay storage and compositing limits apply during initial
/// staging, when combining cached and new layers, and in the browser.
#[cfg(any(test, target_os = "android"))]
pub(crate) struct MobileLayerBudget {
    layers: usize,
    remaining: usize,
    bands: usize,
    work: rabbithole_engine::layout::paint::SolidBudget,
}

#[cfg(any(test, target_os = "android"))]
impl MobileLayerBudget {
    /// Layers of one frame: those of a plan that are painted as bands, and the two
    /// the worker adds over them. (A plan for tiled layers may hold more: declined
    /// by the tiles, its bands are flattened.)
    pub(crate) const MAX_LAYERS: usize = rabbithole_engine::layout::LayerPlan::MAX_LAYERS + 2;

    pub(crate) fn new() -> Self {
        // Even many single-pixel runs must fit an independent limit on
        // per-band allocations and dispatches across the whole frame.
        Self { layers: Self::MAX_LAYERS, remaining: MOBILE_LAYER_BYTES, bands: 16384, work: Default::default() }
    }

    pub(crate) fn remaining(&self) -> usize { self.remaining }
    pub(crate) fn remaining_bands(&self) -> usize { self.bands }

    pub(crate) fn charge(&mut self, layer: &PageLayer) -> Option<()> {
        self.layers = self.layers.checked_sub(1)?;
        self.remaining = self.remaining.checked_sub(layer.approx_bytes())?;
        self.bands = self.bands.checked_sub(layer.band_list().len())?;
        for &band in layer.solid_bands() { self.work.charge(band)?; }
        Some(())
    }
}

/// What a frame's pixels hold behind the document.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Backdrop {
    #[default]
    Opaque,
    /// An embedded document without an opaque background: every pixel of it
    /// is in the premultiplied layers, over a white canvas that holds nothing
    /// of it. `dark`: the used color scheme of its root element.
    Clear { dark: bool },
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
    pub raster_timing: Option<FrameTiming>,
    /// Pixels (device px). Empty when `tiles` carries the page's base layer.
    pub canvas: Arc<Pixels>,
    /// The base layer as tiles (`RH_TILES=1`), instead of `canvas`.
    pub tiles: Option<TiledFrame>,
    /// Document position (CSS px) of the canvas' top-left corner.
    pub origin: (f32, f32),
    /// Device pixels per CSS pixel.
    pub scale: f32,
    /// Page scroll the frame was painted for (fixed boxes sit there).
    pub scroll: (f32, f32),
    /// A large overlay was flattened into these pixels. Moving the old
    /// raster would move the overlay with the document until repaint.
    #[cfg(target_os = "android")]
    pub hold_scroll: bool,
    /// Only composite remote children belonging to this layout snapshot.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    pub remote_revision: u64,
    /// How the owner's own layers (translucent masks, opacity groups, rounded
    /// clips, gradients) change the remote frames' markers in this frame, so
    /// the browser can compose a child under them. Empty for an ordinary page.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    pub mattes: Arc<Vec<rabbithole_engine::RemoteMatte>>,
    /// Whether the document's own background lets what is under it show.
    pub backdrop: Backdrop,
    /// What the owner painted under its remote frames inside the layer of each
    /// placeholder (see [`rabbithole_engine::RemoteUnder`]). Only once the
    /// browser asked for them.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    pub unders: Arc<Vec<rabbithole_engine::RemoteUnder>>,
    /// Document size (CSS px).
    pub content: (f32, f32),
    /// Lowest horizontal page scroll: negative when the document overflows
    /// to the left (`vertical-rl` roots), else 0.
    pub min_scroll_x: f32,
    /// Page background (fills what the frame does not cover).
    pub background: Color,
    /// Scroll containers (document rect, `position: fixed`, can scroll
    /// horizontally, can scroll vertically): wheel events over them go to
    /// the page instead of scrolling it on the UI side, and so do touch
    /// drags along an axis they can scroll.
    pub scroll_containers: Arc<Vec<ScrollContainer>>,
    /// Where a finger may need the page's answer before the page can pan.
    pub touch_areas: Arc<rabbithole_engine::TouchAreas>,
    /// Play buttons of blocked videos the page waits on a tap for: (touch
    /// target in document CSS px, starting). The UI shows a pressed state on
    /// a tap there at once, without asking the page.
    pub blocked_buttons: Arc<Vec<(Rect, bool)>>,
}

impl std::fmt::Debug for Frame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Frame")
            .field("seq", &self.seq)
            .field("size", &self.canvas_size())
            .field("tiles", &self.tiles.as_ref().map(|t| t.updates.len()))
            .field("origin", &self.origin)
            .field("scale", &self.scale)
            .field("scroll", &self.scroll)
            .field("content", &self.content)
            .finish()
    }
}

impl Frame {
    /// `min_scroll_x` comes from the content process, which is not trusted,
    /// and is used as a clamp bound: anything but a finite value up to zero
    /// reads as zero.
    pub fn sanitize_min_scroll_x(value: f32) -> f32 {
        if value.is_finite() && value <= 0.0 { value } else { 0.0 }
    }

    /// [`Frame::min_scroll_x`], safe to clamp with however the frame arrived.
    pub fn min_scroll_x(&self) -> f32 {
        Self::sanitize_min_scroll_x(self.min_scroll_x)
    }

    /// Document rect (CSS px) covered by the pixels.
    #[allow(dead_code)]
    pub fn covered(&self) -> Rect {
        let (w, h) = self.canvas_size();
        Rect::new(self.origin.0, self.origin.1, w as f32 / self.scale, h as f32 / self.scale)
    }

    /// Size (device px) of the window on the page the base layer shows: the
    /// canvas, or the first tile layer.
    pub fn canvas_size(&self) -> (u32, u32) {
        match &self.tiles {
            Some(t) => t.tree.layers.first().map_or((0, 0), |l| l.size_dev),
            None => (self.canvas.width, self.canvas.height),
        }
    }

    /// Whether the frame holds layers that the compositor moves with the
    /// scroll (fixed or sticky bands, or the layers above a tiled page's
    /// base). Without any, everything is baked at the painted scroll.
    pub fn has_moving_layers(&self) -> bool {
        !self.layers.is_empty() || self.tiles.as_ref().is_some_and(|t| t.tree.layers.iter().skip(1).any(|l| !l.kind.is_detail()))
    }

    /// The same frame with its tiles composed into a canvas (what a peer
    /// that does not take tiles is sent). Layers beyond the base are not
    /// part of a tile frame in this phase.
    pub fn flattened(&self) -> Frame {
        use super::tiles::TileLayerKind;
        let mut f = self.clone();
        if let Some(t) = f.tiles.take() {
            let fill = if self.background.a > 0 { Color { a: 255, ..self.background } } else { Color::WHITE };
            let mut base = t.compose(0, fill.to_u32());
            // Animated layers have no band form: drawn into the page's pixels
            // at their current properties (a layer below them would end up above).
            if t.tree.layers.iter().any(|l| l.kind == super::tiles::TileLayerKind::Animated) {
                let (w, h) = (base.width, base.height);
                let mut c = Canvas::from_pixels(w, h, base.data.to_vec());
                let o = t.tree.layers[0].origin_dev;
                for (i, l) in t.tree.layers.iter().enumerate().skip(1) {
                    if let (TileLayerKind::Animated, Some(p)) = (l.kind, &l.props) {
                        t.blend_animated(i, &mut c, (-o.0 + l.offset_dev.0, -o.1 + l.offset_dev.1), p, (0, 0, w as i32, h as i32));
                    }
                }
                base = Pixels::from_canvas(&mut c);
            }
            f.canvas = Arc::new(base);
            // The layers above the page become bands, under the UI's own.
            let numbered = t.numbered_page_layers(self.scroll, |i| {
                let info = &t.tree.layers[i];
                let b = info.backdrop.as_ref()?;
                // The viewport it was painted for, and where the layer's corner lies in it.
                let size = match (&info.kind, &info.sticky) {
                    (TileLayerKind::Sticky, Some(a)) => ((a.viewport.0 * self.scale).round().max(1.0) as u32, (a.viewport.1 * self.scale).round().max(1.0) as u32),
                    _ => info.size_dev,
                };
                let area = Rect::new(0.0, 0.0, size.0 as f32, size.1 as f32);
                let at = self.layer_corner(info, area, self.scroll, self.scale);
                let seen = b.placed((at.0 + b.x as i32, at.1 + b.y as i32), size)?;
                let below = self.compose_below(i, size, &[seen.rect((0, 0))]);
                // (Placed like the layer's own pixels: from the corner of the page's window.)
                Some(seen.still(&below, self.scale).offset_by((info.offset_dev.0 - at.0) as f32, (info.offset_dev.1 - at.1) as f32))
            });
            // What lies under the frames names its layer by number.
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            if !f.unders.is_empty() {
                let tiled = t.tree.layers.len();
                let number = |old: usize| match old {
                    0 => Some(0),
                    n if n < tiled => numbered.iter().rposition(|(i, _)| *i == n).map(|at| at + 1),
                    n => Some(n - tiled + 1 + numbered.len()),
                };
                f.unders = Arc::new(f.unders.iter().filter_map(|u| {
                    Some(rabbithole_engine::RemoteUnder { layer: number(u.layer as usize)? as u16, ..u.clone() })
                }).collect());
            }
            let mut layers: Vec<_> = numbered.into_iter().map(|(_, layer)| layer).collect();
            layers.extend(f.layers.iter().cloned());
            f.layers = layers;
        }
        f
    }

    /// Give the `Animated` layers of this frame new compositor properties
    /// (`FromContent::LayerProps`). Returns the page-grid rectangles (device
    /// px) the change touches, the layers' ink before and after; `None`, and
    /// nothing changed, when the message is for another frame or names a
    /// layer that is not animated.
    pub fn apply_layer_props(&mut self, seq: u64, props: &[(u16, super::tiles::LayerProps)]) -> Option<Vec<(i32, i32, i32, i32)>> {
        use super::tiles::TileLayerKind;
        if self.seq != seq {
            return None;
        }
        let t = self.tiles.as_mut()?;
        let mut tree = (*t.tree).clone();
        let mut damage = Vec::new();
        for (id, p) in props {
            match tree.layers.get_mut(*id as usize) {
                Some(l) if l.kind == TileLayerKind::Animated && p.valid() => {
                    if let Some(ink) = t.layer_ink_bounds(*id as usize) {
                        damage.extend(l.props.iter().map(|old| old.map_bounds(ink)));
                        damage.push(p.map_bounds(ink));
                    }
                    l.props = Some(*p);
                }
                _ => return None,
            }
        }
        t.tree = Arc::new(tree);
        Some(damage)
    }

    /// The pixel at (`x`, `y`) of the base layer's window (tests).
    #[cfg(test)]
    pub fn pixel(&self, x: u32, y: u32) -> Option<u32> {
        match &self.tiles {
            Some(t) => t.pixel(0, x, y),
            None if x < self.canvas.width => self.canvas.data.get(y as usize * self.canvas.width as usize + x as usize).copied(),
            None => None,
        }
    }

    /// Bytes of pixels the frame holds (canvas, tiles).
    pub fn pixel_bytes(&self) -> usize {
        self.canvas.data.len() * 4 + self.tiles.as_ref().map_or(0, |t| t.bytes())
    }

    /// Scale the frame is shown at and where its canvas' top-left corner
    /// lands in the window (device px).
    pub(crate) fn placement(&self, area: Rect, scroll: (f32, f32), scale: f32) -> (f32, f32, f32) {
        #[cfg(target_os = "android")]
        let scroll = if self.hold_scroll { self.scroll } else { scroll };
        // A zoom change is shown at the old scale until the repaint.
        let s = if (scale - self.scale).abs() < 1e-3 { scale } else { self.scale };
        let x = area.x + ((self.origin.0 - scroll.0) * s).round();
        let y = area.y + canvas_offset(self.origin.1, scroll.1, s);
        (s, x, y)
    }

    /// Where the frame's canvas went in the window at the scroll it was
    /// painted for, whole device px (the anchor of sticky layers).
    pub(crate) fn painted_origin(&self, area: Rect, s: f32) -> (i32, i32) {
        let x = area.x + ((self.origin.0 - self.scroll.0) * s).round();
        let y = area.y + canvas_offset(self.origin.1, self.scroll.1, s);
        (x as i32, y as i32)
    }

    /// Where the window of tile layer `info` (not the base) lands in the
    /// window (device px) at `scroll`: a fixed one at the area's corner, a
    /// scrolling one with the page (`base` is where the page window's corner
    /// is), a sticky one where its box lies at `scroll` against the scroll
    /// the frame was painted at (`painted`, see [`Frame::painted_origin`]).
    pub(crate) fn tile_layer_origin(&self, info: &super::tiles::LayerInfo, area: Rect, base: (i32, i32), painted: (i32, i32), scroll: (f32, f32), s: f32) -> (i32, i32) {
        use super::tiles::TileLayerKind;
        let (ox, oy) = info.offset_dev;
        match (info.kind, &info.sticky) {
            (TileLayerKind::Fixed, _) => (area.x as i32 + ox, area.y as i32 + oy),
            (TileLayerKind::Sticky, Some(a)) => {
                // Its viewport position, rounded like the canvas.
                let place = |p: (f32, f32)| {
                    let (dx, dy) = a.offset(p);
                    (((dx - p.0) * s).round() as i32, ((dy - p.1) * s).round() as i32)
                };
                let (now, then) = (place(scroll), place(self.scroll));
                (painted.0 + ox + now.0 - then.0, painted.1 + oy + now.1 - then.1)
            }
            _ => (base.0 + ox, base.1 + oy),
        }
    }

    /// Will `present` overwrite every pixel of `area` with frame pixels in a
    /// `width` x `height` window (so nothing needs to be cleared under it)?
    pub fn covers_area(&self, width: u32, height: u32, area: Rect, scroll: (f32, f32), scale: f32) -> bool {
        let (_, x, y) = self.placement(area, scroll, scale);
        self.covers_at(width, height, x as i32, y as i32, area)
    }

    /// Paint the part of the frame visible at `scroll` into `area` of
    /// `dst` (device px): the frame shifted by the scroll difference, the
    /// page background where it has no pixels.
    pub fn present(&self, dst: &mut Canvas, area: Rect, scroll: (f32, f32), scale: f32) -> Option<(FrameTiming, &'static str)> {
        self.present_within(dst, area, area, scroll, scale)
    }

    /// Like [`Frame::present`], but write only the pixels inside `clip`
    /// (a part of `area`; the frame is placed by `area` as before). Video
    /// layers are composited over the whole area.
    pub fn present_within(&self, dst: &mut Canvas, area: Rect, clip: Rect, scroll: (f32, f32), scale: f32) -> Option<(FrameTiming, &'static str)> {
        self.present_page_within(dst, area, clip, scroll, scale);
        self.present_video(dst, area, scroll, scale)
    }

    /// Like [`Frame::present`], for the GPU path that composes only some
    /// rectangles of the page area on the CPU (`rects`, device px, inside
    /// `area`): the page of each, then the video layers once. Every pixel a
    /// video layer writes lies inside one of `rects` when they include
    /// [`Frame::video_rects`].
    pub fn present_patches(&self, dst: &mut Canvas, area: Rect, rects: &[Rect], scroll: (f32, f32), scale: f32) -> Option<(FrameTiming, &'static str)> {
        for r in rects {
            self.present_page_within(dst, area, *r, scroll, scale);
        }
        self.present_video(dst, area, scroll, scale)
    }

    /// The device rectangles (inside `area`) of the boxes that filter what is shown below them.
    pub fn backdrop_rects(&self, area: Rect, scroll: (f32, f32), scale: f32) -> Vec<Rect> {
        self.live_boxes(area, scroll, scale).map(|(_, r)| r.intersect(&area)).filter(|r| !r.is_empty()).collect()
    }

    /// Each such box, and where it is when the frame is shown at `scroll` and `scale`.
    fn live_boxes(&self, area: Rect, scroll: (f32, f32), scale: f32) -> impl Iterator<Item = (&rabbithole_engine::layout::paint::LiveBackdrop, Rect)> {
        self.tiles.iter().flat_map(|t| &t.tree.layers).filter_map(move |l| {
            let b = l.backdrop.as_deref()?;
            Some((b, b.rect(self.layer_corner(l, area, scroll, scale))))
        })
    }

    /// Where the window of tile layer `info` lands when the frame is shown at `scroll` and `scale`.
    fn layer_corner(&self, info: &super::tiles::LayerInfo, area: Rect, scroll: (f32, f32), scale: f32) -> (i32, i32) {
        let (s, x, y) = self.placement(area, scroll, scale);
        self.tile_layer_origin(info, area, (x as i32, y as i32), self.painted_origin(area, s), scroll, s)
    }

    /// Those of them the CPU has to filter when the GPU draws the page.
    pub fn cpu_backdrop_rects(&self, area: Rect, scroll: (f32, f32), scale: f32) -> Vec<Rect> {
        let (s, ..) = self.placement(area, scroll, scale);
        self.live_boxes(area, scroll, scale).filter_map(|(b, r)| {
            let seen = r.intersect(&area);
            (!seen.is_empty() && crate::gui::gpu::scene::gpu_blur(b, r, area, s).is_none()).then_some(seen)
        }).collect()
    }

    /// `clip` with all of each such box it touches: a box is filtered whole, from what is drawn
    /// below it.
    pub(crate) fn with_backdrops(&self, area: Rect, corner: (i32, i32), mut clip: Rect, scroll: (f32, f32), scale: f32) -> Rect {
        let mut boxes: Vec<Rect> = self.backdrop_rects(area, scroll, scale).into_iter().map(|r| r.translate(-corner.0 as f32, -corner.1 as f32)).collect();
        while let Some(i) = boxes.iter().position(|b| !b.intersect(&clip).is_empty()) {
            clip = clip.union(&boxes.swap_remove(i));
        }
        clip
    }

    /// The device rectangles (inside `area`) the video layers of the frame
    /// composite into when it is shown at `scroll` and `scale`: empty at
    /// any other scroll or zoom, as `present` composites no video then.
    pub fn video_rects(&self, area: Rect, scroll: (f32, f32), scale: f32) -> Vec<Rect> {
        if self.video.is_empty() || scroll != self.scroll || scale != self.scale {
            return Vec::new();
        }
        self.video.iter().map(|v| v.plane.device_clip().translate(area.x, area.y).intersect(&area)).filter(|r| !r.is_empty()).collect()
    }

    /// What a tile frame shows under its layer `layer` where it was painted for: the viewport of
    /// `size` device px, drawn at least inside `rects`.
    pub(crate) fn compose_below(&self, layer: usize, size: (u32, u32), rects: &[Rect]) -> Canvas {
        let mut dst = Canvas::new(size.0, size.1);
        let Some(t) = &self.tiles else { return dst };
        let mut under = t.clone();
        let mut tree = (*under.tree).clone();
        tree.layers.truncate(layer);
        under.tree = Arc::new(tree);
        under.updates.retain(|u| (u.key.layer as usize) < layer);
        let area = Rect::new(0.0, 0.0, size.0 as f32, size.1 as f32);
        let (s, x, y) = self.placement(area, self.scroll, self.scale);
        for r in rects {
            // (Effects snap their boxes to device pixels.)
            let clip = Rect::new(r.x.floor() - 3.0, r.y.floor() - 3.0, r.w.ceil() + 7.0, r.h.ceil() + 7.0).intersect(&area);
            let clip = self.with_backdrops(area, (0, 0), clip, self.scroll, self.scale);
            dst.fill_rect(clip, Color { a: 255, ..self.background });
            blit_tiled(&mut dst, &under, x as i32, y as i32, clip);
            self.blend_tile_layers(&mut dst, &under, area, (x as i32, y as i32), clip, (0, 0), self.scroll, s, usize::MAX);
        }
        dst
    }

    /// The page (tiles or canvas, layers) of `present_within`, without video.
    fn present_page_within(&self, dst: &mut Canvas, area: Rect, clip: Rect, scroll: (f32, f32), scale: f32) {
        self.present_layers(dst, area, clip, (0, 0), scroll, scale, true, None);
    }

    /// Like [`Frame::present_within`] for a frame whose pixels are all in its
    /// layers (`Backdrop::Clear`): they are composited over what `dst` holds.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    pub(crate) fn present_over(&self, dst: &mut Canvas, area: Rect, clip: Rect, scroll: (f32, f32), scale: f32) {
        self.present_layers(dst, area, clip, (0, 0), scroll, scale, false, None);
        self.present_video(dst, area, scroll, scale);
    }

    /// What this frame shows under the remote frame `under` tells about, at
    /// any `scroll`: the layers below the one with the frame's placeholder,
    /// then what is under it in that layer. `dst` is a part of the window that
    /// `area` lies in: its corner is at `corner` there, and `clip` in its own
    /// pixels. `base`: with the page's own base, not over what `dst` holds.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn present_under(&self, dst: &mut Canvas, area: Rect, clip: Rect, corner: (i32, i32), scroll: (f32, f32), scale: f32, base: bool, under: &rabbithole_engine::RemoteUnder) {
        self.present_layers(dst, area, clip, corner, scroll, scale, base, Some(under));
    }

    /// Whether the frame looks the same whenever it is shown at one scroll:
    /// no live video and nothing a compositor animates.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    pub(crate) fn is_still(&self) -> bool {
        self.video.is_empty() && self.tiles.as_ref().is_none_or(|t| t.tree.layers.iter().all(|l| l.kind != super::tiles::TileLayerKind::Animated))
    }

    /// Whether no layer reads what is below it.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    pub(crate) fn filters_nothing(&self) -> bool {
        self.tiles.as_ref().is_none_or(|t| t.tree.layers.iter().all(|l| l.backdrop.is_none()))
    }

    #[allow(clippy::too_many_arguments)]
    fn present_layers(&self, dst: &mut Canvas, area: Rect, clip: Rect, corner: (i32, i32), scroll: (f32, f32), scale: f32, base: bool, under: Option<&rabbithole_engine::RemoteUnder>) {
        // Every position is worked out in the window and then moved, so that
        // it is rounded the same way wherever `dst` lies.
        let (s, x, y) = self.placement(area, scroll, scale);
        let (x, y) = (x as i32, y as i32);
        let (cx, cy) = (x - corner.0, y - corner.1);
        let clip = if corner == (0, 0) { clip.intersect(&area) } else { clip };
        // (Boxes filtered whole; over other pixels only what was asked for is drawn.)
        let clip = if base { self.with_backdrops(area, corner, clip, scroll, scale) } else { clip };
        let below = under.map(|u| u.layer as usize);
        if base {
            // (Pieces of what lies under a frame may be missing.)
            if below == Some(0) || !self.covers_at(dst.width, dst.height, cx, cy, clip) {
                dst.fill_rect(clip, if self.background.a > 0 { Color { a: 255, ..self.background } } else { Color::WHITE });
            }
            // (The base with the placeholder is wholly replaced by what is under it.)
            if below != Some(0) {
                match &self.tiles {
                    Some(t) => {
                        let (timer, faults) = (crate::gui::scrollstats::start(), crate::gui::scrollstats::on().then(crate::gui::scrollstats::thread_minor_faults));
                        match &t.page {
                            Some(page) => blit_clipped(dst, page, cx, cy, clip),
                            None => blit_tiled(dst, t, cx, cy, clip),
                        }
                        crate::gui::scrollstats::end(crate::gui::scrollstats::C::UiBlitUs, timer);
                        if timer.is_some() && rabbithole_engine::tiles::opt_in("BLITBENCH") {
                            blit_bench(t, dst.width, dst.height, cx, cy, clip);
                        }
                        if let Some(f) = faults {
                            crate::gui::scrollstats::add(crate::gui::scrollstats::C::UiBlitFaults, crate::gui::scrollstats::thread_minor_faults().saturating_sub(f));
                        }
                    }
                    None => blit_clipped(dst, &self.canvas, cx, cy, clip),
                }
            }
        }
        let painted = self.painted_origin(area, s);
        let tiled = self.tiles.as_ref().map_or(0, |t| t.tree.layers.len().saturating_sub(1));
        if let Some(t) = &self.tiles {
            let timer = crate::gui::scrollstats::start();
            self.blend_tile_layers(dst, t, area, (x, y), clip, corner, scroll, s, below.unwrap_or(usize::MAX));
            crate::gui::scrollstats::end(crate::gui::scrollstats::C::UiBlitUs, timer);
        }
        let bands = below.map_or(self.layers.len(), |n| n.saturating_sub(tiled + 1).min(self.layers.len()));
        let place = |layer: &PageLayer| {
            let at = layer.position(area, (x as f32, y as f32), (painted.0 as f32, painted.1 as f32), scroll, s);
            if corner == (0, 0) { at } else { (at.0.floor() - corner.0 as f32, at.1.floor() - corner.1 as f32) }
        };
        for layer in &self.layers[..bands] {
            layer.paint(dst, clip, place(layer));
        }
        let Some(under) = under else { return };
        // Where the pixels of the placeholder's own layer start.
        let at = match under.layer as usize {
            0 => (cx, cy),
            n if n <= tiled => {
                let info = &self.tiles.as_ref().expect("tiles").tree.layers[n];
                let (x, y) = self.tile_layer_origin(info, area, (x, y), painted, scroll, s);
                (x - corner.0, y - corner.1)
            }
            n => match self.layers.get(n - tiled - 1) {
                Some(layer) => { let at = place(layer); (at.0 as i32, at.1 as i32) }
                None => return,
            },
        };
        for piece in &under.pieces { blend_under(dst, clip, (at.0 + piece.offset.0, at.1 + piece.offset.1), piece); }
    }

    /// The video layers of `present_within`, composited over what the page
    /// left in `dst`; the timing of the last picture.
    fn present_video(&self, dst: &mut Canvas, area: Rect, scroll: (f32, f32), scale: f32) -> Option<(FrameTiming, &'static str)> {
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

    /// Composite the transparent layers of a tiled frame over the page, at the
    /// places `PageLayer::position` gives the same layers: a fixed one at the
    /// area's corner, a scrolling one with the page, a sticky one where its
    /// box lies at `scroll` (its anchor, against the scroll the frame was
    /// painted at). `base` is where the page window's corner is, `corner` that
    /// of `dst` in the window, and `end` the first layer left out.
    #[allow(clippy::too_many_arguments)]
    fn blend_tile_layers(&self, dst: &mut Canvas, t: &TiledFrame, area: Rect, base: (i32, i32), clip: Rect, corner: (i32, i32), scroll: (f32, f32), s: f32, end: usize) {
        let Some((cx0, cy0, cx1, cy1)) = clip_ints(dst.width, dst.height, clip) else { return };
        let painted = self.painted_origin(area, s);
        for (i, info) in t.tree.layers.iter().enumerate().take(end).skip(1).filter(|(_, l)| !l.kind.is_detail()) {
            if info.kind == super::tiles::TileLayerKind::Animated {
                // Moved and faded by the compositor properties, on the page grid: its origin lies where the base's window corner does, less that corner's grid position.
                if let Some(p) = &info.props {
                    let (ox, oy) = info.offset_dev;
                    let o = t.tree.layers[0].origin_dev;
                    t.blend_animated(i, dst, (base.0 - corner.0 - o.0 + ox, base.1 - corner.1 - o.1 + oy), p, (cx0, cy0, cx1, cy1));
                }
                continue;
            }
            let (x, y) = self.tile_layer_origin(info, area, base, painted, scroll, s);
            let (x, y) = (x - corner.0, y - corner.1);
            if let Some(b) = info.backdrop.as_ref().filter(|b| !b.rect((x, y)).intersect(&clip).is_empty() && super::cpu_filters::take(b.pixels(s))) {
                let timer = crate::gui::scrollstats::start();
                b.paint(dst, (x, y), area.translate(-corner.0 as f32, -corner.1 as f32), clip, s);
                if let Some(t) = timer {
                    crate::gui::scrollstats::trace(&format!("live blur box={}x{} ms={:.1}", b.w, b.h, t.elapsed().as_secs_f64() * 1000.0));
                }
            }
            t.blend(i, dst, x, y, (cx0 - x, cy0 - y, cx1 - x, cy1 - y));
        }
    }

    /// Device px of a viewport `vh` CSS px tall at vertical `scroll` that the
    /// frame's canvas does not cover (page edges do not count).
    pub fn missing_px(&self, vh: f32, scroll: f32, scale: f32) -> f32 {
        #[cfg(target_os = "android")]
        let scroll = if self.hold_scroll { self.scroll.1 } else { scroll };
        let s = if (scale - self.scale).abs() < 1e-3 { scale } else { self.scale };
        let top = if self.origin.1 <= 0.0 { 0.0 } else { (self.origin.1 - scroll).max(0.0) };
        let covered_bottom = self.origin.1 + self.canvas_size().1 as f32 / s;
        let bottom = if covered_bottom >= self.content.1 - 0.5 { 0.0 } else { (scroll + vh - covered_bottom).max(0.0) };
        let mut missing = (top + bottom) * s;
        if let Some(t) = &self.tiles {
            // Tiles the frame lacks inside the viewport show nothing yet.
            let rows = ((scroll - self.origin.1) * s).round() as i32;
            missing += t.missing_rows(0, rows, rows + (vh * s).round() as i32) as f32;
        }
        missing
    }

    /// The share (0 to 1) of that viewport's area with no painted pixels, and the part of it that lies
    /// beyond the canvas (painted for another position): the rows the canvas does
    /// not reach and the tiles the frame lacks (scroll stats: [`Frame::missing_px`] counts a row of
    /// tiles with one gap as a whole gap).
    pub fn missing_share(&self, vh: f32, scroll: f32, scale: f32) -> (f32, f32) {
        #[cfg(target_os = "android")]
        let scroll = if self.hold_scroll { self.scroll.1 } else { scroll };
        let s = if (scale - self.scale).abs() < 1e-3 { scale } else { self.scale };
        let view = vh * s;
        if view < 1.0 {
            return (0.0, 0.0);
        }
        let Some(t) = &self.tiles else {
            let share = (self.missing_px(vh, scroll, scale) / view).min(1.0);
            return (share, share);
        };
        let top = if self.origin.1 <= 0.0 { 0.0 } else { (self.origin.1 - scroll).max(0.0) };
        let covered_bottom = self.origin.1 + self.canvas_size().1 as f32 / s;
        let bottom = if covered_bottom >= self.content.1 - 0.5 { 0.0 } else { (scroll + vh - covered_bottom).max(0.0) };
        let rows = ((scroll - self.origin.1) * s).round() as i32;
        let tiles = t.missing_area(0, rows, rows + view.round() as i32) as f32 / self.canvas_size().0.max(1) as f32;
        ((((top + bottom) * s + tiles) / view).min(1.0), ((top + bottom) * s / view).min(1.0))
    }

    /// Will `blit` of the base layer at window position (`x`, `y`) overwrite
    /// every pixel `fill_rect(clip)` would touch in a `dw` x `dh` canvas?
    fn covers_at(&self, dw: u32, dh: u32, x: i32, y: i32, clip: Rect) -> bool {
        match &self.tiles {
            None => covers(dw, dh, &self.canvas, x, y, clip),
            Some(t) if t.page.as_ref().is_some_and(|p| (p.width, p.height) == self.canvas_size()) => {
                covers(dw, dh, t.page.as_ref().expect("page"), x, y, clip)
            }
            Some(t) => {
                let (w, h) = self.canvas_size();
                let Some((cx0, cy0, cx1, cy1)) = clip_ints(dw, dh, clip) else { return false };
                x <= cx0 && y <= cy0 && x + w as i32 >= cx1 && y + h as i32 >= cy1 && t.covers(0, (cx0 - x, cy0 - y, cx1 - x, cy1 - y))
            }
        }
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

/// (document rect, fixed, can scroll x, can scroll y).
pub type ScrollContainer = (Rect, bool, bool, bool);

/// Is the viewport point `css` over the container when the page is at `scroll`?
pub fn container_covers((r, fixed, ..): &ScrollContainer, css: (f32, f32), scroll: (f32, f32)) -> bool {
    if *fixed { r.contains(css.0, css.1) } else { r.contains(css.0 + scroll.0, css.1 + scroll.1) }
}

fn container_at(list: &[ScrollContainer], css: (f32, f32), scroll: (f32, f32), axis: Option<bool>) -> bool {
    list.iter().any(|c| {
        let (_, _, can_x, can_y) = c;
        container_covers(c, css, scroll) && match axis {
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

/// The pixels `clip` reaches in a `dw` x `dh` canvas (left, top, right,
/// bottom), `None` when it is empty.
pub(crate) fn clip_ints(dw: u32, dh: u32, clip: Rect) -> Option<(i32, i32, i32, i32)> {
    if clip.is_empty() {
        return None;
    }
    let cx0 = (clip.x.floor() as i32).max(0);
    let cy0 = (clip.y.floor() as i32).max(0);
    let cx1 = (clip.right().ceil() as i32).min(dw as i32);
    let cy1 = (clip.bottom().ceil() as i32).min(dh as i32);
    Some((cx0, cy0, cx1, cy1))
}

/// Device rows from the top of the window to the top of a canvas painted from
/// `origin` (CSS px, on a whole device row) when the page is scrolled to
/// `scroll`. Each position is rounded on its own, so the row shown does not
/// depend on where the canvas starts: rounding their difference put it one row
/// apart between canvases when the scroll was on half a device pixel.
pub(super) fn canvas_offset(origin: f32, scroll: f32, scale: f32) -> f32 {
    (origin * scale).round() - (scroll * scale).round()
}

/// Composite what is under a remote frame (premultiplied ARGB) with its corner
/// at `at`, inside `clip`. Every pixel takes the same steps whatever it holds.
fn blend_under(dst: &mut Canvas, clip: Rect, at: (i32, i32), under: &rabbithole_engine::UnderPiece) {
    let Some((cx0, cy0, cx1, cy1)) = clip_ints(dst.width, dst.height, clip) else { return };
    let (x0, y0) = (at.0.max(cx0), at.1.max(cy0));
    let (x1, y1) = (at.0.saturating_add(under.width as i32).min(cx1), at.1.saturating_add(under.height as i32).min(cy1));
    if x0 >= x1 || y0 >= y1 || under.pixels.len() != under.width as usize * under.height as usize { return; }
    let mut row = vec![0u32; (x1 - x0) as usize];
    for y in y0..y1 {
        under.pixels.copy_to((y - at.1) as usize * under.width as usize + (x0 - at.0) as usize, &mut row);
        let start = y as usize * dst.width as usize + x0 as usize;
        for (d, &p) in dst.data[start..start + row.len()].iter_mut().zip(&row) {
            let rest = 255 - (p >> 24);
            let channel = |shift: u32| (((p >> shift) & 255) + (((*d >> shift) & 255) * rest + 127) / 255).min(255) << shift;
            *d = channel(16) | channel(8) | channel(0);
        }
    }
}

/// Copy the base layer's tiles to `dst`, the window's corner at (x, y), only inside `clip`.
fn blit_tiled(dst: &mut Canvas, t: &TiledFrame, x: i32, y: i32, clip: Rect) {
    if let Some((cx0, cy0, cx1, cy1)) = clip_ints(dst.width, dst.height, clip) {
        t.blit(0, dst, x, y, (cx0 - x, cy0 - y, cx1 - x, cy1 - y));
    }
}

/// Measurement (`RH_TILES_BLITBENCH=1`, scroll statistics on): the same copy
/// done two other ways, into a scratch canvas, counted apart. B: a tile at a
/// time. C: one copy from the frame composed beforehand (the cost of
/// composing goes to D, once per frame).
fn blit_bench(t: &TiledFrame, dw: u32, dh: u32, x: i32, y: i32, clip: Rect) {
    use crate::gui::scrollstats::{add, C};
    use std::time::Instant;
    static SCRATCH: Mutex<(Vec<u32>, usize, usize, Option<Pixels>)> = Mutex::new((Vec::new(), 0, 0, None));
    let Some((cx0, cy0, cx1, cy1)) = clip_ints(dw, dh, clip) else { return };
    let mut guard = SCRATCH.lock().unwrap_or_else(|e| e.into_inner());
    let (data, ptr, len, composed) = &mut *guard;
    data.resize(dw as usize * dh as usize, 0);
    let mut scratch = Canvas::from_pixels(dw, dh, std::mem::take(data));
    let started = Instant::now();
    t.blit_tile_major(&mut scratch, x, y, (cx0 - x, cy0 - y, cx1 - x, cy1 - y));
    add(C::UiBlitBUs, started.elapsed().as_micros() as u64);
    let key = (t.updates.as_ptr() as usize, t.updates.len());
    if (*ptr, *len) != key {
        let started = Instant::now();
        *composed = Some(t.compose(0, 0));
        (*ptr, *len) = key;
        add(C::UiBlitDUs, started.elapsed().as_micros() as u64);
    }
    let started = Instant::now();
    if let Some(c) = composed {
        blit_clipped(&mut scratch, c, x, y, clip);
    }
    add(C::UiBlitCUs, started.elapsed().as_micros() as u64);
    *data = scratch.data;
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
    let pixels: &[u32] = &src.data;
    if n == sw && n == dw {
        // A vertical scroll usually copies whole scanlines. Resolve the
        // shared snapshot once and pass one contiguous range to memcpy.
        let start = (y0 - y) as usize * sw;
        let count = (y1 - y0) as usize * sw;
        dst.data[y0 as usize * dw..y1 as usize * dw].copy_from_slice(&pixels[start..start + count]);
        return;
    }
    for py in y0..y1 {
        let srow = (py - y) as usize * sw + (x0 - x) as usize;
        let drow = py as usize * dw + x0 as usize;
        dst.data[drow..drow + n].copy_from_slice(&pixels[srow..srow + n]);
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
    fn full_width_blit_reads_one_snapshot_and_only_the_visible_rows() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Source(Vec<u32>, AtomicUsize);
        impl PixelSource for Source {
            fn pixels(&self) -> &[u32] {
                self.1.fetch_add(1, Ordering::Relaxed);
                &self.0
            }
        }
        let source = Arc::new(Source((0..32).collect(), AtomicUsize::new(0)));
        let src = Pixels { width: 4, height: 8, data: PixelData::shared(source.clone(), 32) };
        let mut dst = Canvas::new(4, 6);
        dst.data.fill(99);
        source.1.store(0, Ordering::Relaxed);
        blit_clipped(&mut dst, &src, 0, -2, Rect::new(0.0, 1.0, 4.0, 4.0));
        assert_eq!(source.1.load(Ordering::Relaxed), 1);
        assert_eq!(&dst.data[..4], &[99; 4]);
        assert_eq!(&dst.data[4..20], &source.0[12..28]);
        assert_eq!(&dst.data[20..], &[99; 4]);
    }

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
            tiles: None,
            origin: (0.0, 50.0),
            scale: 1.0,
            scroll: (0.0, 60.0),
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            remote_revision: 0,
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            mattes: Default::default(),
            backdrop: Default::default(),
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            unders: Default::default(),
            content: (2.0, 1000.0), min_scroll_x: 0.0,
            background: Color::WHITE,
            #[cfg(target_os = "android")]
            hold_scroll: false,
            #[cfg(target_os = "android")]
            remote_revision: 0,
            layers: Vec::new(), video: Vec::new(), raster_timing: None, scroll_containers: Arc::new(Vec::new()), touch_areas: Default::default(), blocked_buttons: Arc::new(Vec::new()),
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
            tiles: None,
            origin: (0.0, origin_y),
            scale: 1.0,
            scroll: (0.0, 0.0),
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            remote_revision: 0,
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            mattes: Default::default(),
            backdrop: Default::default(),
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            unders: Default::default(),
            content: (2.0, 1000.0), min_scroll_x: 0.0,
            background: Color::rgb(1, 2, 3),
            #[cfg(target_os = "android")]
            hold_scroll: false,
            #[cfg(target_os = "android")]
            remote_revision: 0,
            layers: Vec::new(), video: Vec::new(), raster_timing: None, scroll_containers: Arc::new(Vec::new()), touch_areas: Default::default(), blocked_buttons: Arc::new(Vec::new()),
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
