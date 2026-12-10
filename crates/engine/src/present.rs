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
use rabbithole_gfx::{FontContext, Image, Rect};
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
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum SvgRaster {
    /// [`rabbithole_svg::SvgTree::rasterize`] at this pixel size.
    Fixed(u32, u32),
    /// [`rabbithole_svg::SvgTree::rasterize_viewport`] for a viewport of
    /// this CSS size at this scale.
    Viewport(f32, f32, f32),
}

impl SvgRaster {
    /// The viewport the tree is built for (an image of its laid-out size).
    pub(crate) fn viewport(self) -> Option<(f32, f32)> {
        match self {
            SvgRaster::Viewport(w, h, _) => Some((w, h)),
            SvgRaster::Fixed(..) => None,
        }
    }
}

impl PendingSvg {
    pub(crate) fn new(node: NodeId, tree: Option<Arc<rabbithole_svg::SvgTree>>, kind: SvgRaster) -> PendingSvg {
        let (w, h) = match kind {
            SvgRaster::Fixed(w, h) => (w.max(1), h.max(1)),
            SvgRaster::Viewport(w, h, scale) => ((w * scale).round().max(1.0) as u32, (h * scale).round().max(1.0) as u32),
        };
        // Zeroed allocations are not touched until written.
        let placeholder = Arc::new(Image::new(w, h, vec![0; w as usize * h as usize * 4]));
        PendingSvg { node, placeholder, tree, kind }
    }

    /// Draw again over the raster `image` the root shows (same size).
    pub(crate) fn redraw(node: NodeId, image: Arc<Image>, kind: SvgRaster) -> PendingSvg {
        PendingSvg { node, placeholder: image, tree: None, kind }
    }

    fn raster(&self, tree: &rabbithole_svg::SvgTree, fonts: &FontContext) -> Image {
        match self.kind {
            SvgRaster::Fixed(w, h) => tree.rasterize(fonts, w, h),
            SvgRaster::Viewport(w, h, scale) => tree.rasterize_viewport(fonts, w, h, scale),
        }
    }

    /// The tree to rasterize: built now when the content changed.
    fn tree(&self, engine: &Engine, page: &Page) -> Option<Arc<rabbithole_svg::SvgTree>> {
        if let Some(tree) = &self.tree {
            return Some(tree.clone());
        }
        let filters = crate::svg_filters::Resolver::for_page(&engine.loader, page);
        crate::build_inline_svg(&page.doc, &page.styles, self.node, self.kind.viewport(), Some(&filters)).map(Arc::new)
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
    page.incr.canvas_drawn = true;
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
    timing: Option<rabbithole_script::FrameTiming>,
    /// The last frame handed to the embedder carries a layer for this video,
    /// so it shows new pictures without a page repaint.
    layered: Option<(u32, u32)>,
}

struct VideoGeometry {
    generation: u64,
    viewport: rabbithole_gfx::Rect,
    canvas_y: f32,
    scale: f32,
    size: (u32, u32),
    plane: Option<rabbithole_layout::paint::VideoPlane>,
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
    }

    pub(crate) fn track_video(&mut self, node: NodeId, reader: rabbithole_script::VideoReader) {
        if let Some(source) = self.video_sources.iter_mut().find(|s| s.node == node) {
            source.reader = reader;
        } else {
            self.video_sources.push(VideoSource { node, reader, geometry: None, timing: None, layered: None });
        }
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
        self.layout.near_scrollports(&self.doc, node, viewport, self.viewport.height)
    }

    /// Does the embedder composite pictures of this size for `node` itself?
    /// Then a new picture needs neither a copy into the page nor a repaint.
    pub fn video_layered(&self, node: NodeId, size: (u32, u32)) -> bool {
        rabbithole_script::perf::fast_path() && self.video_sources.iter().any(|s| s.node == node && s.layered == Some(size))
    }

    /// The frame being delivered has no video layers (they are off, or an
    /// overlay such as the inspector or find bar is painted over the page).
    pub fn clear_video_layers(&mut self) {
        for source in &mut self.video_sources { source.layered = None; }
    }

    /// Cache both eligible and obstructed geometry across picture-only
    /// replacements. Layout, display list rebuilds, scrolling and zoom
    /// invalidate it. Inner scroll translations rebuild the display list.
    pub fn video_planes(&mut self, viewport: rabbithole_gfx::Rect, scale: f32) -> Vec<VideoPlaneSource> {
        self.video_planes_in_raster(viewport, scale, viewport.y)
    }

    /// Use the backing canvas origin when an overscanned page is blitted at a rounded offset.
    /// Marks the returned videos as layered: the caller delivers them with the frame.
    pub fn video_planes_in_raster(&mut self, viewport: rabbithole_gfx::Rect, scale: f32, canvas_y: f32) -> Vec<VideoPlaneSource> {
        static DISABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *DISABLED.get_or_init(|| std::env::var("RH_MEDIA_DISABLE_VIDEO_LAYER").as_deref() == Ok("1")) { return Vec::new(); }
        let images = &self.images;
        self.video_sources.retain(|s| images.get(&s.node).is_some_and(|i| i.video_frame));
        // Without the fast path only a lone video gets a layer.
        let allow = rabbithole_script::perf::fast_path() || self.video_sources.len() == 1;
        let generation = self.incr.generation();
        let mut out = Vec::new();
        for source in &mut self.video_sources {
            source.layered = None;
            let Some(image) = self.images.get(&source.node) else { continue };
            let size = (image.width, image.height);
            let plane = match &source.geometry {
                Some(g) if g.generation == generation && g.viewport == viewport && g.canvas_y == canvas_y && g.scale == scale && g.size == size => g.plane.clone(),
                _ => {
                    let plane = if allow {
                        match rabbithole_layout::paint::video_plane_checked(&self.display_list, image, viewport, scale, &self.fonts, self.background, canvas_y) {
                            Ok(plane) => Some(plane),
                            Err(reason) => { rabbithole_script::perf::note_layer_reject(reason); None }
                        }
                    } else { rabbithole_script::perf::note_layer_reject("several-videos-no-fast-path"); None };
                    source.geometry = Some(VideoGeometry { generation, viewport, canvas_y, scale, size, plane: plane.clone() });
                    plane
                }
            };
            if let Some(plane) = plane {
                source.layered = Some(size);
                out.push((plane, source.reader.clone(), size));
            }
        }
        out
    }
}

impl Engine {
    pub(crate) fn replace_video_frame(&self, page: &mut Page, node: NodeId, width: u32, height: u32, rgba: Vec<u8>) {
        let mut image = Image::new(width, height, rgba);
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

    /// Bring everything painting `page` reads up to date: layout, the
    /// display list, inline SVG rasters and the rasters of child frames
    /// changed since they were last painted (recursively). Embedders call
    /// this before painting a page's display list themselves;
    /// [`Engine::render_damage`] and the other incremental paths call it.
    pub fn present(&self, page: &mut Page) {
        self.flush_display_list(page);
        if !page.incr.pending_svgs.is_empty() {
            match page.incr.present_area {
                None => self.raster_svgs(page, |_| true),
                Some(area) => {
                    // Placeholders outside the painted area stay pending.
                    let near: std::collections::HashSet<NodeId> = page.incr.pending_svgs.iter()
                        .filter(|p| page.layout.near_scrollports(&page.doc, p.node, area, 0.0)).map(|p| p.node).collect();
                    self.raster_svgs(page, |p| near.contains(&p.node));
                }
            }
        }
        if !page.incr.pending_canvases.is_empty() {
            self.take_canvases(page);
        }
        if crate::frames::frames_unpainted(page) {
            self.raster_frames(page, false);
        }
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
            let Some(tree) = p.tree(self, page) else { continue };
            if let Some(svg) = page.incr.svg_trees.get_mut(&p.node) {
                svg.tree = Some(tree.clone());
            }
            let img = Arc::new(p.raster(&tree, &page.fonts));
            page.incr.svg_rasters += 1;
            page.images.insert(p.node, img.clone());
            page.incr.image_replaced(p.node, &p.placeholder, &img);
            swaps.push((p.placeholder, img));
        }
        page.incr.pending_svgs = keep;
        if !swaps.is_empty() { page.invalidate_video_foreground(); }
        self.install_rasters(page, &swaps);
    }

    /// Install the pixels of the canvases drawn since the page was last
    /// presented.
    fn take_canvases(&self, page: &mut Page) {
        // (Scripts running: the surfaces are out of reach.)
        if page.script.host.is_none() {
            return;
        }
        let mut swaps: Vec<(Arc<Image>, Arc<Image>)> = Vec::new();
        for (node, surface) in std::mem::take(&mut page.incr.pending_canvases) {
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
    /// wait for [`Engine::present`] (the embedder did not call it), a copy
    /// showing them.
    pub(crate) fn display_list_to_paint<'a>(&self, page: &'a Page) -> Cow<'a, rabbithole_layout::DisplayList> {
        let mut swaps = self.frame_swaps(page);
        for p in &page.incr.pending_svgs {
            if p.shown(page) && p.visible(page) {
                if let Some(tree) = p.tree(self, page) {
                    swaps.push((p.placeholder.clone(), Arc::new(p.raster(&tree, &page.fonts))));
                }
            }
        }
        for &(node, surface) in &page.incr.pending_canvases {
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
        engine.replace_video_frame(&mut page, node, 2, 2, [255, 0, 0, 255].repeat(4));
        engine.restyle(&mut page);
        let mut canvas = rabbithole_gfx::Canvas::new(100, 100);
        engine.render_damage(&mut page, &mut canvas);
        assert_eq!(canvas.data[2020], 0xff0000);
        let generation = page.incr.generation();
        engine.replace_video_frame(&mut page, node, 2, 2, [0, 255, 0, 255].repeat(4));
        let damage = engine.render_damage(&mut page, &mut canvas);
        assert!(!damage.is_empty() && damage.iter().all(|r| r.w < 100.0 && r.h < 100.0));
        assert_eq!(canvas.data[2020], 0x00ff00);
        assert_eq!(page.incr.generation(), generation);
    }
}
