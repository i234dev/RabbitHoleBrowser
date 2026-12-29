//! Presenting a page: rasters that only painting reads are made when a
//! frame is shown, not while scripts run.
//!
//! * Child frames changed by scripts are marked unpainted and rasterized
//!   by [`Engine::present`] (see `frames.rs`).
//! * Canvas 2D drawing is taken from the script host's surface (where it
//!   is recorded and done on demand) when the page is presented.
//! * Inline `<svg>` roots get a placeholder image of their raster's size
//!   while styles are flushed (layout only needs its dimensions); the
//!   pixels are drawn from the tree captured then, so they are the same
//!   as rasterizing right away.
//!
//! Painting paths that only borrow the page ([`Engine::render`]) paint a
//! copy of the display list with the pending rasters made on the fly.

use crate::{Engine, Page};
use rabbithole_dom::NodeId;
use rabbithole_gfx::{Image, Rect};
use rabbithole_layout::{DisplayItem, LayoutBox};
use std::borrow::Cow;
use std::sync::Arc;

/// An inline `<svg>` root whose raster waits for the page to be presented.
pub(crate) struct PendingSvg {
    pub node: NodeId,
    /// What `page.images` holds for the node meanwhile: transparent pixels
    /// of the raster's size.
    pub placeholder: Arc<Image>,
    /// (`None`: built from the document when rasterized.)
    pub tree: Option<Arc<rabbithole_svg::SvgTree>>,
    pub kind: SvgRaster,
}

/// A rasterized inline `<svg>` root.
pub(crate) struct InlineSvg {
    /// The tree its raster shows (`None`: its content changed since; the
    /// raster is redone when the page is presented).
    pub tree: Option<Arc<rabbithole_svg::SvgTree>>,
    pub kind: SvgRaster,
    /// [`rabbithole_svg::SvgTree::outside_uses`] of the last tree.
    pub uses: Box<[String]>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum SvgRaster {
    /// [`rabbithole_svg::SvgTree::rasterize`] at this pixel size.
    Fixed(u32, u32),
    /// Layout width, height and effective CSS zoom. The SVG viewport
    /// uses the corresponding dimensions before zoom.
    Viewport(f32, f32, f32),
}

impl SvgRaster {
    pub(crate) fn for_viewport(w: f32, h: f32, zoom: f32) -> Self {
        Self::Viewport(w, h, Self::checked_zoom(w, h, zoom))
    }

    fn checked_zoom(w: f32, h: f32, zoom: f32) -> f32 {
        if zoom == 1.0 { return zoom; }
        let positive = |v: f32| v > 0.0 && v.is_finite();
        if positive(w / zoom) && positive(h / zoom) { zoom } else { 1.0 }
    }

    /// Zoom can change the viewport even when layout keeps the same box.
    pub(crate) fn resized(self, content: Rect, zoom: f32) -> Option<Self> {
        let Self::Viewport(w, h, old_zoom) = self else { return None };
        let (cw, ch) = (content.w, content.h);
        (cw >= 1.0 && ch >= 1.0 && (old_zoom != zoom || (cw - w).abs() > 0.5 || (ch - h).abs() > 0.5))
            .then(|| Self::for_viewport(cw, ch, zoom))
    }

    /// Undo CSS zoom around the layout origin for both the destination
    /// and the point. Keep viewBox scaling inside the SVG renderer.
    /// This also applies before a new non-scaling stroke has promoted
    /// the pending raster from Fixed to Viewport on its first paint.
    pub(crate) fn hit_space(mut rect: Rect, zoom: f32, x: f32, y: f32) -> (Rect, f32, f32) {
        let zoom = Self::checked_zoom(rect.w, rect.h, zoom);
        if zoom == 1.0 { return (rect, x, y); }
        rect.w /= zoom;
        rect.h /= zoom;
        (rect, rect.x + (x - rect.x) / zoom, rect.y + (y - rect.y) / zoom)
    }

    /// The viewport the tree is built for (an image of its laid-out size).
    pub(crate) fn viewport(self) -> Option<(f32, f32)> {
        match self {
            SvgRaster::Viewport(w, h, zoom) => Some((w / zoom, h / zoom)),
            SvgRaster::Fixed(..) => None,
        }
    }
}

impl PendingSvg {
    pub(crate) fn new(node: NodeId, tree: Option<Arc<rabbithole_svg::SvgTree>>, kind: SvgRaster, scale: f32) -> PendingSvg {
        let (w, h) = match kind {
            SvgRaster::Fixed(w, h) => (w.max(1), h.max(1)),
            SvgRaster::Viewport(w, h, _) => ((w * scale).round().max(1.0) as u32, (h * scale).round().max(1.0) as u32),
        };
        // Zeroed allocations are not touched until written.
        let placeholder = Arc::new(Image::new(w, h, vec![0; w as usize * h as usize * 4]));
        PendingSvg { node, placeholder, tree, kind }
    }

    /// Draw again over the raster `image` the root shows (same size).
    pub(crate) fn redraw(node: NodeId, image: Arc<Image>, kind: SvgRaster) -> PendingSvg {
        PendingSvg { node, placeholder: image, tree: None, kind }
    }

    /// The tree to rasterize: built now when the content changed.
    fn tree(&self, engine: &Engine, page: &Page) -> Option<Arc<rabbithole_svg::SvgTree>> {
        if let Some(tree) = &self.tree {
            return Some(tree.clone());
        }
        let filters = crate::svg_filters::Resolver::for_page(&engine.loader, page);
        crate::build_inline_svg(&page.doc, &page.styles, self.node, self.kind.viewport(), Some(&filters)).map(Arc::new)
    }

    /// The tree, how it was rasterized and the raster. An `<svg>` without
    /// a viewBox or both width and height takes its laid-out size as the
    /// viewport (user units are CSS px). It was rasterized before layout,
    /// at its natural size: when CSS sized the box otherwise (percentages,
    /// flex, inset), it is drawn again at the size it has, keeping the
    /// natural size layout knows.
    fn render(&self, engine: &Engine, page: &Page) -> Option<(Arc<rabbithole_svg::SvgTree>, SvgRaster, Image)> {
        let mut kind = self.kind;
        let mut tree = None;
        if matches!(self.kind, SvgRaster::Viewport(..)) {
            if let Some(next) = page.layout.box_of(&page.doc, self.node).and_then(|b| self.kind.resized(b.content_rect, b.style.effective_zoom)) {
                kind = next;
                let filters = crate::svg_filters::Resolver::for_page(&engine.loader, page);
                tree = crate::build_inline_svg(&page.doc, &page.styles, self.node, kind.viewport(), Some(&filters)).map(Arc::new);
            }
        }
        let tree = tree.or_else(|| self.tree(engine, page))?;
        // A stroke in viewport units also depends on the laid-out size.
        // It can appear during a redraw after a change of vector-effect.
        if matches!(kind, SvgRaster::Fixed(..)) && tree.has_non_scaling_stroke() {
            if let Some(b) = page.layout.box_of(&page.doc, self.node) {
                let (w, h) = (b.content_rect.w, b.content_rect.h);
                if w > 0.0 && h > 0.0 { kind = SvgRaster::for_viewport(w, h, b.style.effective_zoom); }
            }
        }
        let offsets = |source, shown: &[&str], range| crate::svg_selection::offsets(&page.doc, source, shown, range);
        let selection = page.incr.svg_selection.as_ref().and_then(|roots| roots.get(&self.node))
            .map(|sources| rabbithole_svg::TextSelection { sources, offsets: &offsets });
        let img = match kind {
            // Keep the pixel size across redraws: boxes and display items
            // still refer to the original raster, even after a resize.
            SvgRaster::Viewport(w, h, zoom) => {
                let img = tree.rasterize_with_selection(&page.fonts, self.placeholder.width, self.placeholder.height,
                    Some((w / zoom, h / zoom)), selection.as_ref());
                img.with_natural_size(self.placeholder.natural_width, self.placeholder.natural_height)
            }
            SvgRaster::Fixed(w, h) => tree.rasterize_with_selection(&page.fonts, w, h, None, selection.as_ref()),
        };
        Some((tree, kind, img))
    }

    /// The page still shows this placeholder for a rendered element.
    fn shown(&self, page: &Page) -> bool {
        page.images.get(&self.node).is_some_and(|i| Arc::ptr_eq(i, &self.placeholder))
    }

    fn visible(&self, page: &Page) -> bool {
        page.styles.get(self.node).is_some() && page.doc.is_connected(self.node)
    }
}

/// 2D surface `surface` will show in canvas `node` (`width`×`height`):
/// layout sees its size now (a transparent placeholder when it changed),
/// the pixels are taken when the page is presented.
pub(crate) fn canvas_surface_shown(page: &mut Page, node: NodeId, surface: u32, width: u32, height: u32) {
    let same = page.images.get(&node).is_some_and(|i| (i.width, i.height, i.natural_width, i.natural_height) == (width, height, width, height) && !i.broken && i.anim.is_none() && i.vector.is_none() && i.unoriented.is_none());
    if !same {
        page.images.insert(node, Arc::new(Image::new(width, height, vec![0; width as usize * height as usize * 4])));
        page.script.dom_dirty = true;
    }
    match page.incr.pending_canvases.iter_mut().find(|c| c.0 == node) {
        Some(c) => c.1 = surface,
        None => page.incr.pending_canvases.push((node, surface)),
    }
    // A canvas far out of sight keeps its pixels pending (they are taken the
    // next time the page is presented, for instance when it scrolls near),
    // but drawing in it does not by itself ask for a repaint.
    if !same || page.canvas_near_viewport(node) {
        page.incr.parked_canvases.remove(&node);
        page.incr.canvas_drawn = true;
    } else {
        page.incr.parked_canvases.insert(node);
    }
}

/// The current pixels of 2D surface `surface` of the page's realm.
fn canvas_image(page: &Page, surface: u32) -> Option<Image> {
    let (w, h, rgba) = page.script.host.as_ref()?.canvas_pixels(surface)?;
    Some(Image::new(w, h, rgba))
}

/// Drop pending rasters whose placeholder the page no longer uses.
pub(crate) fn prune_pending_svgs(page: &mut Page) {
    let Page { images, incr, .. } = page;
    incr.pending_svgs.retain(|p| images.get(&p.node).is_some_and(|i| Arc::ptr_eq(i, &p.placeholder)));
    // (Roots whose image is gone are rasterized again or no longer shown.)
    incr.svg_trees.retain(|n, _| images.contains_key(n));
    incr.inline_svgs.retain(|n| images.contains_key(n));
}

impl Page {
    pub fn video_paint_start(&self) -> Option<std::time::Instant> {
        (!self.incr.video_timings.is_empty()).then(std::time::Instant::now)
    }

    pub fn finish_video_paint(&mut self, start: Option<std::time::Instant>) {
        if let Some(start) = start {
            let end = std::time::Instant::now();
            for (_, timing) in self.incr.video_timings.drain(..) {
                timing.painted(start, end);
            }
        }
    }
}

pub(crate) struct VideoSource {
    node: NodeId,
    reader: rabbithole_script::VideoReader,
    geometry: Option<VideoGeometry>,
    /// What was painted around the video for its last plane.
    rasters: Option<rabbithole_layout::paint::PlaneRasters>,
    timing: Option<rabbithole_script::FrameTiming>,
    /// The last frame handed to the embedder carries a layer for this video,
    /// so it shows new pictures without a page repaint.
    layered: Option<(u32, u32)>,
    /// The layer was dropped: the page's copy of the picture is as old as
    /// the layer and is refreshed when the page is next presented.
    resync: bool,
}

struct VideoGeometry {
    generation: u64,
    viewport: rabbithole_gfx::Rect,
    canvas_y: f32,
    scale: f32,
    size: (u32, u32),
    plane: Option<rabbithole_layout::paint::VideoPlane>,
    /// Why there is no plane (noted again whenever the cached answer is used).
    reject: Option<&'static str>,
}

/// A video the embedder can composite itself: its plane, the reader of its
/// current picture and the picture size the plane was built for.
pub type VideoPlaneSource = (rabbithole_layout::paint::VideoPlane, rabbithole_script::VideoReader, (u32, u32));

impl Page {
    pub(crate) fn trace_video_source(&mut self, node: NodeId, timing: &rabbithole_script::FrameTiming) {
        if let Some(source) = self.video_sources.iter_mut().find(|s| s.node == node) {
            source.timing = Some(timing.clone());
        }
    }

    /// Timing of the content raster when media tracing is enabled.
    pub fn raster_video_timing(&self, viewport: rabbithole_gfx::Rect) -> Option<rabbithole_script::FrameTiming> {
        self.video_sources.iter().find_map(|source| {
            let timing = source.timing.as_ref()?;
            let rect = self.rect_of(source.node)?;
            (!rect.intersect(&viewport).is_empty()).then(|| timing.clone())
        })
    }

    pub(crate) fn invalidate_video_foreground(&mut self) {
        for source in &mut self.video_sources { source.geometry = None; }
        self.forget_frame_planes();
    }

    pub(crate) fn track_video(&mut self, node: NodeId, reader: rabbithole_script::VideoReader) {
        if let Some(source) = self.video_sources.iter_mut().find(|s| s.node == node) {
            if !source.reader.same_player(&reader) {
                // Another player behind the element: the layer delivered
                // with the last frame follows the old one until the next paint.
                source.layered = None;
                source.resync = false;
            }
            source.reader = reader;
        } else {
            self.video_sources.push(VideoSource { node, reader, geometry: None, rasters: None, timing: None, layered: None, resync: false });
        }
    }

    /// The touch target of the play button of the blocked video `node` where
    /// it is painted, in document px (see `button_hit::blocked_button_target`).
    pub fn video_button_target(&self, node: NodeId) -> Option<Rect> {
        if self.frame_depth != 0 {
            return None;
        }
        let b = self.layout.box_of(&self.doc, node)?;
        rabbithole_layout::button_hit::blocked_button_target(&self.display_list.items, b.content_rect)
    }

    /// Is the play button drawn on the blocked video `node` visible at the
    /// viewport point (`x`, `y`)? Nothing else painted there over it, and the
    /// point inside its touch target.
    pub fn video_button_visible_at(&self, node: NodeId, x: f32, y: f32) -> bool {
        if self.frame_depth != 0 {
            return false;
        }
        let Some(b) = self.layout.box_of(&self.doc, node) else { return false };
        rabbithole_layout::button_hit::blocked_button_visible(&self.display_list.items, b.content_rect, (x + self.page_scroll.0, y + self.page_scroll.1), (x, y))
    }

    /// Is the video `node` within a viewport of the visible area (or
    /// without a picture yet: layout needs the first one's size)? Pictures
    /// of videos farther away are not copied into the page.
    pub fn video_near_viewport(&self, node: NodeId) -> bool {
        if self.frame_depth != 0 || !self.images.get(&node).is_some_and(|i| i.video_frame) {
            return true;
        }
        if self.rect_of(node).is_none() {
            return true;
        }
        let viewport = Rect::new(self.page_scroll.0, self.page_scroll.1, self.viewport.width, self.viewport.height);
        self.layout.near_scrollports(&self.doc, node, viewport, self.viewport.height, self.page_scroll)
    }

    /// May canvas `node` show in or near the viewport? False only when it
    /// is out of sight by the last layout made: no box, `visibility` other
    /// than visible, or far outside the viewport or one of its scrollports
    /// (a viewport height of margin, like [`Page::video_near_viewport`]).
    /// Canvases of frames answer true.
    ///
    /// The layout may be older than the document: what is put off for a
    /// canvas is exact, and is checked again when the page is presented.
    pub fn canvas_near_viewport(&self, node: NodeId) -> bool {
        let viewport = Rect::new(self.page_scroll.0, self.page_scroll.1, self.viewport.width, self.viewport.height);
        self.frame_depth != 0 || self.canvas_may_show(node, viewport, self.viewport.height)
    }

    /// May canvas `node` show within `margin` of the document area `area`?
    fn canvas_may_show(&self, node: NodeId, area: Rect, margin: f32) -> bool {
        if node >= self.doc.nodes.len() {
            return true;
        }
        if !self.doc.is_connected(node) {
            return false;
        }
        if let Some(style) = self.styles.get(node) {
            if matches!(style.display, rabbithole_style::Display::None) || !matches!(style.visibility, rabbithole_style::Visibility::Visible) {
                return false;
            }
        }
        match self.layout.moved_at_paint(&self.doc, node) {
            Some(moved) => moved || self.layout.near_scrollports(&self.doc, node, area, margin, self.page_scroll),
            // No box: not rendered, unless the layout does not know it yet.
            None => self.script.dom_dirty || !self.incr.layout_current(),
        }
    }

    /// Did a canvas whose new pixels were left pending come into sight? Each
    /// one is reported once.
    pub(crate) fn parked_canvas_shown(&mut self) -> bool {
        if self.incr.parked_canvases.is_empty() {
            return false;
        }
        let shown: Vec<NodeId> = self.incr.parked_canvases.iter().copied().filter(|&n| self.canvas_near_viewport(n)).collect();
        for node in &shown {
            self.incr.parked_canvases.remove(node);
        }
        !shown.is_empty()
    }

    /// Does the embedder composite pictures of this size for `node` itself?
    /// Then a new picture needs neither a copy into the page nor a repaint.
    /// The layer reads `reader`'s player: when the page swapped the media
    /// behind the element, the layer follows the old player and the new
    /// player's pictures must be copied (which retargets the source).
    pub fn video_layered(&self, node: NodeId, size: (u32, u32), reader: &rabbithole_script::VideoReader) -> bool {
        if !rabbithole_script::perf::fast_path() { return false; }
        let Some(s) = self.video_sources.iter().find(|s| s.node == node && s.layered == Some(size)) else { return false };
        if s.reader.same_player(reader) { return true; }
        rabbithole_script::perf::note_layer_reject("layer-player-changed");
        false
    }

    /// The frame being delivered has no video layers (they are off, or an
    /// overlay such as the inspector or find bar is painted over the page).
    /// Videos of child frames are included.
    pub fn clear_video_layers(&mut self) {
        for source in &mut self.video_sources { source.resync |= source.layered.take().is_some(); }
        self.clear_frame_video_layers();
    }

    /// The frame being delivered has no layers for the videos of the page, and another with them
    /// follows shortly: until then they keep the picture the page has, instead of being copied into
    /// it one by one. (Not a video that the page always paints itself.) False when there is none.
    pub fn hold_video_layers(&mut self) -> bool {
        let mut any = false;
        for source in &mut self.video_sources {
            let Some(image) = self.images.get(&source.node).filter(|i| i.video_frame) else { continue };
            let layered = source.layered.is_some() || source.geometry.as_ref().is_some_and(|g| g.reject.is_none_or(|r| r == "outside-viewport"));
            if layered {
                source.layered = Some((image.width, image.height));
                any = true;
            }
        }
        any
    }

    /// Cache both eligible and obstructed geometry across picture-only
    /// replacements. Layout, display list rebuilds, scrolling and zoom
    /// invalidate it. Inner scroll translations rebuild the display list.
    pub fn video_planes(&mut self, viewport: rabbithole_gfx::Rect, scale: f32) -> Vec<VideoPlaneSource> {
        self.video_planes_in_raster(viewport, scale, viewport.y)
    }

    /// Use the backing canvas origin when an overscanned page is blitted at a rounded offset.
    /// Marks the returned videos as layered: the caller delivers them with the frame.
    /// Does this document (or one of its frames) have a fullscreen element?
    /// A frame's container is fullscreen in the parent as well, so the
    /// top-level document is enough to know about the window.
    pub fn fullscreen_active(&self) -> bool {
        !self.doc.fullscreen.is_empty()
    }

    /// The host leaves fullscreen (Back, a system gesture): every element
    /// of this document and of the frames inside it loses its fullscreen
    /// flag. The scripts notice at their next animation frame, or when
    /// something enters again before it, and fire `fullscreenchange`.
    /// Returns whether anything was fullscreen.
    pub fn exit_fullscreen_all(&mut self) -> bool {
        let mut any = false;
        for node in self.doc.fullscreen.clone() {
            self.doc.set_fullscreen(node, false);
            any = true;
        }
        for child in self.frames.children.iter_mut() {
            if let Some(page) = child.page.as_mut() {
                any |= page.exit_fullscreen_all();
            }
        }
        any
    }

    /// Videos inside child frames (nested ones too) come with planes
    /// placed in this page's coordinates when the frame's picture is drawn
    /// unscaled and unobstructed (see `frames.rs`).
    pub fn video_planes_in_raster(&mut self, viewport: rabbithole_gfx::Rect, scale: f32, canvas_y: f32) -> Vec<VideoPlaneSource> {
        static DISABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *DISABLED.get_or_init(|| std::env::var("RH_MEDIA_DISABLE_VIDEO_LAYER").as_deref() == Ok("1")) { return Vec::new(); }
        self.clear_video_layers();
        let found = self.plane_candidates(viewport, scale, canvas_y);
        found.into_iter().map(|c| {
            self.mark_layered(&c.path, c.source, c.size);
            (c.plane, c.reader, c.size)
        }).collect()
    }

    /// The planes of this page's videos and of those in its child frames,
    /// in this page's raster coordinates. Nothing is marked layered yet.
    pub(crate) fn plane_candidates(&mut self, viewport: rabbithole_gfx::Rect, scale: f32, canvas_y: f32) -> Vec<PlaneCandidate> {
        let images = &self.images;
        let doc = &self.doc;
        // A video taken out of the document no longer counts.
        self.video_sources.retain(|s| doc.is_connected(s.node) && images.get(&s.node).is_some_and(|i| i.video_frame));
        // Without the fast path only a lone video gets a layer.
        let allow = rabbithole_script::perf::fast_path() || self.video_sources.len() == 1;
        let generation = self.incr.generation();
        let mut out = Vec::new();
        for (index, source) in self.video_sources.iter_mut().enumerate() {
            let Some(image) = self.images.get(&source.node) else { continue };
            let size = (image.width, image.height);
            let (plane, reject) = match &source.geometry {
                Some(g) if g.generation == generation && g.viewport == viewport && g.canvas_y == canvas_y && g.scale == scale && g.size == size => (g.plane.clone(), g.reject),
                _ => {
                    let (plane, reject) = if allow {
                        match rabbithole_layout::paint::video_plane_kept(&self.display_list, image, viewport, scale, &self.fonts, self.background, canvas_y, self.fonts.selection_generation(), &mut source.rasters) {
                            Ok(plane) => (Some(plane), None),
                            Err(reason) => (None, Some(reason)),
                        }
                    } else { (None, Some("several-videos-no-fast-path")) };
                    source.geometry = Some(VideoGeometry { generation, viewport, canvas_y, scale, size, plane: plane.clone(), reject });
                    (plane, reject)
                }
            };
            if let Some(reason) = reject { rabbithole_script::perf::note_layer_reject(reason); }
            if let Some(plane) = plane {
                out.push(PlaneCandidate { path: Vec::new(), source: index, plane, reader: source.reader.clone(), size });
            }
        }
        self.frame_plane_candidates(viewport, scale, canvas_y, &mut out);
        out
    }

    /// The video source `source` of the page reached through child frames
    /// `path` shows its pictures through a layer.
    fn mark_layered(&mut self, path: &[usize], source: usize, size: (u32, u32)) {
        match path.split_first() {
            None => {
                let s = &mut self.video_sources[source];
                (s.layered, s.resync) = (Some(size), false);
            }
            Some((&i, rest)) => {
                if let Some(child) = self.frames.child_page_mut(i) { child.mark_layered(rest, source, size); }
            }
        }
    }

    pub(crate) fn has_video_resync(&self) -> bool {
        self.video_sources.iter().any(|s| s.resync) || self.frames.children.iter().any(|c| c.page.as_ref().is_some_and(|p| p.has_video_resync()))
    }

    pub fn has_video_sources(&self) -> bool {
        !self.video_sources.is_empty() || self.frames.children.iter().any(|c| c.page.as_ref().is_some_and(|p| p.has_video_sources()))
    }
}

/// A video that can be a layer: where it is, its reader and the picture
/// size the plane was built for, with the way to its page (child frame
/// indexes from the page asked) and its index among that page's sources.
pub(crate) struct PlaneCandidate {
    pub path: Vec<usize>,
    pub source: usize,
    pub plane: rabbithole_layout::paint::VideoPlane,
    pub reader: rabbithole_script::VideoReader,
    pub size: (u32, u32),
}

impl Engine {
    pub(crate) fn replace_video_frame(&self, page: &mut Page, node: NodeId, width: u32, height: u32, rgba: impl Into<Arc<Vec<u8>>>) {
        let mut image = Image::from_shared_rgba(width, height, rgba.into());
        image.video_frame = true;
        let image = Arc::new(image);
        page.incr.video_frame_pending = true;
        let old = page.images.insert(node, image.clone());
        if let Some(old) = old.filter(|i| i.video_frame && i.width == width && i.height == height) {
            page.incr.image_replaced(node, &old, &image);
            self.install_rasters(page, &[(old, image)]);
            page.incr.canvas_drawn = true;
        } else {
            // First picture or resolution change: layout needs the intrinsic size.
            page.script.dom_dirty = true;
        }
    }

    /// Test support for embedders: give the video `id` of `page` (of its
    /// first frame when `in_frame`) a picture from a player that never
    /// produces one, as a decoder would.
    #[doc(hidden)]
    pub fn feed_test_video(&self, page: &mut Page, in_frame: bool, id: &str, phase: u8) {
        let target: &mut Page = if in_frame {
            match page.frames.children.first_mut() {
                Some(c) => { c.dirty = true; match c.page.as_deref_mut() { Some(p) => p, None => return } }
                None => return,
            }
        } else { page };
        let Some(node) = target.doc.element_by_id(id) else { return };
        target.track_video(node, rabbithole_script::VideoReader::detached());
        let rgba: Vec<u8> = (0..64 * 36u32).flat_map(|i| [(i as u8).wrapping_mul(3) ^ phase, (i >> 3) as u8, phase, 255]).collect();
        self.replace_video_frame(target, node, 64, 36, rgba);
    }

    /// Bring everything painting `page` reads up to date: layout, the
    /// display list, inline SVG rasters and the rasters of child frames
    /// changed since they were last painted (recursively). Embedders call
    /// this before painting a page's display list themselves;
    /// [`Engine::render_damage`] and the other incremental paths call it.
    ///
    /// Canvases far out of sight keep their pixels pending, see
    /// [`Engine::present_everything`].
    pub fn present(&self, page: &mut Page) {
        self.present_canvases(page, false);
    }

    /// [`Engine::present`] for an embedder about to read the whole display
    /// list (printing): every canvas is brought up to date, seen or not.
    pub fn present_everything(&self, page: &mut Page) {
        self.present_canvases(page, true);
    }

    fn present_canvases(&self, page: &mut Page, all_canvases: bool) {
        if page.has_video_resync() && self.resync_videos(page) {
            self.paint_frames(page);
        }
        self.flush_display_list(page);
        self.queue_resized_svgs(page);
        if !page.incr.pending_svgs.is_empty() {
            match page.incr.present_area {
                None => self.raster_svgs(page, |_| true),
                Some(area) => {
                    // Placeholders outside the painted area stay pending. (Where they are is asked
                    // again only when the page, its scroll positions or the area changed.)
                    let nodes = page.incr.pending_svgs.iter().fold(page.incr.pending_svgs.len() as u64, |h, p| (h.rotate_left(5) ^ p.node as u64).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95));
                    let key = (page.incr.generation(), page.pointer.scroll_gen, area, page.page_scroll, nodes);
                    if page.incr.svgs_far == Some(key) {
                        return self.present_rest(page, all_canvases);
                    }
                    let near: std::collections::HashSet<NodeId> = page.incr.pending_svgs.iter()
                        .filter(|p| page.layout.near_scrollports(&page.doc, p.node, area, 0.0, page.page_scroll)).map(|p| p.node).collect();
                    page.incr.svgs_far = near.is_empty().then_some(key);
                    self.raster_svgs(page, |p| near.contains(&p.node));
                }
            }
        }
        self.present_rest(page, all_canvases);
    }

    fn present_rest(&self, page: &mut Page, all_canvases: bool) {
        if !page.incr.pending_canvases.is_empty() {
            self.take_canvases(page, all_canvases);
        }
        self.check_backdrops(page);
        self.check_frame_marks(page);
        if crate::frames::frames_unpainted(page) {
            self.raster_frames(page, false);
        }
    }

    /// Inline SVGs taking their laid-out size as the viewport that are no
    /// longer drawn at the size their box has (it changed with the layout)
    /// are drawn again when presented.
    fn queue_resized_svgs(&self, page: &mut Page) {
        let mut resized = Vec::new();
        for (&node, svg) in &page.incr.svg_trees {
            let SvgRaster::Viewport(..) = svg.kind else { continue };
            let Some(b) = page.layout.box_of(&page.doc, node) else { continue };
            if svg.kind.resized(b.content_rect, b.style.effective_zoom).is_some() {
                resized.push((node, svg.kind));
            }
        }
        for (node, kind) in resized {
            let Some(image) = page.images.get(&node).cloned() else { continue };
            if page.incr.pending_svgs.iter().any(|p| p.node == node && Arc::ptr_eq(&p.placeholder, &image)) {
                continue;
            }
            page.incr.pending_svgs.push(PendingSvg::redraw(node, image, kind));
        }
    }

    /// Copy the current pictures into the videos that lost their layer
    /// (and those of child frames, which are then marked changed).
    /// Returns whether a picture was replaced in the page or its frames.
    fn resync_videos(&self, page: &mut Page) -> bool {
        let mut any = false;
        for c in page.frames.children.iter_mut() {
            if let Some(child) = c.page.as_mut().filter(|p| p.has_video_resync()) {
                let changed = self.resync_videos(child);
                c.mark_changed(changed);
                any |= changed;
            }
        }
        for i in 0..page.video_sources.len() {
            if !std::mem::take(&mut page.video_sources[i].resync) { continue; }
            let node = page.video_sources[i].node;
            let Some((_, frame)) = page.video_sources[i].reader.current() else { continue };
            // (A new size needs layout: the next picture from the player does that.)
            if page.images.get(&node).is_some_and(|img| (img.width, img.height) == (frame.width, frame.height)) {
                self.replace_video_frame(page, node, frame.width, frame.height, frame.rgba);
                any = true;
            }
        }
        any
    }

    /// Rasterize the pending inline SVGs `wanted` selects (and still
    /// shown), installing the rasters where the placeholders were.
    pub(crate) fn raster_svgs(&self, page: &mut Page, wanted: impl Fn(&PendingSvg) -> bool) {
        let pending = std::mem::take(&mut page.incr.pending_svgs);
        let mut keep = Vec::new();
        let mut swaps: Vec<(Arc<Image>, Arc<Image>)> = Vec::new();
        for p in pending {
            if !p.shown(page) {
                continue;
            }
            if !wanted(&p) || !p.visible(page) {
                keep.push(p);
                continue;
            }
            let Some((tree, kind, img)) = p.render(self, page) else { continue };
            if let Some(svg) = page.incr.svg_trees.get_mut(&p.node) {
                svg.uses = tree.outside_uses().into();
                svg.tree = Some(tree.clone());
                svg.kind = kind;
            }
            let img = Arc::new(img);
            page.incr.svg_rasters += 1;
            page.images.insert(p.node, img.clone());
            page.incr.image_replaced(p.node, &p.placeholder, &img);
            swaps.push((p.placeholder, img));
        }
        page.incr.pending_svgs = keep;
        self.start_used_documents(page);
        if !swaps.is_empty() { page.invalidate_video_foreground(); }
        self.install_rasters(page, &swaps);
    }

    /// Install the pixels of the canvases drawn since the page was last
    /// presented: those that can be seen soon, or `all`. Asking a WebGL canvas
    /// for its pixels is what makes it rasterise deferred frames.
    fn take_canvases(&self, page: &mut Page, all: bool) {
        // (Scripts running: the surfaces are out of reach.)
        if page.script.host.is_none() {
            return;
        }
        let mut swaps: Vec<(Arc<Image>, Arc<Image>)> = Vec::new();
        for (node, surface) in std::mem::take(&mut page.incr.pending_canvases) {
            if !all && !page.canvas_near_viewport(node) {
                page.incr.pending_canvases.push((node, surface));
                page.incr.parked_canvases.insert(node);
                continue;
            }
            page.incr.parked_canvases.remove(&node);
            let Some(old) = page.images.get(&node).cloned() else { continue };
            let Some(img) = canvas_image(page, surface) else { continue };
            let img = Arc::new(img);
            page.images.insert(node, img.clone());
            if (old.natural_width, old.natural_height) == (img.natural_width, img.natural_height) {
                page.incr.image_replaced(node, &old, &img);
            }
            swaps.push((old, img));
        }
        if !swaps.is_empty() { page.invalidate_video_foreground(); }
        self.install_rasters(page, &swaps);
    }

    /// Put rasters `swaps` (old, new) in the boxes and the display list.
    fn install_rasters(&self, page: &mut Page, swaps: &[(Arc<Image>, Arc<Image>)]) {
        if swaps.is_empty() {
            return;
        }
        swap_box_images(&mut page.layout.root, swaps);
        if contains_images(&page.display_list.items, swaps) {
            page.incr.display_list_will_change(&page.display_list);
            swap_images(&mut page.display_list.items, swaps);
        }
    }

    /// The display list painting `page` shows: its own, or, when rasters
    /// wait for [`Engine::present`] (the embedder did not call it, or a canvas
    /// was out of sight), a copy showing them. Of the pending canvases those
    /// in the painted document area `area` are read (`None`: all of them).
    pub(crate) fn display_list_to_paint<'a>(&self, page: &'a Page, area: Option<Rect>) -> Cow<'a, rabbithole_layout::DisplayList> {
        let mut swaps = self.frame_swaps(page);
        for p in &page.incr.pending_svgs {
            if p.shown(page) && p.visible(page) {
                if let Some((_, _, img)) = p.render(self, page) {
                    swaps.push((p.placeholder.clone(), Arc::new(img)));
                }
            }
        }
        for &(node, surface) in &page.incr.pending_canvases {
            if area.is_some_and(|area| !page.canvas_may_show(node, area, 0.0)) {
                continue;
            }
            if let (Some(old), Some(img)) = (page.images.get(&node), canvas_image(page, surface)) {
                swaps.push((old.clone(), Arc::new(img)));
            }
        }
        if swaps.is_empty() {
            return Cow::Borrowed(&page.display_list);
        }
        let mut list = page.display_list.clone();
        swap_images(&mut list.items, &swaps);
        Cow::Owned(list)
    }
}

/// Replace the images `swaps` names (old, new) in `items`, nested lists
/// included.
pub(crate) fn swap_images(items: &mut [DisplayItem], swaps: &[(Arc<Image>, Arc<Image>)]) {
    for it in items {
        match it {
            DisplayItem::Image { image, .. } | DisplayItem::ImageTiled { image, .. } => {
                if let Some((_, new)) = swaps.iter().find(|(old, _)| Arc::ptr_eq(old, image)) {
                    *image = new.clone();
                }
            }
            DisplayItem::LayerMask(items) | DisplayItem::Filtered { items, .. } | DisplayItem::Blended { items, .. } | DisplayItem::Isolated { items, .. } => swap_images(items, swaps),
            DisplayItem::MaskComposite(layers) => layers.iter_mut().for_each(|l| swap_images(&mut l.0, swaps)),
            DisplayItem::Transform3d(g) => swap_images(&mut g.items, swaps),
            _ => {}
        }
    }
}

/// [`swap_images`] for display variants: `new` has the same natural size
/// as `old` but another pixel size, so the source rectangles of the
/// swapped items are scaled to it.
pub(crate) fn swap_variants(items: &mut [DisplayItem], swaps: &[(Arc<Image>, Arc<Image>)]) {
    for it in items {
        match it {
            DisplayItem::Image { image, src, .. } => {
                if let Some((old, new)) = swaps.iter().find(|(old, _)| Arc::ptr_eq(old, image)) {
                    let (fx, fy) = (new.width as f32 / old.width as f32, new.height as f32 / old.height as f32);
                    *src = Rect::new(src.x * fx, src.y * fy, src.w * fx, src.h * fy);
                    *image = new.clone();
                }
            }
            DisplayItem::ImageTiled { image, .. } => {
                if let Some((_, new)) = swaps.iter().find(|(old, _)| Arc::ptr_eq(old, image)) {
                    *image = new.clone();
                }
            }
            DisplayItem::LayerMask(items) | DisplayItem::Filtered { items, .. } | DisplayItem::Blended { items, .. } | DisplayItem::Isolated { items, .. } => swap_variants(items, swaps),
            DisplayItem::MaskComposite(layers) => layers.iter_mut().for_each(|l| swap_variants(&mut l.0, swaps)),
            DisplayItem::Transform3d(g) => swap_variants(&mut g.items, swaps),
            _ => {}
        }
    }
}

pub(crate) fn contains_images(items: &[DisplayItem], swaps: &[(Arc<Image>, Arc<Image>)]) -> bool {
    items.iter().any(|it| match it {
        DisplayItem::Image { image, .. } | DisplayItem::ImageTiled { image, .. } => swaps.iter().any(|(old, _)| Arc::ptr_eq(old, image)),
        DisplayItem::LayerMask(items) | DisplayItem::Filtered { items, .. } | DisplayItem::Blended { items, .. } | DisplayItem::Isolated { items, .. } => contains_images(items, swaps),
        DisplayItem::MaskComposite(layers) => layers.iter().any(|l| contains_images(&l.0, swaps)),
        DisplayItem::Transform3d(g) => contains_images(&g.items, swaps),
        _ => false,
    })
}

/// Replace the images `swaps` names in the boxes of a layout tree.
pub(crate) fn swap_box_images(b: &mut LayoutBox, swaps: &[(Arc<Image>, Arc<Image>)]) {
    if let Some(image) = b.image.as_mut() {
        if let Some((_, new)) = swaps.iter().find(|(old, _)| Arc::ptr_eq(old, image)) {
            *image = new.clone();
        }
    }
    for c in b.children.iter_mut() {
        swap_box_images(c, swaps);
    }
}

#[cfg(test)]
mod video_tests {
    use super::*;

    #[test]
    fn successive_video_frames_preserve_layout_and_replace_pixels() {
        let mut engine = Engine::new_bundled_fonts_only();
        let mut page = engine.load_html("<style>*{margin:0}video{display:block;width:40px;height:40px}</style><video id=v></video>",
            rabbithole_net::Url::parse("https://example.test/").unwrap(), crate::Viewport { width: 100.0, height: 100.0 });
        let node = page.doc.element_by_id("v").unwrap();
        let first = Arc::new([255, 0, 0, 255].repeat(4));
        engine.replace_video_frame(&mut page, node, 2, 2, first.clone());
        assert!(Arc::ptr_eq(&page.images[&node].rgba, &first));
        engine.restyle(&mut page);
        let mut canvas = rabbithole_gfx::Canvas::new(100, 100);
        engine.render_damage(&mut page, &mut canvas);
        assert_eq!(canvas.data[2020], 0xff0000);
        let generation = page.incr.generation();
        let second = Arc::new([0, 255, 0, 255].repeat(4));
        engine.replace_video_frame(&mut page, node, 2, 2, second.clone());
        assert!(Arc::ptr_eq(&page.images[&node].rgba, &second));
        assert_eq!(first.as_slice(), [255, 0, 0, 255].repeat(4));
        let damage = engine.render_damage(&mut page, &mut canvas);
        assert!(!damage.is_empty() && damage.iter().all(|r| r.w < 100.0 && r.h < 100.0));
        assert_eq!(canvas.data[2020], 0x00ff00);
        assert_eq!(page.incr.generation(), generation);
    }

    // ---- Videos inside child frames ----

    const VIEW: (f32, f32) = (160.0, 120.0);

    fn escape(html: &str) -> String {
        html.replace('&', "&amp;").replace('"', "&quot;")
    }

    /// An 8x6 picture that differs in every pixel between phases.
    fn picture(phase: u8) -> Vec<u8> {
        (0..48u32).flat_map(|i| [(i * 19) as u8 ^ phase, (i * 7) as u8, phase.wrapping_add(i as u8), 255]).collect()
    }

    fn child_at<'a>(page: &'a mut Page, depth: usize) -> &'a mut Page {
        let mut page = page;
        for _ in 0..depth {
            page = page.frames.children[0].page.as_mut().expect("child page");
        }
        page
    }

    /// `html` loaded with the picture of `phase` in the video `#v` of the
    /// frame `depth` levels down, everything painted.
    fn frame_scene(html: &str, scale: f32, depth: usize, phase: u8, setup: &dyn Fn(&Engine, &mut Page)) -> (Engine, Page) {
        let mut engine = Engine::new_bundled_fonts_only();
        engine.set_device_pixel_ratio(scale);
        let mut page = engine.load_html(html, rabbithole_net::Url::parse("https://example.test/").unwrap(),
            crate::Viewport { width: VIEW.0, height: VIEW.1 });
        for _ in 0..100 {
            engine.tick(&mut page);
            let mut p = &page;
            let mut found = true;
            for _ in 0..depth {
                match p.frames.children.first().and_then(|c| c.page.as_deref()) {
                    Some(child) => p = child,
                    None => { found = false; break; }
                }
            }
            if found && p.doc.element_by_id("v").is_some() { break; }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let child = child_at(&mut page, depth);
        let node = child.doc.element_by_id("v").expect("video in frame");
        child.track_video(node, rabbithole_script::VideoReader::detached());
        engine.replace_video_frame(child, node, 8, 6, picture(phase));
        for _ in 0..3 { engine.sync_dirty_frames(&mut page); engine.present(&mut page); }
        setup(&engine, &mut page);
        for _ in 0..3 { engine.sync_dirty_frames(&mut page); engine.present(&mut page); }
        (engine, page)
    }

    fn raster(engine: &Engine, page: &mut Page, scale: f32) -> rabbithole_gfx::Canvas {
        engine.present(page);
        let mut canvas = rabbithole_gfx::Canvas::new((VIEW.0 * scale) as u32, (VIEW.1 * scale) as u32);
        canvas.clear(rabbithole_gfx::Color::WHITE);
        canvas.push_transform([scale, 0.0, 0.0, scale, 0.0, 0.0]);
        rabbithole_layout::paint(&page.display_list, &mut canvas, &page.fonts, page.page_scroll.0, page.page_scroll.1);
        canvas.pop_transform();
        canvas
    }

    fn view() -> Rect { Rect::new(0.0, 0.0, VIEW.0, VIEW.1) }

    /// The frame's video becomes a layer, and drawing a new picture over
    /// the old raster gives the pixels of painting everything with it.
    fn assert_frame_layer(html: &str, scale: f32, depth: usize, setup: &dyn Fn(&Engine, &mut Page), tolerance: u32) {
        let (engine, mut page) = frame_scene(html, scale, depth, 0, setup);
        let mut actual = raster(&engine, &mut page, scale);
        let planes = page.video_planes_in_raster(view(), scale, 0.0);
        assert_eq!(planes.len(), 1, "one plane for the frame's video");
        let node = child_at(&mut page, depth).doc.element_by_id("v").unwrap();
        assert!(child_at(&mut page, depth).video_layered(node, (8, 6), &rabbithole_script::VideoReader::detached()), "the frame's source is layered");
        let (plane, _, size) = &planes[0];
        let area = Rect::new(0.0, 0.0, actual.width as f32, actual.height as f32);
        let next = Image::new(8, 6, picture(219));
        assert!(plane.composite(&mut actual, next.pixels(), *size, area, (0.0, 0.0), scale));
        let (engine, mut reference) = frame_scene(html, scale, depth, 219, setup);
        let expected = raster(&engine, &mut reference, scale);
        assert_eq!((actual.width, actual.height), (expected.width, expected.height));
        let wrong = actual.data.iter().zip(&expected.data).filter(|(a, b)|
            [0, 8, 16].iter().any(|s| ((*a >> s) & 255).abs_diff((*b >> s) & 255) > tolerance)).count();
        assert_eq!(wrong, 0, "pixels differ from a full repaint (scale {scale})");
        // Without layers the pictures are copied again.
        page.clear_video_layers();
        assert!(!child_at(&mut page, depth).video_layered(node, (8, 6), &rabbithole_script::VideoReader::detached()));
    }

    fn assert_frame_rejected(html: &str, scale: f32, depth: usize, setup: &dyn Fn(&Engine, &mut Page)) {
        let (engine, mut page) = frame_scene(html, scale, depth, 0, setup);
        engine.present(&mut page);
        assert!(page.video_planes_in_raster(view(), scale, 0.0).is_empty());
        let node = child_at(&mut page, depth).doc.element_by_id("v").unwrap();
        assert!(!child_at(&mut page, depth).video_layered(node, (8, 6), &rabbithole_script::VideoReader::detached()), "an unplaced video keeps copying pictures");
    }

    const CHILD: &str = "<style>*{margin:0}body{background:#cde}video{display:block;margin:10px 0 0 12px;width:40px;height:30px}</style><video id=v></video>";

    fn page_with_frame(frame_style: &str, child: &str, before: &str, after: &str) -> String {
        format!("<style>*{{margin:0}}iframe{{display:block;border:0;{frame_style}}}</style>{before}<iframe srcdoc=\"{}\"></iframe>{after}", escape(child))
    }

    const NOTHING: &dyn Fn(&Engine, &mut Page) = &|_, _| {};

    /// The page swaps the media behind a layered video (an ad gives way to
    /// the content: a new player, same node and size): the layer follows the
    /// old player, so the new one's pictures must be copied and the next
    /// layer delivered carries the new reader. Also with a size change.
    fn assert_player_swap(depth: usize, new_size: (u32, u32)) {
        let html = page_with_frame("margin:8px 0 0 14px;width:120px;height:80px", CHILD, "", "");
        let (engine, mut page) = frame_scene(&html, 1.0, depth, 0, NOTHING);
        let node = child_at(&mut page, depth).doc.element_by_id("v").unwrap();
        let a = rabbithole_script::VideoReader::distinct_for_tests();
        let b = rabbithole_script::VideoReader::distinct_for_tests();
        assert!(!a.same_player(&b));
        child_at(&mut page, depth).track_video(node, a.clone());
        engine.replace_video_frame(child_at(&mut page, depth), node, 8, 6, picture(1));
        for _ in 0..3 { engine.sync_dirty_frames(&mut page); engine.present(&mut page); }
        let planes = page.video_planes_in_raster(view(), 1.0, 0.0);
        assert_eq!(planes.len(), 1);
        assert!(planes[0].1.same_player(&a), "the layer reads player A");
        assert!(child_at(&mut page, depth).video_layered(node, (8, 6), &a));
        assert!(!child_at(&mut page, depth).video_layered(node, (8, 6), &b), "B's pictures are not covered by A's layer");
        // What media_frame does for B's first picture: copy it.
        child_at(&mut page, depth).track_video(node, b.clone());
        let rgba: Vec<u8> = (0..new_size.0 * new_size.1).flat_map(|i| [i as u8, 7, 9, 255]).collect();
        engine.replace_video_frame(child_at(&mut page, depth), node, new_size.0, new_size.1, rgba);
        assert!(!child_at(&mut page, depth).video_layered(node, (8, 6), &a), "the stale layer is dropped");
        for _ in 0..3 { engine.sync_dirty_frames(&mut page); engine.present(&mut page); }
        let planes = page.video_planes_in_raster(view(), 1.0, 0.0);
        assert_eq!(planes.len(), 1, "the next paint delivers a layer again");
        assert!(planes[0].1.same_player(&b), "the new layer reads player B");
        assert_eq!(planes[0].2, new_size);
        assert!(child_at(&mut page, depth).video_layered(node, new_size, &b));
    }

    #[test]
    fn a_player_swap_in_a_frame_retargets_the_layer() {
        assert_player_swap(1, (8, 6));
        assert_player_swap(1, (16, 12));
    }

    #[test]
    fn a_video_in_a_same_origin_frame_is_a_layer() {
        let html = page_with_frame("margin:8px 0 0 14px;width:120px;height:80px", CHILD, "", "");
        assert_frame_layer(&html, 1.0, 1, NOTHING, 0);
        assert_frame_layer(&html, 2.0, 1, NOTHING, 2);
    }

    #[test]
    fn a_video_in_a_cross_origin_frame_is_a_layer() {
        // A sandboxed document without allow-same-origin has an opaque origin.
        let html = page_with_frame("margin:8px 0 0 14px;width:120px;height:80px", CHILD, "", "").replace("<iframe ", "<iframe sandbox ");
        assert_frame_layer(&html, 1.0, 1, NOTHING, 0);
    }

    #[test]
    fn a_frame_at_a_fractional_offset_is_snapped_like_its_picture() {
        let child = CHILD.replace("margin:10px 0 0 12px", "margin:10.3px 0 0 11.6px");
        let html = page_with_frame("margin:0 0 0 7.6px;width:120px;height:80px", &child, "<div style=\"height:10.4px\"></div>", "");
        assert_frame_layer(&html, 1.0, 1, NOTHING, 0);
    }

    #[test]
    fn a_scrolled_frame_places_its_video_at_the_frame_scroll() {
        let child = CHILD.replace("margin:10px 0 0 12px", "margin:100px 0 300px 12px");
        let html = page_with_frame("margin:8px 0 0 14px;width:120px;height:80px", &child, "", "");
        assert_frame_layer(&html, 1.0, 1, &|engine, page| { engine.frame_scroll_at(page, 30.0, 30.0, 0.0, 60.0); }, 0);
        // The frame really scrolled: the video is 40px above where it starts.
        let (_, page) = frame_scene(&html, 1.0, 1, 0, &|engine, page| { engine.frame_scroll_at(page, 30.0, 30.0, 0.0, 60.0); });
        assert_eq!(page.frames.children[0].page.as_ref().unwrap().page_scroll.1, 60.0);
    }

    #[test]
    fn a_frame_partly_below_the_viewport_keeps_its_layer() {
        // The video starts at row 110 and the viewport ends at 120: only
        // the viewport clips it.
        let html = page_with_frame("margin:90px 0 0 14px;width:120px;height:80px", &CHILD.replace("margin:10px 0 0 12px", "margin:20px 0 0 12px"), "", "");
        assert_frame_layer(&html, 1.0, 1, NOTHING, 0);
    }

    #[test]
    fn content_over_the_frame_video_leaves_it_unlayered() {
        let over = "<div style=\"position:absolute;left:30px;top:20px;width:30px;height:30px;background:#36c\"></div>";
        assert_frame_rejected(&page_with_frame("margin:8px 0 0 14px;width:120px;height:80px", CHILD, "", over), 1.0, 1, NOTHING);
        // Ink elsewhere over the frame does not touch the video.
        let corner = "<div style=\"position:absolute;left:110px;top:70px;width:20px;height:12px;background:#36c\"></div>";
        assert_frame_layer(&page_with_frame("margin:8px 0 0 14px;width:120px;height:80px", CHILD, "", corner), 1.0, 1, NOTHING, 0);
    }

    /// A control bar with `backdrop-filter` over the bottom of the video, holding a button.
    const BAR_CHILD: &str = "<style>*{margin:0}body{background:#cde}video{display:block;margin:10px 0 0 12px;width:40px;height:30px}\
        .bar{position:absolute;left:12px;top:30px;width:40px;height:10px;backdrop-filter:blur(2px);background:rgba(0,0,0,.3)}\
        .bar button{display:block;margin:2px 0 0 4px;width:10px;height:6px;padding:0;border:0;background:#fe8}</style>\
        <video id=v></video><div class=bar><button></button></div>";

    #[test]
    fn a_frame_with_a_fractional_device_size_keeps_the_layer() {
        // 220 px at 2.625 is 577.5 device px, 947 px at 2.75 is 2604.25: the raster has one row more.
        for (scale, height) in [(2.625f32, 220), (2.75, 947), (2.6, 83)] {
            let html = page_with_frame(&format!("margin:8px 0 0 14px;width:120px;height:{height}px"), CHILD, "", "");
            assert_frame_layer(&html, scale, 1, NOTHING, 3);
            let sandboxed = html.replace("<iframe ", "<iframe sandbox ");
            assert_frame_layer(&sandboxed, scale, 1, NOTHING, 3);
        }
    }

    #[test]
    fn a_frame_at_a_fractional_device_offset_is_copied_at_whole_pixels() {
        // 14 CSS px at 2.75 is device pixel 38.5; 8 px is 22.
        let html = page_with_frame("margin:8px 0 0 14px;width:120px;height:80px", CHILD, "", "");
        assert_frame_layer(&html, 2.75, 1, NOTHING, 3);
        assert_frame_layer(&html, 2.6, 1, NOTHING, 3);
        let bar = page_with_frame("margin:8px 0 0 14px;width:120px;height:80px", BAR_CHILD, "", "");
        assert_frame_layer(&bar, 2.75, 1, NOTHING, 3);
        assert_frame_layer(&bar.replace("<iframe ", "<iframe sandbox "), 2.75, 1, NOTHING, 3);
        let both = page_with_frame("margin:8.3px 0 0 13.9px;width:120px;height:80px", BAR_CHILD, "<div style=\"height:3.3px\"></div>", "");
        assert_frame_layer(&both, 2.75, 1, NOTHING, 3);
    }

    #[test]
    fn a_backdrop_filter_over_the_frame_video_keeps_the_layer() {
        // Tolerance 3 per channel: the filter reads pixels the compositor scaled.
        let html = page_with_frame("margin:8px 0 0 14px;width:120px;height:80px", BAR_CHILD, "", "");
        assert_frame_layer(&html, 1.0, 1, NOTHING, 3);
        assert_frame_layer(&html, 2.5, 1, NOTHING, 3);
        let cross = html.replace("<iframe ", "<iframe sandbox ");
        assert_frame_layer(&cross, 1.0, 1, NOTHING, 3);
        assert_frame_layer(&cross, 2.0, 1, NOTHING, 3);
        // The plane really carries the filter.
        let (_, mut page) = frame_scene(&cross, 2.0, 1, 0, NOTHING);
        let planes = page.video_planes_in_raster(view(), 2.0, 0.0);
        assert_eq!(planes[0].0.backdrops().len(), 1);
    }

    #[test]
    fn ink_under_a_frame_backdrop_or_an_owner_backdrop_leaves_the_video_unlayered() {
        // Painted before the bar and overlapping it: the one foreground raster cannot be split.
        let under = BAR_CHILD.replace("<div class=bar>", "<div style=\"position:absolute;left:20px;top:32px;width:10px;height:6px;background:#f00\"></div><div class=bar>");
        assert_frame_rejected(&page_with_frame("margin:8px 0 0 14px;width:120px;height:80px", &under, "", ""), 1.0, 1, NOTHING);
        // A filter in the owner over the frame's video would read the frame's picture.
        let over = "<div style=\"position:absolute;left:30px;top:30px;width:30px;height:12px;backdrop-filter:blur(2px)\"></div>";
        assert_frame_rejected(&page_with_frame("margin:8px 0 0 14px;width:120px;height:80px", CHILD, "", over), 1.0, 1, NOTHING);
    }

    #[test]
    fn a_scaled_or_rounded_frame_is_not_a_layer() {
        let scaled = page_with_frame("margin:8px 0 0 14px;width:60px;height:40px;transform-origin:0 0;transform:scale(1.5)", CHILD, "", "");
        assert_frame_rejected(&scaled, 1.0, 1, NOTHING);
        // A rounded frame clips its corners; its video is in the middle,
        // so it keeps a layer only when the corners are not under it.
        let child = CHILD.replace("margin:10px 0 0 12px;width:40px;height:30px", "margin:0;width:120px;height:80px");
        let rounded = page_with_frame("margin:8px 0 0 14px;width:120px;height:80px;border-radius:30px;overflow:hidden", &child, "", "");
        assert_frame_rejected(&rounded, 1.0, 1, NOTHING);
    }

    #[test]
    fn a_video_in_a_nested_frame_is_a_layer() {
        let inner = CHILD.to_string();
        let middle = format!("<style>*{{margin:0}}iframe{{display:block;border:0;margin:6px 0 0 9px;width:90px;height:60px}}</style><iframe srcdoc=\"{}\"></iframe>", escape(&inner));
        let html = page_with_frame("margin:8px 0 0 14px;width:120px;height:80px", &middle, "", "");
        assert_frame_layer(&html, 1.0, 2, NOTHING, 0);
    }

    #[test]
    fn dropping_a_frame_layer_refreshes_the_page_copy_and_far_frame_videos_still_play() {
        let child = CHILD.replace("margin:10px 0 0 12px", "margin:3000px 0 0 12px");
        let html = page_with_frame("margin:8px 0 0 14px;width:120px;height:80px", &child, "", "");
        let (_, mut page) = frame_scene(&html, 1.0, 1, 0, NOTHING);
        let node = child_at(&mut page, 1).doc.element_by_id("v").unwrap();
        // A video far down a frame's own document is still handed pictures
        // (only the top-level page skips far videos), so it keeps playing.
        assert!(child_at(&mut page, 1).frame_depth != 0 && child_at(&mut page, 1).video_near_viewport(node));
        // Dropping a layer marks the picture copy as stale.
        let html = page_with_frame("margin:8px 0 0 14px;width:120px;height:80px", CHILD, "", "");
        let (_, mut page) = frame_scene(&html, 1.0, 1, 0, NOTHING);
        assert_eq!(page.video_planes_in_raster(view(), 1.0, 0.0).len(), 1);
        assert!(!page.has_video_resync());
        page.clear_video_layers();
        assert!(page.has_video_resync());
        assert_eq!(page.video_planes_in_raster(view(), 1.0, 0.0).len(), 1);
        assert!(!page.has_video_resync(), "a video that stays layered needs no refresh");
    }

    /// A frame raster repainted by damage (the video rectangle) holds the
    /// pixels of a full repaint at fractional device scales too.
    #[test]
    fn frame_raster_by_damage_matches_a_full_repaint_at_any_scale() {
        for scale in [1.0f32, 2.0, 2.75] {
            let html = page_with_frame("margin:8px 0 0 14px;width:120px;height:80px", CHILD, "<p>Text</p>", "<p>after</p>");
            let (engine, mut page) = frame_scene(&html, scale, 1, 0, NOTHING);
            let node = child_at(&mut page, 1).doc.element_by_id("v").unwrap();
            for phase in [37u8, 219, 91] {
                engine.replace_video_frame(child_at(&mut page, 1), node, 8, 6, picture(phase));
                page.frames.children[0].dirty = true;
                let rasters = page.incr.frame_rasters;
                engine.sync_dirty_frames(&mut page);
                engine.present(&mut page);
                assert_eq!(page.incr.frame_rasters, rasters + 1, "the frame was repainted (scale {scale})");
                let c = &page.frames.children[0];
                let image = c.image.clone().expect("frame raster");
                let child = c.page.as_deref().unwrap();
                let full = engine.render_frame(child, &child.display_list, c.size, c.backdrop);
                assert_eq!((image.width, image.height), (full.width, full.height), "scale {scale}");
                assert!(image.rgba == full.rgba, "damage raster differs from a full repaint at scale {scale}, phase {phase}");
            }
        }
    }

    /// Per-stage cost of one picture of a video in an iframe at a phone's
    /// device scale: the copy into the frame's page, the frame raster, the
    /// parent's display list and its damage repaint.
    /// `cargo test --release -p rabbithole-engine --lib frame_video_stage_costs -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn frame_video_stage_costs() {
        let scale: f32 = std::env::var("RH_BENCH_SCALE").ok().and_then(|s| s.parse().ok()).unwrap_or(2.75);
        let child = "<style>*{margin:0}body{background:#fff;font:14px sans-serif}video{display:block;margin:6px 0 0 20px;width:240px;height:135px}h3{padding:4px 20px}</style><h3>Clip title</h3><video id=v></video><p style='padding:4px 20px'>0:12 / 0:30 more text under the player</p>";
        let html = format!("<style>*{{margin:0}}iframe{{display:block;border:0;width:360px;height:220px;margin:40px 0 0 26px}}</style><p>Post text above the embed</p><iframe srcdoc=\"{}\"></iframe><p>More text below</p>", escape(child));
        let mut engine = Engine::new_bundled_fonts_only();
        engine.set_device_pixel_ratio(scale);
        let vp = crate::Viewport { width: 412.0, height: 800.0 };
        let mut page = engine.load_html(&html, rabbithole_net::Url::parse("https://example.test/").unwrap(), vp);
        for _ in 0..100 {
            engine.tick(&mut page);
            if page.frames.children.first().and_then(|c| c.page.as_deref()).is_some_and(|p| p.doc.element_by_id("v").is_some()) { break; }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let node = child_at(&mut page, 1).doc.element_by_id("v").expect("video");
        child_at(&mut page, 1).track_video(node, rabbithole_script::VideoReader::detached());
        let (w, h) = (640u32, 360u32);
        let pic = |phase: u32| -> Vec<u8> { (0..w * h).flat_map(|i| [(i.wrapping_mul(7) ^ phase) as u8, (i >> 3) as u8, phase as u8, 255]).collect() };
        engine.replace_video_frame(child_at(&mut page, 1), node, w, h, pic(0));
        let mut canvas = rabbithole_gfx::Canvas::new((412.0 * scale) as u32, (800.0 * scale) as u32);
        for _ in 0..3 { engine.sync_dirty_frames(&mut page); page.frames.children[0].dirty = true; engine.present(&mut page); }
        engine.mark_painted(&mut page, (0.0, 0.0));
        let mut t = [0f64; 5];
        let n = 60u32;
        let mut area = 0f64;
        for i in 1..=n {
            let a = std::time::Instant::now();
            let rgba = pic(i);
            engine.replace_video_frame(child_at(&mut page, 1), node, w, h, rgba);
            let b = std::time::Instant::now();
            page.frames.children[0].dirty = true;
            engine.sync_dirty_frames(&mut page);
            engine.paint_frames(&mut page);
            let c = std::time::Instant::now();
            engine.present(&mut page);
            let d = std::time::Instant::now();
            let damage = engine.paint_damage_since(&mut page, (0.0, 0.0));
            let regions: Vec<Rect> = match damage { Some(d) => d.iter().map(|r| Rect::new((r.x * scale).floor(), (r.y * scale).floor(), (r.w * scale).ceil() + 1.0, (r.h * scale).ceil() + 1.0)).collect(), None => vec![Rect::new(0.0, 0.0, canvas.width as f32, canvas.height as f32)] };
            area += regions.iter().map(|r| (r.w * r.h) as f64).sum::<f64>();
            canvas.push_transform([scale, 0.0, 0.0, scale, 0.0, 0.0]);
            for r in &regions {
                rabbithole_layout::paint::paint_items_region(&page.display_list.items, &mut canvas, &page.fonts, 0.0, 0.0, Rect::new(r.x / scale, r.y / scale, r.w / scale, r.h / scale), (0.0, 0.0));
            }
            canvas.pop_transform();
            engine.mark_painted(&mut page, (0.0, 0.0));
            let e = std::time::Instant::now();
            for (k, (x, y)) in [(a, b), (b, c), (c, d), (d, e)].iter().enumerate() { t[k] += (*y - *x).as_secs_f64() * 1000.0; }
            t[4] += (e - a).as_secs_f64() * 1000.0;
        }
        let m = |v: f64| v / n as f64;
        eprintln!("scale {scale}: copy {:.2} ms, frame sync {:.2} ms, present (frame raster + parent list) {:.2} ms, parent damage+paint {:.2} ms (avg area {:.0} px), total {:.2} ms/frame => {:.1} frames/s", m(t[0]), m(t[1]), m(t[2]), m(t[3]), area / n as f64, m(t[4]), 1000.0 / m(t[4]));
    }
}
