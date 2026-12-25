//! Tiled versus whole-surface painting of a loaded page: the golden check of
//! the tile rasterizer. The page's display list is painted once the way a
//! full paint does ([`Engine::render_scaled`]) and once as a grid of tiles
//! ([`rabbithole_layout::paint::raster_grid`]); the two must be identical.

use crate::{Engine, Page};
use rabbithole_gfx::Canvas;
use rabbithole_layout::paint::{needs_whole_paint_base, compare, item_kinds_in, items_at, raster_grid, PixelDiff, TileView, TILE_SIZE};

/// The result for one page at one scale.
#[derive(Debug, Clone)]
pub struct GoldenResult {
    pub scale: f32,
    /// Size of the compared surface in device pixels.
    pub width: u32,
    pub height: u32,
    pub tiles: (u32, u32),
    pub diff: PixelDiff,
    /// Kinds of the display items overlapping the first differing pixels.
    pub kinds: Vec<String>,
    /// For the first differing pixels: (x, y, whole, tiled) and the items at it.
    pub details: Vec<String>,
    /// The app paints this page whole (a backdrop or a 3D plane): the tiled
    /// side is the whole paint, as in the app.
    pub whole_fallback: bool,
}

impl GoldenResult {
    pub fn identical(&self) -> bool {
        self.diff.pixels == 0
    }
}

/// Paint the page's display list over `viewport width` by `min(document
/// height, max_height)` CSS px at `scale` untiled and tiled (`tile` device px
/// tiles) and compare.
pub fn compare_page(engine: &Engine, page: &Page, scale: f32, max_height: f32, tile: u32) -> GoldenResult {
    let css_w = page.viewport.width.max(1.0);
    let css_h = page.layout.height.max(1.0).min(max_height).max(1.0);
    let (w, h) = ((css_w * scale).ceil() as u32, (css_h * scale).ceil() as u32);
    let mut whole = Canvas::new(w, h);
    engine.render_scaled(page, &mut whole, 0.0, 0.0, scale);
    let list = engine.display_list_to_paint(page, None);
    let view = TileView { scale, scroll: (0.0, 0.0), fixed_origin: (0.0, 0.0), background: page.background, layer_shift: None };
    let whole_fallback = needs_whole_paint_base(&list.items);
    let tiled = if whole_fallback {
        let mut again = Canvas::new(w, h);
        engine.render_scaled(page, &mut again, 0.0, 0.0, scale);
        again
    } else {
        raster_grid(&list.items, w, h, tile, &view, &page.fonts)
    };
    let diff = compare(&whole, &tiled);
    // What the first differing pixels are made of.
    let mut kinds: Vec<String> = Vec::new();
    for &(x, y, _, _) in &diff.samples {
        for k in item_kinds_in(&list.items, (x, y, x + 1, y + 1), &view) {
            if !kinds.contains(&k) {
                kinds.push(k);
            }
        }
    }
    let details = diff.samples.iter().take(4).map(|&(x, y, a, b)| format!("({x},{y}) {a:06x}/{b:06x}: {}", items_at(&list.items, x, y, &view).join(" | "))).collect();
    GoldenResult { scale, width: w, height: h, tiles: (w.div_ceil(tile), h.div_ceil(tile)), diff, kinds, details, whole_fallback }
}

/// [`compare_page`] with the default tile size.
pub fn compare_page_default(engine: &Engine, page: &Page, scale: f32, max_height: f32) -> GoldenResult {
    compare_page(engine, page, scale, max_height, TILE_SIZE)
}

/// One layer of a page's layer plan, painted the old way and as tiles.
#[derive(Debug, Clone)]
pub struct LayerGoldenResult {
    /// The plan's name for the run: `Fixed`, `Sticky(0)`, `Scroll`.
    pub kind: String,
    pub scale: f32,
    /// Size of the compared surface in device pixels.
    pub width: u32,
    pub height: u32,
    /// Ink rows of the old layer and of the tiled one (device px).
    pub ink: (usize, usize),
    pub diff: PixelDiff,
}

impl LayerGoldenResult {
    pub fn identical(&self) -> bool {
        self.diff.pixels == 0
    }
}

/// The runs of the page's layer plan, each painted by `PageLayer::fixed` or
/// `PageLayer::scrolling` and as a grid of `tile` px tiles
/// ([`rabbithole_layout::paint::raster_layer_grid`]), both composited over
/// the same patterned canvas (so alpha, not just ink, is compared) at the
/// page's scroll of (0, 0). `None` when the page has no layer plan (nothing
/// fixed or sticky, or a nested one).
pub fn compare_layers(engine: &Engine, page: &Page, scale: f32, max_height: f32, tile: u32) -> Option<Vec<LayerGoldenResult>> {
    use rabbithole_layout::display_list::LayerKind;
    use rabbithole_layout::paint::{raster_layer_grid, sticky_shift, LayerMotion, PageLayer, TileView};
    let list = engine.display_list_to_paint(page, None);
    let plan = list.layer_plan().ok()?;
    let (vw, vh) = (page.viewport.width.max(1.0), page.viewport.height.max(1.0));
    let (vdw, vdh) = ((vw * scale).ceil() as u32, (vh * scale).ceil() as u32);
    let (cw, ch) = (vdw, ((page.layout.height.max(vh).min(max_height) * scale).ceil() as u32).max(vdh));
    // Something to composite over: a diagonal ramp with a coarse checker.
    let backdrop = |w: u32, h: u32| {
        let mut c = Canvas::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let v = ((x * 3 + y * 5) % 256) as u32;
                let chk = if ((x / 16) + (y / 16)) % 2 == 0 { 40 } else { 0 };
                c.data[(y * w + x) as usize] = (((v + chk).min(255)) << 16) | (((255 - v) as u32) << 8) | ((v / 2 + chk).min(255));
            }
        }
        c
    };
    let mut out = Vec::new();
    for (kind, range) in &plan.layers {
        let items = &list.items[range.clone()];
        let (name, motion, (w, h)) = match kind {
            LayerKind::Fixed => ("Fixed".to_string(), LayerMotion::Fixed, (vdw, vdh)),
            LayerKind::Scroll => ("Scroll".to_string(), LayerMotion::Scroll, (cw, ch)),
            LayerKind::Sticky(n) => (
                format!("Sticky({n})"),
                LayerMotion::Sticky { patch: list.sticky[*n], viewport: (vw, vh), at: (0.0, 0.0) },
                (cw, ch),
            ),
            // Backdrop runs are painted the old way.
            _ => continue,
        };
        let old = match motion {
            LayerMotion::Fixed => PageLayer::fixed(items, w, h, scale, &page.fonts),
            _ => PageLayer::scrolling(items, w, h, scale, &page.fonts, (0.0, 0.0), (0.0, 0.0), motion),
        };
        let view = TileView::layer(scale, sticky_shift(motion, (0.0, 0.0), scale));
        let new = raster_layer_grid(items, w, h, (0, 0), tile, &view, &page.fonts, motion);
        let (mut a, mut b) = (backdrop(w, h), backdrop(w, h));
        let area = rabbithole_gfx::Rect::new(0.0, 0.0, w as f32, h as f32);
        old.paint(&mut a, area, (0.0, 0.0));
        new.paint(&mut b, area, (0.0, 0.0));
        let rows = |l: &PageLayer| l.ink_rows().iter().map(|(a, b)| (b - a) as usize).sum::<usize>();
        out.push(LayerGoldenResult { kind: name, scale, width: w, height: h, ink: (rows(&old), rows(&new)), diff: compare(&a, &b) });
    }
    Some(out)
}
