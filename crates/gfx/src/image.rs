//! Decoded raster images (RGBA8), including animations (GIF, APNG,
//! animated WebP), AVIF (pure-Rust AV1 via `rav1d`), ICC colour
//! management (via `moxcms`) and decode-time downscaling of huge images.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct Image {
    /// Pixel dimensions of `rgba` (may be smaller than the natural size
    /// when a huge image was downscaled at decode time).
    pub width: u32,
    pub height: u32,
    /// Straight (non-premultiplied) RGBA, row-major (first frame of an
    /// animation; use [`Image::pixels`] for the current frame).
    /// Different source densities can give these pixels different natural
    /// sizes. Keep the decoded allocation shared across those image views.
    pub rgba: Arc<Vec<u8>>,
    /// The current decoded picture of a video element.
    pub video_frame: bool,
    /// The raster of a child frame (iframe): painted 1:1 at whole device pixels.
    pub frame_raster: bool,
    /// Intrinsic size in CSS pixels (what layout and `naturalWidth` see).
    pub natural_width: u32,
    pub natural_height: u32,
    /// Frames of an animated image (GIF / APNG / animated WebP).
    pub anim: Option<Arc<Animation>>,
    /// Placeholder for a resource that failed to load or decode (layout
    /// shows the broken-image icon / alt text instead).
    pub broken: bool,
    /// The natural size is only the default object size: the image has
    /// no natural aspect ratio (an SVG without width/height or viewBox).
    pub no_ratio: bool,
    /// A vector image (SVG): optional natural dimensions and a renderer
    /// for any concrete size. `rgba` holds a rendering at the default size.
    pub vector: Option<Arc<Vector>>,
    /// The pixels as stored, when EXIF orientation turned them
    /// (`image-orientation: none` shows these).
    pub unoriented: Option<Arc<Image>>,
    /// The compressed file this picture was decoded from, kept for large
    /// stills so the pixels can be reduced to the displayed size (a
    /// *display variant*) and decoded again at full size when needed.
    pub source: Option<Arc<ImageSource>>,
    /// Where the pixels of a loaded resource came from. It decides which
    /// documents may read them back; `None` (unknown) is read by none.
    pub access: Option<Arc<ImageAccess>>,
}

/// HTML "origin-clean" for the response an image was decoded from.
#[derive(Debug)]
pub struct ImageAccess {
    /// The origin of every URL of the response: the request's, each
    /// redirect target and the final one (`null`: opaque, such as
    /// `file:`). Empty for a resource no server had a part in (`data:`, `blob:`), which every document may
    /// read.
    pub origins: Vec<String>,
    /// The CORS request it answered: (`Origin` sent, with credentials), and
    /// whether the response allowed it.
    pub cors: Option<(String, bool, bool)>,
}

impl ImageAccess {
    fn same_origin(&self, origin: &str) -> bool {
        self.origins.iter().all(|o| o == origin)
    }

    /// Whether a document of `origin` may read the pixels it loaded with the
    /// `crossorigin` setting `credentials` (`None`: without the attribute,
    /// else whether it asks to send credentials).
    pub fn readable_by(&self, origin: &str, credentials: Option<bool>) -> bool {
        // An opaque origin ("null") is the same as no other.
        self.origins.is_empty()
            || (origin != "null" && self.same_origin(origin))
            || matches!((&self.cors, credentials), (Some((o, c, true)), Some(asked)) if o == origin && *c == asked)
    }
}

// Tiles are rastered on other threads from the same display list: its images
// must be shareable across threads.
const _: fn() = || {
    fn send_sync<T: Send + Sync>() {}
    send_sync::<Image>();
};

/// The encoded bytes of an image plus the pixel size of its full decode.
pub struct ImageSource {
    pub bytes: Arc<[u8]>,
    pub full_width: u32,
    pub full_height: u32,
}

impl ImageSource {
    /// Recover a still after discarding its decoded pixels. The same bytes
    /// can have different natural dimensions on two srcset elements.
    pub fn decode(self: &Arc<Self>, natural_width: u32, natural_height: u32) -> Option<Image> {
        let mut full = Image::decode(&self.bytes)?;
        full.natural_width = natural_width;
        full.natural_height = natural_height;
        full.source = Some(self.clone());
        (full.width == self.full_width && full.height == self.full_height).then_some(full)
    }
}

impl std::fmt::Debug for ImageSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ImageSource({} bytes, {}x{})", self.bytes.len(), self.full_width, self.full_height)
    }
}

/// Stills below this many pixels are never reduced.
pub const MIN_VARIANT_PIXELS: u64 = 512 * 512;
/// A variant keeps this much more resolution than the displayed size needs.
const VARIANT_MARGIN: f32 = 1.25;

/// Smallest size of the series 1, 2, 3, 4, 6, 8, 11, 16, 23, 32, ... (powers
/// of 2^(1/2)) that is at least `n`: small layout changes land in the same
/// bucket and do not cause another reduction.
pub fn size_bucket(n: u32) -> u32 {
    let n = n.max(1);
    let mut k = 0u32;
    loop {
        let b = (2f64.powf(k as f64 / 2.0)).round() as u32;
        if b >= n {
            return b;
        }
        k += 1;
    }
}

/// Renders a vector image at a concrete size of `w`×`h` CSS px into
/// `w·scale`×`h·scale` pixels.
pub trait VectorRender: Send + Sync {
    fn render(&self, w: f32, h: f32, scale: f32) -> Option<Image>;
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct VectorSize {
    viewport: [u32; 2],
    pixels: [u16; 2],
}

/// A vector image: natural dimensions are each optional (CSS Images 3
/// §4.1), and renderings at concrete sizes are cached.
pub struct Vector {
    pub width: Option<f32>,
    pub height: Option<f32>,
    /// Natural aspect ratio (width / height).
    pub ratio: Option<f32>,
    /// Natural width / height of zero (from zero-length attributes).
    pub zero_size: (bool, bool),
    /// The picture for elements of the dark color scheme, when the document
    /// asks for the scheme (`prefers-color-scheme`).
    pub dark: Option<Arc<Image>>,
    renderer: Box<dyn VectorRender>,
    cache: Mutex<Vec<(VectorSize, Arc<Image>)>>,
}

impl std::fmt::Debug for Vector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Vector").field("width", &self.width).field("height", &self.height).field("ratio", &self.ratio).finish()
    }
}

impl Vector {
    pub fn new(width: Option<f32>, height: Option<f32>, ratio: Option<f32>, renderer: Box<dyn VectorRender>) -> Vector {
        let ratio = ratio.filter(|r| r.is_finite() && *r > 0.0);
        Vector { width, height, ratio, zero_size: (false, false), dark: None, renderer, cache: Mutex::new(Vec::new()) }
    }

    /// A rendering at concrete size `w`×`h` CSS px with `scale` pixels per
    /// px (cached; at most 4096 pixels per side).
    pub fn at_size(&self, w: f32, h: f32, scale: f32) -> Option<Arc<Image>> {
        if !(w.is_finite() && h.is_finite() && scale.is_finite() && scale > 0.0) || w * scale < 0.5 || h * scale < 0.5 {
            return None;
        }
        // Raising a tiny scale after the cap can request more than 4096
        // pixels per side, e.g. for a very large viewport under CSS zoom.
        let scale = scale.min(4096.0 / w.max(h));
        // Keep sharing across 1/64 px layout fluctuations, but never
        // reuse a raster of a different pixel size. At high zoom a subpixel
        // change can span multiple pixels. Keep exact viewports there
        // and at tiny scales where the 1/64 grid itself can overflow.
        let viewport = |v: f32| {
            if (1.0 / 64.0..=64.0).contains(&scale) { ((v * 64.0).round() / 64.0).to_bits() } else { v.to_bits() }
        };
        let pixels = |v: f32| (v * scale).round().max(1.0) as u16;
        let key = VectorSize { viewport: [viewport(w), viewport(h)], pixels: [pixels(w), pixels(h)] };
        let mut cache = self.cache.lock().ok()?;
        if let Some(i) = cache.iter().position(|(k, _)| *k == key) {
            let hit = cache.remove(i);
            let img = hit.1.clone();
            cache.push(hit);
            return Some(img);
        }
        let img = Arc::new(self.renderer.render(w, h, scale)?);
        cache.push((key, img.clone()));
        // An icon used at many sizes keeps all of them: small ones cost
        // next to nothing, and eight are kept whatever they cost.
        let bytes = |c: &[(VectorSize, Arc<Image>)]| c.iter().map(|(_, i)| i.width as usize * i.height as usize * 4).sum::<usize>();
        while cache.len() > 64 || cache.len() > 8 && bytes(&cache) > 512 * 1024 {
            cache.remove(0);
        }
        Some(img)
    }
}

/// Frames of an animated image plus its playback position. The current
/// frame is shared by every holder of the image, so the engine can advance
/// it without rebuilding layout or display lists.
#[derive(Debug)]
pub struct Animation {
    pub frames: Vec<AnimFrame>,
    /// Number of full plays (0 = forever).
    pub loop_count: u32,
    current: AtomicUsize,
    /// While a paint holds a [`FrameSnapshot`]: the frame every reader of
    /// [`Image::pixels`] sees (`NO_FRAME` otherwise). `current` keeps
    /// advancing underneath.
    frozen: AtomicUsize,
    /// Snapshots currently holding `frozen`.
    freezers: AtomicUsize,
    started: Mutex<Option<Instant>>,
}

const NO_FRAME: usize = usize::MAX;

#[derive(Debug, Clone)]
pub struct AnimFrame {
    pub rgba: Vec<u8>,
    pub delay_ms: u32,
}

/// Limits applied while decoding.
#[derive(Debug, Clone, Copy)]
pub struct DecodeOptions {
    /// Downscale images with more pixels than this (natural size kept).
    pub max_pixels: u64,
    /// Upper bound for all frames of an animation together (bytes).
    pub max_animation_bytes: usize,
    /// Apply embedded ICC profiles (convert to sRGB).
    pub color_manage: bool,
}

/// Process-wide default limits (see [`set_default_decode_limits`]).
static DEFAULT_MAX_PIXELS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(4096 * 4096);
static DEFAULT_MAX_ANIMATION_BYTES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(96 * 1024 * 1024);

/// Change the limits [`DecodeOptions::default`] hands out (small devices
/// lower them at startup; the built-in values stay the defaults).
pub fn set_default_decode_limits(max_pixels: u64, max_animation_bytes: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    DEFAULT_MAX_PIXELS.store(max_pixels, Relaxed);
    DEFAULT_MAX_ANIMATION_BYTES.store(max_animation_bytes, Relaxed);
}

impl Default for DecodeOptions {
    fn default() -> Self {
        use std::sync::atomic::Ordering::Relaxed;
        DecodeOptions { max_pixels: DEFAULT_MAX_PIXELS.load(Relaxed), max_animation_bytes: DEFAULT_MAX_ANIMATION_BYTES.load(Relaxed), color_manage: true }
    }
}

/// Container format sniffed from the first bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Png,
    Jpeg,
    Gif,
    WebP,
    Bmp,
    Ico,
    Avif,
    Svg,
    Unknown,
}

/// Sniff an image format from its magic bytes (MIME sniffing).
pub fn sniff(bytes: &[u8]) -> Format {
    let b = bytes;
    if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        Format::Png
    } else if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Format::Jpeg
    } else if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        Format::Gif
    } else if b.len() >= 12 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        Format::WebP
    } else if b.starts_with(b"BM") {
        Format::Bmp
    } else if b.starts_with(&[0, 0, 1, 0]) || b.starts_with(&[0, 0, 2, 0]) {
        Format::Ico
    } else if b.len() >= 12 && &b[4..8] == b"ftyp" && b[8..b.len().min(64)].windows(4).any(|w| w == b"avif" || w == b"avis") {
        Format::Avif
    } else {
        let head = &b[..b.len().min(1024)];
        let s = String::from_utf8_lossy(head);
        if s.contains("<svg") {
            Format::Svg
        } else {
            Format::Unknown
        }
    }
}

/// Image MIME types we can decode (for `<source type>` / `image-set(type())`).
pub fn supports_mime(mime: &str) -> bool {
    let m = mime.trim().to_ascii_lowercase();
    let m = m.split(';').next().unwrap_or("").trim();
    matches!(
        m,
        "image/png"
            | "image/apng"
            | "image/jpeg"
            | "image/jpg"
            | "image/pjpeg"
            | "image/gif"
            | "image/webp"
            | "image/bmp"
            | "image/x-icon"
            | "image/vnd.microsoft.icon"
            | "image/avif"
            | "image/svg+xml"
    )
}

enum Storage<'a> {
    All,
    Exclusive,
    Unique(&'a mut std::collections::HashSet<*const ()>),
}

impl Storage<'_> {
    fn include<T: ?Sized>(&mut self, data: &Arc<T>) -> bool {
        match self {
            Self::All => true,
            Self::Exclusive => Arc::strong_count(data) == 1,
            Self::Unique(seen) => seen.insert(Arc::as_ptr(data).cast()),
        }
    }
}

// Only whole pages inside the initialized bytes belong to this buffer.
// The allocator can keep metadata or other objects on the two edge pages.
#[cfg(any(test, target_os = "linux", target_os = "android"))]
fn whole_pages(bytes: &mut [u8], page: usize) -> &mut [u8] {
    if !page.is_power_of_two() {
        return &mut [];
    }
    let start = bytes.as_ptr().align_offset(page);
    let Some(tail) = bytes.get_mut(start..) else { return &mut [] };
    let len = tail.len() / page * page;
    &mut tail[..len]
}

impl Image {
    /// Consume an evicted image during an explicit memory trim. Some heaps
    /// retain large free allocations even after a process-wide purge.
    pub fn discard_on_trim(self: Arc<Self>) {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            // A page can still own the image or another density can own
            // the same pixels. Take ownership of both before changing any byte.
            let Some(mut pixels) = Arc::into_inner(self).and_then(|image| Arc::into_inner(image.rgba)) else { return };
            if pixels.len() < 256 * 1024 {
                return;
            }
            // Discarding tagged memory can reset allocation tags before
            // the allocator gets the original pointer back. Let it free
            // such buffers itself, without stripping the tag.
            #[cfg(all(target_arch = "aarch64", target_pointer_width = "64"))]
            if pixels.as_ptr().addr() >> 56 != 0 {
                return;
            }
            // SAFETY: sysconf takes a constant selector and no pointers.
            let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
            if page <= 0 {
                return;
            }
            let pages = whole_pages(&mut pixels, page as usize);
            if !pages.is_empty() {
                // SAFETY: the entire aligned range is exclusively owned by
                // this Vec<u8>. Discarding its contents leaves valid bytes.
                // The Vec is dropped normally whether or not the advice works.
                unsafe { libc::madvise(pages.as_mut_ptr().cast(), pages.len(), libc::MADV_DONTNEED) };
            }
        }
    }

    /// Approximate heap bytes held by this image: (pixels, animation frames).
    pub fn heap_bytes(&self) -> (usize, usize) {
        self.storage_bytes(Storage::All)
    }

    /// As above, counting each backing allocation once across live views.
    pub fn heap_bytes_once(&self, seen: &mut std::collections::HashSet<*const ()>) -> (usize, usize) {
        self.storage_bytes(Storage::Unique(seen))
    }

    /// Storage released with the last reference to this image. Other images
    /// can still own the pixels, encoded source or animation independently.
    pub fn unshared_bytes(&self) -> usize {
        let (a, b) = self.storage_bytes(Storage::Exclusive);
        a + b
    }

    fn storage_bytes(&self, mut count: Storage<'_>) -> (usize, usize) {
        let mut px = if count.include(&self.rgba) { self.rgba.len() } else { 0 };
        if let Some(source) = &self.source {
            if (!matches!(count, Storage::Exclusive) || Arc::strong_count(source) == 1) && count.include(&source.bytes) {
                px += source.bytes.len();
            }
        }
        if let Some(u) = &self.unoriented {
            if (!matches!(count, Storage::Exclusive) || Arc::strong_count(u) == 1) && count.include(&u.rgba) {
                px += u.rgba.len();
            }
        }
        let anim = self.anim.as_ref().filter(|a| count.include(a)).map(|a| a.frames.iter().map(|f| f.rgba.len()).sum()).unwrap_or(0);
        (px, anim)
    }

    /// Oriented dimensions from a raster header, without materializing
    /// its pixel buffer. Not every supported decoder offers a header probe.
    pub fn encoded_size(bytes: &[u8]) -> Option<(u32, u32)> {
        let reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?;
        let (w, h) = reader.into_dimensions().ok()?;
        if w == 0 || h == 0 { return None; }
        Some(if matches!(exif_orientation(bytes, sniff(bytes)), Some(5..=8)) { (h, w) } else { (w, h) })
    }

    /// Decode PNG/APNG/JPEG/GIF/WebP/BMP/ICO/AVIF with default limits.
    /// Returns None on failure or for unsupported formats (e.g. SVG).
    pub fn decode(bytes: &[u8]) -> Option<Image> {
        Image::decode_with(bytes, &DecodeOptions::default())
    }

    pub fn decode_with(bytes: &[u8], opts: &DecodeOptions) -> Option<Image> {
        let fmt = sniff(bytes);
        let img = match fmt {
            Format::Svg => return None,
            Format::Avif => crate::avif::decode(bytes)?,
            Format::Gif | Format::Png | Format::WebP => match decode_animated(bytes, fmt, opts) {
                Some(Ok(img)) => img,
                Some(Err(())) if fmt == Format::Gif => gif_without_picture(bytes)?,
                Some(Err(())) => return None,
                None if fmt == Format::Gif => decode_still(bytes, opts).or_else(|| gif_without_picture(bytes))?,
                None => decode_still(bytes, opts)?,
            },
            _ => decode_still(bytes, opts)?,
        };
        if img.width == 0 || img.height == 0 {
            return None;
        }
        let img = img.limit_pixels(opts.max_pixels);
        // EXIF orientation (CSS Images 3 §5.3 `image-orientation: from-image`).
        match exif_orientation(bytes, fmt) {
            Some(o @ 2..=8) if img.anim.is_none() => Some(img.oriented(o)),
            _ => Some(img),
        }
    }

    /// The image turned by an EXIF orientation (2–8), keeping the stored
    /// pixels as [`Image::unoriented`].
    pub fn oriented(self, o: u8) -> Image {
        let (w, h) = (self.width as usize, self.height as usize);
        let swap = o >= 5;
        let (dw, dh) = if swap { (h, w) } else { (w, h) };
        let mut rgba = vec![0u8; dw * dh * 4];
        for y in 0..dh {
            for x in 0..dw {
                let (sx, sy) = match o {
                    2 => (w - 1 - x, y),
                    3 => (w - 1 - x, h - 1 - y),
                    4 => (x, h - 1 - y),
                    5 => (y, x),
                    6 => (y, h - 1 - x),
                    7 => (w - 1 - y, h - 1 - x),
                    8 => (w - 1 - y, x),
                    _ => (x, y),
                };
                let si = (sy * w + sx) * 4;
                let di = (y * dw + x) * 4;
                rgba[di..di + 4].copy_from_slice(&self.rgba[si..si + 4]);
            }
        }
        let (nw, nh) = if swap { (self.natural_height, self.natural_width) } else { (self.natural_width, self.natural_height) };
        let mut out = Image::new(dw as u32, dh as u32, rgba);
        out.natural_width = nw;
        out.natural_height = nh;
        out.unoriented = Some(Arc::new(self));
        out
    }

    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Image {
        Self::from_shared_rgba(width, height, Arc::new(rgba))
    }

    /// Keep a producer's immutable RGBA allocation for the lifetime of the image.
    pub fn from_shared_rgba(width: u32, height: u32, rgba: Arc<Vec<u8>>) -> Image {
        debug_assert_eq!(rgba.len(), (width * height * 4) as usize);
        Image { width, height, rgba, video_frame: false, frame_raster: false, natural_width: width, natural_height: height, anim: None, broken: false, no_ratio: false, vector: None, unoriented: None, source: None, access: None }
    }

    /// Marker image for a failed load (1×1 transparent, natural size 0).
    pub fn broken() -> Image {
        let mut i = Image::new(1, 1, vec![0; 4]);
        i.natural_width = 0;
        i.natural_height = 0;
        i.broken = true;
        i
    }

    /// Same pixels with a different intrinsic (CSS) size, e.g. a 2x
    /// rasterization of an SVG or a `srcset` candidate with density 2.
    pub fn with_natural_size(mut self, w: u32, h: u32) -> Image {
        self.natural_width = w.max(1);
        self.natural_height = h.max(1);
        self
    }

    /// Intrinsic size in CSS pixels.
    pub fn natural_size(&self) -> (f32, f32) {
        (self.natural_width as f32, self.natural_height as f32)
    }

    /// Whether a zero `width` or `height` attribute gives a vector image a
    /// natural dimension of zero.
    pub fn has_zero_size(&self) -> bool {
        self.vector.as_ref().is_some_and(|v| v.zero_size.0 || v.zero_size.1)
    }

    /// The natural ratio (width / height). A zero dimension gives none, so
    /// that of a vector image is then the one of its `viewBox`.
    pub fn natural_ratio(&self) -> Option<f32> {
        if self.has_zero_size() {
            return self.vector.as_ref().and_then(|v| v.ratio);
        }
        let (w, h) = self.natural_size();
        (!self.no_ratio && w > 0.0 && h > 0.0).then(|| w / h)
    }

    /// Natural width, height and aspect ratio, each optional (a vector
    /// image may lack any of them; a raster image has all three).
    pub fn natural_dimensions(&self) -> (Option<f32>, Option<f32>, Option<f32>) {
        if let Some(v) = &self.vector {
            return (v.width, v.height, v.ratio);
        }
        let (w, h) = self.natural_size();
        let ratio = if self.no_ratio || w <= 0.0 || h <= 0.0 { None } else { Some(w / h) };
        (Some(w), Some(h), ratio)
    }

    /// The pixels to draw at a concrete size `w`×`h` CSS px with `scale`
    /// pixels per px: a fresh rendering for vector images, else the image.
    pub fn for_size(self: &Arc<Self>, w: f32, h: f32, scale: f32) -> Arc<Image> {
        match &self.vector {
            Some(v) => v.at_size(w, h, scale).unwrap_or_else(|| self.clone()),
            None => self.clone(),
        }
    }

    /// Pixels of the frame currently shown.
    #[inline]
    pub fn pixels(&self) -> &[u8] {
        match &self.anim {
            Some(a) => {
                let f = a.frozen.load(Ordering::Relaxed);
                let i = if f != NO_FRAME { f } else { a.current.load(Ordering::Relaxed) };
                a.frames.get(i).map(|f| f.rgba.as_slice()).unwrap_or(&self.rgba)
            }
            None => &self.rgba,
        }
    }

    pub fn is_animated(&self) -> bool {
        self.anim.as_ref().map(|a| a.frames.len() > 1).unwrap_or(false)
    }

    pub fn current_frame(&self) -> usize {
        self.anim.as_ref().map(|a| a.current.load(Ordering::Relaxed)).unwrap_or(0)
    }

    /// Show frame `i` (no-op for still images).
    pub fn set_frame(&self, i: usize) {
        if let Some(a) = &self.anim {
            a.current.store(i.min(a.frames.len().saturating_sub(1)), Ordering::Relaxed);
        }
    }

    /// Whether [`Image::update_animation`] still has a frame to show after
    /// `now`: not for a still, nor for an animation that played to its end.
    pub fn animation_running(&self, now: Instant) -> bool {
        let Some(a) = self.anim.as_ref().filter(|a| a.frames.len() > 1) else { return false };
        if a.loop_count == 0 || a.current.load(Ordering::Relaxed) + 1 != a.frames.len() {
            return true;
        }
        let total: u64 = a.frames.iter().map(|f| f.delay_ms as u64).sum::<u64>().max(1);
        a.started.lock().unwrap().is_none_or(|s| (now.saturating_duration_since(s).as_millis() as u64) < total * a.loop_count as u64)
    }

    /// Advance an animation to the frame due at `now` (the clock starts the
    /// first time this is called). Returns (frame changed, time until the
    /// next frame change; None when the animation finished or is still).
    pub fn update_animation(&self, now: Instant) -> (bool, Option<Duration>) {
        let Some(a) = &self.anim else { return (false, None) };
        if a.frames.len() < 2 {
            return (false, None);
        }
        let start = {
            let mut s = a.started.lock().unwrap();
            *s.get_or_insert(now)
        };
        let elapsed = now.saturating_duration_since(start).as_millis() as u64;
        let total: u64 = a.frames.iter().map(|f| f.delay_ms as u64).sum::<u64>().max(1);
        let (idx, next) = if a.loop_count > 0 && elapsed >= total * a.loop_count as u64 {
            (a.frames.len() - 1, None)
        } else {
            let mut t = elapsed % total;
            let mut idx = 0;
            for (i, f) in a.frames.iter().enumerate() {
                idx = i;
                if t < f.delay_ms as u64 {
                    break;
                }
                t -= f.delay_ms as u64;
            }
            let remaining = (a.frames[idx].delay_ms as u64).saturating_sub(t).max(1);
            (idx, Some(Duration::from_millis(remaining)))
        };
        let old = a.current.swap(idx, Ordering::Relaxed);
        (old != idx, next)
    }

    /// Pixel at (x, y) of the current frame as [r, g, b, a]; out of bounds
    /// → transparent.
    #[inline]
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        if x >= self.width || y >= self.height {
            return [0, 0, 0, 0];
        }
        let p = self.pixels();
        let i = ((y * self.width + x) * 4) as usize;
        [p[i], p[i + 1], p[i + 2], p[i + 3]]
    }

    /// Bytes held by this image's pixel buffers.
    pub fn memory_bytes(&self) -> usize {
        self.rgba.len() + self.source.as_ref().map(|s| s.bytes.len()).unwrap_or(0) + self.anim.as_ref().map(|a| a.frames.iter().map(|f| f.rgba.len()).sum()).unwrap_or(0)
    }

    /// Downscale (box filter) so the pixel count stays under `max_pixels`;
    /// the natural size is preserved.
    pub fn limit_pixels(self, max_pixels: u64) -> Image {
        let px = self.width as u64 * self.height as u64;
        if px <= max_pixels || max_pixels == 0 {
            return self;
        }
        let s = (max_pixels as f64 / px as f64).sqrt();
        let nw = ((self.width as f64 * s).floor() as u32).max(1);
        let nh = ((self.height as f64 * s).floor() as u32).max(1);
        self.resized(nw, nh)
    }

    /// Note where the pixels came from (also the stored ones of a turned
    /// picture).
    pub fn with_access(mut self, access: Arc<ImageAccess>) -> Image {
        if let Some(stored) = self.unoriented.take() {
            self.unoriented = Some(Arc::new(Arc::unwrap_or_clone(stored).with_access(access.clone())));
        }
        self.access = Some(access);
        self
    }

    /// Keep the encoded bytes this still was decoded from (large raster
    /// images only), so display variants can be made and undone.
    pub fn with_source(mut self, bytes: &[u8]) -> Image {
        if self.anim.is_none() && self.vector.is_none() && !self.broken && !self.video_frame && self.width as u64 * self.height as u64 >= MIN_VARIANT_PIXELS {
            self.source = Some(Arc::new(ImageSource { bytes: Arc::from(bytes), full_width: self.width, full_height: self.height }));
        }
        self
    }

    /// Is this a reduced copy of a larger decode?
    pub fn is_variant(&self) -> bool {
        self.source.as_ref().is_some_and(|s| self.width < s.full_width)
    }

    /// Pixel size this image should have to be shown at `scale` device
    /// pixels per pixel of its current buffer (the largest use on the
    /// page), or `None` to keep it as it is. A smaller size is returned
    /// when the buffer is more than 1.5x what the display needs and the
    /// result has clearly fewer pixels (it has 1.25x the displayed size,
    /// rounded up to a [`size_bucket`]); a bigger one (up to the full decode) when it
    /// has fewer pixels than the display. The natural size is not
    /// involved.
    pub fn variant_plan(&self, scale: f32) -> Option<(u32, u32)> {
        let src = self.source.as_ref()?;
        if !(scale.is_finite() && scale > 0.0) || self.anim.is_some() || self.vector.is_some() || self.broken || self.video_frame {
            return None;
        }
        let (fw, fh) = (src.full_width, src.full_height);
        let want = ((self.width as f32 * scale * VARIANT_MARGIN).ceil() as u32).max(1);
        let target = size_bucket(want);
        let (tw, th) = (target.min(fw), ((fh as f64 * target.min(fw) as f64 / fw as f64).round() as u32).max(1));
        // A reduced copy must have clearly fewer pixels than the full one.
        let to_full = tw as u64 * th as u64 * 10 >= fw as u64 * fh as u64 * 6;
        let (tw, th) = if to_full { (fw, fh) } else { (tw, th) };
        if scale > 1.02 {
            // Fewer pixels than displayed: grow, if there is more to decode.
            return (self.width < fw && tw > self.width).then_some((tw, th));
        }
        // Shrink only when the buffer is more than 1.5x what the display
        // needs (margin included).
        (!to_full && self.width as f32 * 2.0 > want as f32 * 3.0 && (tw as u64) < self.width as u64).then_some((tw, th))
    }

    /// This image at `tw`×`th` pixels (natural size kept): reduced from the
    /// current pixels, or, when more pixels are wanted, decoded again from
    /// the kept bytes. `None` when decoding again fails.
    pub fn make_variant(&self, tw: u32, th: u32) -> Option<Image> {
        if (tw as u64) * (th as u64) < self.width as u64 * self.height as u64 {
            return Some(self.resized(tw, th));
        }
        let full = self.decode_again()?;
        Some(if (tw, th) == (full.width, full.height) { full } else { full.resized(tw, th) })
    }

    /// Decode the kept bytes again at full size (natural size kept).
    pub fn decode_again(&self) -> Option<Image> {
        let mut full = self.source.as_ref()?.decode(self.natural_width, self.natural_height)?;
        full.access = self.access.clone();
        Some(full)
    }

    /// Box-filtered copy at `nw`×`nh` pixels (natural size preserved).
    pub fn resized(&self, nw: u32, nh: u32) -> Image {
        let rgba = resize_rgba(&self.rgba, self.width, self.height, nw, nh);
        let anim = self.anim.as_ref().map(|a| {
            Arc::new(Animation::new(
                a.frames.iter().map(|f| AnimFrame { rgba: resize_rgba(&f.rgba, self.width, self.height, nw, nh), delay_ms: f.delay_ms }).collect(),
                a.loop_count,
            ))
        });
        Image { width: nw, height: nh, rgba: Arc::new(rgba), video_frame: self.video_frame, frame_raster: self.frame_raster, natural_width: self.natural_width, natural_height: self.natural_height, anim, broken: self.broken, no_ratio: self.no_ratio, vector: self.vector.clone(), unoriented: self.unoriented.as_ref().map(|u| {
            let swapped = u.width == self.height && u.height == self.width && self.width != self.height;
            Arc::new(if swapped { u.resized(nh, nw) } else { u.resized(nw, nh) })
        }), source: self.source.clone(), access: self.access.clone() }
    }

    /// Encode the current frame as PNG.
    pub fn to_png(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let _ = image::write_buffer_with_format(
            &mut std::io::Cursor::new(&mut out),
            self.pixels(),
            self.width,
            self.height,
            image::ExtendedColorType::Rgba8,
            image::ImageFormat::Png,
        );
        out
    }
}

/// Encode straight RGBA pixels as `image/png` (default) or `image/jpeg`
/// (quality 0..=1), for `canvas.toDataURL` / `toBlob`. `None` when the
/// buffer does not match the size.
pub fn encode(width: u32, height: u32, rgba: &[u8], mime: &str, quality: f32) -> Option<Vec<u8>> {
    if width == 0 || height == 0 || rgba.len() != (width as usize) * (height as usize) * 4 {
        return None;
    }
    let mut out = Vec::new();
    if mime.eq_ignore_ascii_case("image/jpeg") {
        // JPEG has no alpha: composite onto black like browsers do.
        let rgb: Vec<u8> = rgba.chunks_exact(4).flat_map(|p| {
            let a = p[3] as u16;
            [(p[0] as u16 * a / 255) as u8, (p[1] as u16 * a / 255) as u8, (p[2] as u16 * a / 255) as u8]
        }).collect();
        let q = (quality.clamp(0.0, 1.0) * 100.0).round().max(1.0) as u8;
        let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, q);
        enc.encode(&rgb, width, height, image::ExtendedColorType::Rgb8).ok()?;
        return Some(out);
    }
    image::write_buffer_with_format(&mut std::io::Cursor::new(&mut out), rgba, width, height, image::ExtendedColorType::Rgba8, image::ImageFormat::Png).ok()?;
    Some(out)
}

impl Animation {
    pub fn new(frames: Vec<AnimFrame>, loop_count: u32) -> Animation {
        Animation { frames, loop_count, current: AtomicUsize::new(0), frozen: AtomicUsize::new(NO_FRAME), freezers: AtomicUsize::new(0), started: Mutex::new(None) }
    }
}

/// Box-filter resample of a straight-alpha RGBA buffer (premultiplied
/// while averaging so transparent pixels don't bleed).
fn resize_rgba(src: &[u8], w: u32, h: u32, nw: u32, nh: u32) -> Vec<u8> {
    let mut out = vec![0u8; (nw * nh * 4) as usize];
    let sx = w as f32 / nw as f32;
    let sy = h as f32 / nh as f32;
    for y in 0..nh {
        let y0 = (y as f32 * sy) as u32;
        let y1 = (((y + 1) as f32 * sy).ceil() as u32).min(h).max(y0 + 1);
        for x in 0..nw {
            let x0 = (x as f32 * sx) as u32;
            let x1 = (((x + 1) as f32 * sx).ceil() as u32).min(w).max(x0 + 1);
            let (mut r, mut g, mut b, mut a, mut n) = (0u64, 0u64, 0u64, 0u64, 0u64);
            for yy in y0..y1 {
                let row = (yy * w) as usize * 4;
                for xx in x0..x1 {
                    let i = row + xx as usize * 4;
                    let pa = src[i + 3] as u64;
                    r += src[i] as u64 * pa;
                    g += src[i + 1] as u64 * pa;
                    b += src[i + 2] as u64 * pa;
                    a += pa;
                    n += 1;
                }
            }
            let o = ((y * nw + x) * 4) as usize;
            if a > 0 {
                out[o] = (r / a) as u8;
                out[o + 1] = (g / a) as u8;
                out[o + 2] = (b / a) as u8;
                out[o + 3] = (a / n.max(1)) as u8;
            }
        }
    }
    out
}

fn decode_still(bytes: &[u8], opts: &DecodeOptions) -> Option<Image> {
    use image::ImageDecoder;
    let reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut decoder = reader.into_decoder().ok()?;
    let icc = if opts.color_manage { decoder.icc_profile().ok().flatten() } else { None };
    let dynimg = image::DynamicImage::from_decoder(decoder).ok()?;
    let rgba = dynimg.to_rgba8();
    let (width, height) = rgba.dimensions();
    let mut rgba = rgba.into_raw();
    if let Some(icc) = icc {
        apply_icc(&icc, &mut rgba);
    }
    Some(Image::new(width, height, rgba))
}

/// Convert RGBA pixels tagged with an RGB ICC profile to sRGB in place.
fn apply_icc(icc: &[u8], rgba: &mut [u8]) {
    let Ok(profile) = moxcms::ColorProfile::new_from_slice(icc) else { return };
    if profile.color_space != moxcms::DataColorSpace::Rgb {
        return;
    }
    let srgb = moxcms::ColorProfile::new_srgb();
    let Ok(t) = profile.create_transform_8bit(moxcms::Layout::Rgba, &srgb, moxcms::Layout::Rgba, moxcms::TransformOptions::default()) else { return };
    let mut out = vec![0u8; rgba.len()];
    if t.transform(rgba, &mut out).is_ok() {
        rgba.copy_from_slice(&out);
    }
}

/// A GIF whose size is known but none of whose frames can be read is a
/// transparent picture, as in other browsers. Pages hold a place with such
/// 1x1 files, cut short to save bytes.
fn gif_without_picture(bytes: &[u8]) -> Option<Image> {
    let side = |at: usize| Some(u32::from(u16::from_le_bytes([*bytes.get(at)?, *bytes.get(at + 1)?])));
    let (w, h) = (side(6)?, side(8)?);
    // (With its flags, background and aspect: the whole screen descriptor.)
    (bytes.len() >= 13 && w > 0 && h > 0 && w * h <= 1 << 20).then(|| Image::new(w, h, vec![0; (w * h * 4) as usize]))
}

/// Decode all frames of an animated GIF/APNG/WebP. `None` = not animated
/// (decode as a still image), `Some(Err)` = broken.
fn decode_animated(bytes: &[u8], fmt: Format, opts: &DecodeOptions) -> Option<Result<Image, ()>> {
    use image::AnimationDecoder;
    let cur = std::io::Cursor::new(bytes);
    let (frames, loops) = match fmt {
        Format::Gif => {
            let d = image::codecs::gif::GifDecoder::new(cur).ok()?;
            let loops = d.loop_count();
            (d.into_frames(), loops)
        }
        Format::Png => {
            let d = image::codecs::png::PngDecoder::new(cur).ok()?;
            if !d.is_apng().ok()? {
                return None;
            }
            let d = d.apng().ok()?;
            let loops = d.loop_count();
            (d.into_frames(), loops)
        }
        Format::WebP => {
            let d = image::codecs::webp::WebPDecoder::new(cur).ok()?;
            if !d.has_animation() {
                return None;
            }
            let loops = d.loop_count();
            (d.into_frames(), loops)
        }
        _ => return None,
    };
    let loop_count = match loops {
        image::metadata::LoopCount::Infinite => 0,
        image::metadata::LoopCount::Finite(n) => n.get(),
    };
    let mut out: Vec<AnimFrame> = Vec::new();
    let mut size = (0u32, 0u32);
    let mut bytes_used = 0usize;
    for f in frames {
        let Ok(f) = f else { break };
        let (num, den) = f.delay().numer_denom_ms();
        let mut delay = if den == 0 { 100 } else { num / den };
        // Browsers clamp very short GIF delays (0/10 ms) to 100 ms.
        if delay <= 10 {
            delay = 100;
        }
        let buf = f.into_buffer();
        if out.is_empty() {
            size = buf.dimensions();
        } else if buf.dimensions() != size {
            continue;
        }
        bytes_used += buf.len();
        if bytes_used > opts.max_animation_bytes && !out.is_empty() {
            break;
        }
        out.push(AnimFrame { rgba: buf.into_raw(), delay_ms: delay });
        if out.len() >= 2000 {
            break;
        }
    }
    if out.is_empty() {
        return Some(Err(()));
    }
    let (w, h) = size;
    if w == 0 || h == 0 {
        return Some(Err(()));
    }
    if out.len() == 1 {
        let f = out.pop().unwrap();
        return Some(Ok(Image::new(w, h, f.rgba)));
    }
    let first = out[0].rgba.clone();
    let mut img = Image::new(w, h, first);
    img.anim = Some(Arc::new(Animation::new(out, loop_count)));
    Some(Ok(img))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checker_png(w: u32, h: u32) -> Vec<u8> {
        let mut buf = image::RgbaImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let v = if (x + y) % 2 == 0 { 255 } else { 0 };
                buf.put_pixel(x, y, image::Rgba([v, v, v, 255]));
            }
        }
        let mut bytes = Vec::new();
        buf.write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png).unwrap();
        bytes
    }

    #[test]
    fn size_buckets_are_powers_of_root_two() {
        let b: Vec<u32> = (1..=12).map(size_bucket).collect();
        assert_eq!(b, vec![1, 2, 3, 4, 6, 6, 8, 8, 11, 11, 11, 16]);
        assert_eq!(size_bucket(1000), 1024);
        assert_eq!(size_bucket(1025), 1448);
        // Small layout changes stay in a bucket.
        assert_eq!(size_bucket(1100), size_bucket(1400));
    }

    #[test]
    fn display_variant_keeps_the_natural_size_and_the_bytes() {
        let bytes = checker_png(1024, 768);
        let img = Image::decode(&bytes).unwrap().with_source(&bytes);
        assert!(img.source.is_some());
        assert!(!img.is_variant());
        // Shown 300 device px wide, from a 1024 px buffer.
        let scale = 300.0 / 1024.0;
        let (w, h) = img.variant_plan(scale).expect("reduced");
        assert_eq!(w, size_bucket((1024.0_f32 * scale * 1.25).ceil() as u32));
        assert_eq!(w, 512);
        assert!(w as f32 >= 300.0 * 1.25 && (w as f32) < 1024.0 / 1.4, "{w}");
        assert_eq!(h, (768.0 * w as f64 / 1024.0).round() as u32);
        let v = img.make_variant(w, h).unwrap();
        assert_eq!((v.width, v.height), (w, h));
        assert_eq!((v.natural_width, v.natural_height), (1024, 768));
        assert!(v.is_variant());
        assert!(v.memory_bytes() < img.memory_bytes() / 2);
        // Stable: asking again for the same display changes nothing.
        assert_eq!(v.variant_plan(300.0 / w as f32), None);
        // A little bigger use stays inside the margin.
        assert_eq!(v.variant_plan(320.0 / w as f32), None);
    }

    #[test]
    fn display_variant_grows_again_when_a_bigger_use_appears() {
        let bytes = checker_png(1024, 768);
        let img = Image::decode(&bytes).unwrap().with_source(&bytes);
        let (w, h) = img.variant_plan(0.3).unwrap();
        let v = img.make_variant(w, h).unwrap();
        // Shown at the full width now (zoom): twice the variant's pixels.
        let scale = 1024.0 / v.width as f32;
        let (gw, gh) = v.variant_plan(scale).expect("grows");
        assert!(gw > v.width);
        let g = v.make_variant(gw, gh).unwrap();
        assert!(g.width >= v.width);
        assert_eq!((g.natural_width, g.natural_height), (1024, 768));
        // Back at the real pixels: decoded again, not scaled up from the variant.
        let full = v.make_variant(1024, 768).unwrap();
        assert_eq!((full.width, full.height), (1024, 768));
        assert_eq!(full.pixel(0, 0), [255, 255, 255, 255]);
        assert_eq!(full.pixel(1, 0), [0, 0, 0, 255]);
        assert_eq!(v.decode_again().unwrap().pixel(1, 0), [0, 0, 0, 255]);
        // The reduced pixels are averaged.
        let mid = v.pixel(v.width / 2, v.height / 2);
        assert!(mid[0] > 20 && mid[0] < 235, "{mid:?}");
    }

    #[test]
    fn small_animated_and_unkept_images_get_no_variant() {
        let bytes = checker_png(100, 100);
        let small = Image::decode(&bytes).unwrap().with_source(&bytes);
        assert!(small.source.is_none());
        assert_eq!(small.variant_plan(0.1), None);
        let big = Image::decode(&checker_png(800, 800)).unwrap();
        assert_eq!(big.variant_plan(0.1), None, "no kept bytes: nothing could undo it");
        let bytes = checker_png(800, 800);
        let mut animated = Image::decode(&bytes).unwrap().with_source(&bytes);
        animated.anim = Some(Arc::new(Animation::new(vec![AnimFrame { rgba: animated.rgba.as_ref().clone(), delay_ms: 10 }], 0)));
        assert_eq!(animated.variant_plan(0.1), None);
    }

    #[test]
    fn raster_size_probe_agrees_with_oriented_decode() {
        assert_eq!(Image::encoded_size(&checker_png(7, 4)), Some((7, 4)));
        assert_eq!(Image::encoded_size(b"not an image"), None);
        let mut jpeg = Vec::new();
        image::RgbImage::new(4, 2).write_to(&mut std::io::Cursor::new(&mut jpeg), image::ImageFormat::Jpeg).unwrap();
        assert_eq!(Image::encoded_size(&jpeg), Some((4, 2)));
        // A little-endian EXIF IFD with a single orientation tag (6).
        let app1 = [0xff, 0xe1, 0, 34, b'E', b'x', b'i', b'f', 0, 0,
            b'I', b'I', 42, 0, 8, 0, 0, 0, 1, 0, 0x12, 1, 3, 0,
            1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0];
        jpeg.splice(2..2, app1);
        assert_eq!(Image::encoded_size(&jpeg), Some((2, 4)));
        assert_eq!(Image::decode(&jpeg).unwrap().natural_size(), (2.0, 4.0));
    }

    #[test]
    fn decode_png() {
        let mut buf = image::RgbaImage::new(3, 2);
        buf.put_pixel(0, 0, image::Rgba([255, 0, 0, 255]));
        buf.put_pixel(2, 1, image::Rgba([0, 0, 255, 128]));
        let mut bytes = Vec::new();
        buf.write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png).unwrap();
        let img = Image::decode(&bytes).unwrap();
        assert_eq!((img.width, img.height), (3, 2));
        assert_eq!(img.pixel(0, 0), [255, 0, 0, 255]);
        assert_eq!(img.pixel(2, 1), [0, 0, 255, 128]);
        assert_eq!(img.pixel(5, 5), [0, 0, 0, 0]);
        assert!(Image::decode(b"not an image").is_none());
        assert!(Image::decode(b"<svg xmlns='http://www.w3.org/2000/svg'/>").is_none());
    }

    #[test]
    fn decode_16bit_png() {
        let mut buf: image::ImageBuffer<image::Rgba<u16>, Vec<u16>> = image::ImageBuffer::new(2, 1);
        buf.put_pixel(0, 0, image::Rgba([65535, 0, 0, 65535]));
        buf.put_pixel(1, 0, image::Rgba([0, 32768, 0, 65535]));
        let mut bytes = Vec::new();
        buf.write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png).unwrap();
        let img = Image::decode(&bytes).unwrap();
        assert_eq!(img.pixel(0, 0), [255, 0, 0, 255]);
        assert_eq!(img.pixel(1, 0)[1], 128);
    }

    #[test]
    fn discard_range_excludes_partial_pages() {
        for page in [4096, 16384, 65536] {
            let mut storage = vec![0x31; 6 * page];
            let aligned = storage.as_ptr().align_offset(page);
            for offset in [0, 1, page / 2, page - 1] {
                for len in [0, 1, page - 1, page, page + 1, 3 * page + 17] {
                    let bytes = &mut storage[aligned + offset..][..len];
                    let first = if offset == 0 { 0 } else { page - offset };
                    let covered = len.saturating_sub(first) / page * page;
                    let pages = whole_pages(bytes, page);
                    assert_eq!(pages.len(), covered);
                    if !pages.is_empty() {
                        assert_eq!(pages.as_ptr().align_offset(page), 0);
                        assert_eq!(pages.as_ptr(), bytes[first..].as_ptr());
                    }
                }
            }
        }
        let mut bytes = vec![0; 65536];
        assert!(whole_pages(&mut bytes, 0).is_empty());
        assert!(whole_pages(&mut bytes, 4095).is_empty());
    }

    #[test]
    fn discarding_an_image_cannot_change_a_surviving_view() {
        let image = Arc::new(Image::new(512, 512, vec![0x4e; 512 * 512 * 4]));
        Arc::clone(&image).discard_on_trim();
        assert!(image.rgba.iter().all(|&b| b == 0x4e));
        let other = Arc::new((*image).clone());
        let weak = Arc::downgrade(&other);
        image.discard_on_trim();
        assert!(other.rgba.iter().all(|&b| b == 0x4e));
        other.discard_on_trim();
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn image_views_count_shared_pixels_orientation_and_animation_once() {
        let mut img = Image::new(2, 1, vec![4; 8]);
        img.unoriented = Some(Arc::new(Image::new(1, 2, vec![3; 8])));
        img.anim = Some(Arc::new(Animation::new(vec![AnimFrame { rgba: vec![7; 8], delay_ms: 10 }], 0)));
        assert_eq!(img.unshared_bytes(), 24);
        let mut view = img.clone().with_natural_size(1, 1);
        assert_eq!(img.unshared_bytes(), 0);
        let mut seen = std::collections::HashSet::new();
        assert_eq!(img.heap_bytes_once(&mut seen), (16, 8));
        assert_eq!(view.heap_bytes_once(&mut seen), (0, 0));
        Arc::make_mut(&mut view.rgba)[0] = 9;
        assert_eq!(img.rgba[0], 4);
        assert_eq!(img.unshared_bytes(), 8);
        assert_eq!(view.heap_bytes_once(&mut seen), (8, 0));
        drop(view);
        assert_eq!(img.unshared_bytes(), 24);
    }

    #[test]
    fn downscale_keeps_natural_size() {
        let mut buf = image::RgbaImage::new(400, 200);
        for p in buf.pixels_mut() {
            *p = image::Rgba([10, 20, 30, 255]);
        }
        let mut bytes = Vec::new();
        buf.write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png).unwrap();
        let img = Image::decode_with(&bytes, &DecodeOptions { max_pixels: 100 * 50, ..Default::default() }).unwrap();
        assert_eq!((img.width, img.height), (100, 50));
        assert_eq!(img.natural_size(), (400.0, 200.0));
        assert_eq!(img.pixel(50, 25), [10, 20, 30, 255]);
    }

    pub(crate) fn gif_bytes() -> Vec<u8> {
        use image::codecs::gif::{GifEncoder, Repeat};
        let mut bytes = Vec::new();
        {
            let mut enc = GifEncoder::new(&mut bytes);
            enc.set_repeat(Repeat::Infinite).unwrap();
            for (c, ms) in [([255u8, 0, 0, 255], 100u32), ([0, 0, 255, 255], 200)] {
                let mut b = image::RgbaImage::new(4, 4);
                for p in b.pixels_mut() {
                    *p = image::Rgba(c);
                }
                let frame = image::Frame::from_parts(b, 0, 0, image::Delay::from_numer_denom_ms(ms, 1));
                enc.encode_frame(frame).unwrap();
            }
        }
        bytes
    }

    #[test]
    fn a_gif_cut_short_after_its_size_is_a_transparent_picture() {
        let head = |rest: &[u8]| [&b"GIF89a\x01\0\x01\0\0\0\0"[..], rest].concat();
        for rest in [&b","[..], b"", b";", b",\0\0\0\0\x01\0\x01\0\0\x02\0;"] {
            let img = Image::decode(&head(rest)).unwrap_or_else(|| panic!("{rest:?}"));
            assert_eq!((img.width, img.height, img.pixel(0, 0)), (1, 1, [0, 0, 0, 0]), "{rest:?}");
        }
        assert!(Image::decode(b"GIF89a\0\0\x01\0\0\0\0,").is_none(), "no size");
        assert!(Image::decode(b"GIF89a\x01\0").is_none());
    }

    #[test]
    fn partial_image_transfers_never_return_a_partial_pixel_buffer() {
        let image = image::RgbaImage::from_pixel(7, 5, image::Rgba([1, 20, 200, 255]));
        let mut png = Vec::new();
        image.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        for (bytes, width, height) in [(png, 7, 5), (gif_bytes(), 4, 4)] {
            // A transfer can end after the first complete frame of a GIF.
            // Any usable output must still own all of its declared pixels.
            assert!(Image::decode(&bytes).is_some());
            for end in 0..=bytes.len() {
                if let Some(decoded) = Image::decode(&bytes[..end]) {
                    assert_eq!((decoded.width, decoded.height), (width, height));
                    assert_eq!(decoded.rgba.len(), (width * height * 4) as usize);
                }
            }
        }
    }

    #[test]
    fn animated_gif_frames_advance() {
        let img = Image::decode(&gif_bytes()).unwrap();
        assert!(img.is_animated());
        assert_eq!(img.anim.as_ref().unwrap().frames.len(), 2);
        let t0 = Instant::now();
        let (_, next) = img.update_animation(t0);
        assert_eq!(img.current_frame(), 0);
        assert!(img.pixel(0, 0)[0] > 200);
        assert!(next.unwrap() <= Duration::from_millis(100));
        let (changed, _) = img.update_animation(t0 + Duration::from_millis(150));
        assert!(changed);
        assert_eq!(img.current_frame(), 1);
        assert!(img.pixel(0, 0)[2] > 200);
        // Loops forever: 300 ms per cycle.
        img.update_animation(t0 + Duration::from_millis(320));
        assert_eq!(img.current_frame(), 0);
    }

    #[test]
    fn a_frame_snapshot_holds_the_frame_while_the_animation_advances() {
        let img = Arc::new(Image::decode(&gif_bytes()).unwrap());
        let t0 = Instant::now();
        img.update_animation(t0);
        let snap = FrameSnapshot::capture([img.clone()]);
        let nested = FrameSnapshot::capture([img.clone()]);
        assert_eq!(snap.len(), 1);
        img.update_animation(t0 + Duration::from_millis(150));
        assert_eq!(img.current_frame(), 1);
        assert!(img.pixel(0, 0)[0] > 200, "the snapshot's frame is still shown");
        drop(snap);
        assert!(img.pixel(0, 0)[0] > 200, "an inner snapshot still holds it");
        drop(nested);
        assert!(img.pixel(0, 0)[2] > 200, "the current frame is shown again");
    }

    #[test]
    fn decode_avif() {
        let img = Image::decode(include_bytes!("../fixtures/white_1x1.avif")).expect("avif");
        assert_eq!((img.width, img.height), (1, 1));
        let p = img.pixel(0, 0);
        assert!(p[0] > 245 && p[1] > 245 && p[2] > 245 && p[3] == 255, "{p:?}");
        // Still image with an auxiliary alpha plane.
        let img = Image::decode(include_bytes!("../fixtures/alpha.avif")).expect("avif alpha");
        assert!(img.width > 0 && img.height > 0);
        assert!(img.rgba.chunks(4).any(|p| p[3] < 255), "alpha plane applied");
    }

    #[test]
    fn decode_ico_and_jpeg() {
        let mut buf = image::RgbaImage::new(16, 16);
        for p in buf.pixels_mut() {
            *p = image::Rgba([0, 200, 0, 255]);
        }
        let mut ico = Vec::new();
        buf.write_to(&mut std::io::Cursor::new(&mut ico), image::ImageFormat::Ico).unwrap();
        assert_eq!(sniff(&ico), Format::Ico);
        let img = Image::decode(&ico).unwrap();
        assert_eq!((img.width, img.height), (16, 16));
        assert_eq!(img.pixel(3, 3)[1], 200);
        let rgb = image::DynamicImage::ImageRgba8(buf).to_rgb8();
        let mut jpg = Vec::new();
        rgb.write_to(&mut std::io::Cursor::new(&mut jpg), image::ImageFormat::Jpeg).unwrap();
        let img = Image::decode(&jpg).unwrap();
        assert!(img.pixel(8, 8)[1] > 180 && img.pixel(8, 8)[0] < 40);
    }

    #[test]
    fn sniffing() {
        assert_eq!(sniff(&gif_bytes()), Format::Gif);
        assert_eq!(sniff(b"\0\0\0\x1cftypavif\0\0\0\0"), Format::Avif);
        assert_eq!(sniff(b"<?xml version='1.0'?><svg>"), Format::Svg);
        assert!(supports_mime("image/avif"));
        assert!(supports_mime("image/webp"));
        assert!(!supports_mime("image/jxl"));
    }
}

/// The EXIF orientation tag (1–8) of a JPEG (APP1), PNG (`eXIf`) or WebP
/// (`EXIF` chunk) file.
pub fn exif_orientation(bytes: &[u8], fmt: Format) -> Option<u8> {
    let tiff: &[u8] = match fmt {
        Format::Jpeg => {
            let mut i = 2;
            let mut found = None;
            while i + 4 <= bytes.len() {
                if bytes[i] != 0xFF {
                    break;
                }
                let marker = bytes[i + 1];
                if marker == 0xDA || marker == 0xD9 {
                    break;
                }
                let len = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
                let data = bytes.get(i + 4..i + 2 + len)?;
                if marker == 0xE1 && data.starts_with(b"Exif\0\0") {
                    found = Some(&data[6..]);
                    break;
                }
                i += 2 + len;
            }
            found?
        }
        Format::Png => {
            let mut i = 8;
            let mut found = None;
            while i + 8 <= bytes.len() {
                let len = u32::from_be_bytes(bytes[i..i + 4].try_into().ok()?) as usize;
                let kind = &bytes[i + 4..i + 8];
                if kind == b"IDAT" || kind == b"IEND" {
                    break;
                }
                if kind == b"eXIf" {
                    found = bytes.get(i + 8..i + 8 + len);
                    break;
                }
                i += 12 + len;
            }
            found?
        }
        Format::WebP => {
            let mut i = 12;
            let mut found = None;
            while i + 8 <= bytes.len() {
                let len = u32::from_le_bytes(bytes[i + 4..i + 8].try_into().ok()?) as usize;
                if &bytes[i..i + 4] == b"EXIF" {
                    let d = bytes.get(i + 8..i + 8 + len)?;
                    found = Some(d.strip_prefix(b"Exif\0\0").unwrap_or(d));
                    break;
                }
                i += 8 + len + (len & 1);
            }
            found?
        }
        _ => return None,
    };
    let le = match tiff.get(0..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let u16_at = |o: usize| -> Option<u16> {
        let b: [u8; 2] = tiff.get(o..o + 2)?.try_into().ok()?;
        Some(if le { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) })
    };
    let u32_at = |o: usize| -> Option<u32> {
        let b: [u8; 4] = tiff.get(o..o + 4)?.try_into().ok()?;
        Some(if le { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) })
    };
    let ifd = u32_at(4)? as usize;
    let count = u16_at(ifd)? as usize;
    for k in 0..count.min(512) {
        let e = ifd + 2 + k * 12;
        if u16_at(e)? == 0x0112 {
            let v = u16_at(e + 8)?;
            return (1..=8).contains(&v).then_some(v as u8);
        }
    }
    None
}

/// Holds the frame of every animated image in a set at the one it showed
/// when the snapshot was taken, until dropped: all regions or tiles of one
/// paint (possibly rastered on several threads) read the same frame of an
/// image, however the animation clock advances meanwhile. `update_animation`
/// still moves the current frame; the next snapshot sees it. Snapshots of
/// the same image nest (the first one fixes the frame, the last one to drop
/// releases it).
/// Serializes freezing and thawing (once per paint, never in a pixel loop).
static FREEZE: Mutex<()> = Mutex::new(());

pub struct FrameSnapshot {
    held: Vec<Arc<Image>>,
}

impl FrameSnapshot {
    pub fn capture(images: impl IntoIterator<Item = Arc<Image>>) -> FrameSnapshot {
        let _g = FREEZE.lock().unwrap_or_else(|e| e.into_inner());
        let mut held = Vec::new();
        for img in images {
            if let Some(a) = img.anim.as_ref().filter(|a| a.frames.len() > 1) {
                if a.freezers.fetch_add(1, Ordering::AcqRel) == 0 {
                    a.frozen.store(a.current.load(Ordering::Relaxed), Ordering::Release);
                }
                held.push(img);
            }
        }
        FrameSnapshot { held }
    }

    pub fn len(&self) -> usize {
        self.held.len()
    }

    pub fn is_empty(&self) -> bool {
        self.held.is_empty()
    }
}

impl Drop for FrameSnapshot {
    fn drop(&mut self) {
        let _g = FREEZE.lock().unwrap_or_else(|e| e.into_inner());
        for img in &self.held {
            if let Some(a) = &img.anim {
                if a.freezers.fetch_sub(1, Ordering::AcqRel) == 1 {
                    a.frozen.store(NO_FRAME, Ordering::Release);
                }
            }
        }
    }
}

#[cfg(test)]
mod vector_viewport_tests {
    use super::*;

    /// Record the requested raster size. Never allocate a large image even
    /// if a regression requests the entire unzoomed viewport.
    struct Probe(Arc<Mutex<Vec<(u32, u32)>>>);

    impl VectorRender for Probe {
        fn render(&self, w: f32, h: f32, scale: f32) -> Option<Image> {
            self.0.lock().unwrap().push(((w * scale).round() as u32, (h * scale).round() as u32));
            Some(Image::new(1, 1, vec![0; 4]))
        }
    }

    #[test]
    fn large_vector_viewports_keep_the_requested_pixel_budget() {
        let sizes = Arc::new(Mutex::new(Vec::new()));
        let v = Vector::new(None, None, None, Box::new(Probe(sizes.clone())));
        let big = 10_000_000.0;
        assert!(v.at_size(big, big / 2.0, 0.00001).is_some());
        assert!(v.at_size(big / 2.0, big, 2.0).is_some());
        assert_eq!(&*sizes.lock().unwrap(), &[(100, 50), (2048, 4096)]);
    }

    #[test]
    fn extreme_vector_scales_do_not_alias_in_the_rendering_cache() {
        let sizes = Arc::new(Mutex::new(Vec::new()));
        let v = Vector::new(None, None, None, Box::new(Probe(sizes.clone())));
        let big = 10_000_000.0;
        let small = v.at_size(big, big, 0.00001).unwrap();
        let other = v.at_size(big, big, 0.00002).unwrap();
        assert!(!Arc::ptr_eq(&small, &other));
        assert!(Arc::ptr_eq(&small, &v.at_size(big, big, 0.00001).unwrap()));
        let a = v.at_size(0.001, 0.001, 10_000.0).unwrap();
        let b = v.at_size(0.002, 0.001, 10_000.0).unwrap();
        assert!(!Arc::ptr_eq(&a, &b));
        assert_eq!(&*sizes.lock().unwrap(), &[(100, 100), (200, 200), (10, 10), (20, 10)]);
    }

    #[test]
    fn small_layout_fluctuations_only_share_equal_pixel_sizes() {
        let sizes = Arc::new(Mutex::new(Vec::new()));
        let v = Vector::new(None, None, None, Box::new(Probe(sizes.clone())));
        let a = v.at_size(2000.0, 1000.0, 1.0).unwrap();
        let same = v.at_size(2000.001, 1000.001, 1.0).unwrap();
        let other = v.at_size(2000.0, 1000.0, 1.005).unwrap();
        assert!(Arc::ptr_eq(&a, &same));
        assert!(!Arc::ptr_eq(&a, &other));
        assert_eq!(&*sizes.lock().unwrap(), &[(2000, 1000), (2010, 1005)]);
    }
}
