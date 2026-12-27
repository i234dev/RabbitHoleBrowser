//! Rastering one tile of a display list, and a whole area as a grid of
//! tiles. A tile is a window of integer device pixels on the surface a full
//! paint would draw: its canvas holds just that window, with the surface's
//! device transform shifted by the window's origin, so everything inside it
//! is drawn exactly where the full paint draws it.

use super::paint_items;
use crate::display_list::DisplayItem;
use rabbithole_gfx::{Canvas, Color, Rect, TextRaster};

/// The default tile edge, in device pixels.
pub const TILE_SIZE: u32 = 256;

/// CSS px added around a tile's own rectangle when items are culled against
/// it (antialiasing and glyph overhang).
pub const CULL_MARGIN: f32 = 2.0;

/// An integer device rectangle on the surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TileRect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

impl TileRect {
    pub fn new(x: i32, y: i32, w: u32, h: u32) -> TileRect {
        TileRect { x, y, w, h }
    }
}

/// How the surface the tiles belong to is painted.
#[derive(Debug, Clone, Copy)]
pub struct TileView {
    /// Device pixels per CSS px.
    pub scale: f32,
    /// The scroll offset in CSS px.
    pub scroll: (f32, f32),
    /// Where the viewport lies on the surface for `position: fixed` content
    /// (see `paint_with_fixed_origin`).
    pub fixed_origin: (f32, f32),
    /// Painted first over white (the page's background).
    pub background: Color,
    /// `Some(shift)`: the surface is a transparent layer (fixed, sticky or
    /// scrolling content over the page), not the page: its tiles come out as
    /// premultiplied ARGB, `shift` is the sub-pixel translation (device px)
    /// its items are painted with (a stuck sticky box, see
    /// `PageLayer::scrolling`), and `background` is not used.
    pub layer_shift: Option<(f32, f32)>,
}

impl TileView {
    pub fn new(scale: f32) -> TileView {
        TileView { scale, scroll: (0.0, 0.0), fixed_origin: (0.0, 0.0), background: Color::WHITE, layer_shift: None }
    }

    /// A transparent layer painted at `scale` (see [`TileView::layer_shift`]).
    pub fn layer(scale: f32, shift: (f32, f32)) -> TileView {
        TileView { layer_shift: Some(shift), ..TileView::new(scale) }
    }
}

/// The canvas of the surface (or of a tile at `origin`): cleared to white
/// with the page background over it.
fn base_canvas(w: u32, h: u32, origin: (i32, i32), background: Color) -> Canvas {
    let mut canvas = Canvas::new(w, h);
    canvas.origin = origin;
    canvas.clear(Color::WHITE);
    if background.a == 255 {
        canvas.fill_rect(Rect::new(0.0, 0.0, w as f32, h as f32), background);
    }
    canvas
}

/// Raster `tile` of the surface `items` paint (a balanced run of display
/// items, e.g. a layer of `DisplayList::layer_plan` or the whole list) into
/// its own canvas. Opaque output over `view.background`.
pub fn raster_tile(items: &[DisplayItem], tile: TileRect, view: &TileView, fonts: &dyn TextRaster) -> Canvas {
    raster_tile_with(items, None, tile, view, fonts)
}

/// [`raster_tile`] walking only the units of `items` that `index` (built
/// over `items`) says can reach the tile: the same pixels, with the cost of
/// the tile rather than of the whole list.
pub fn raster_tile_indexed(items: &[DisplayItem], index: &crate::item_index::ItemIndex, tile: TileRect, view: &TileView, fonts: &dyn TextRaster) -> Canvas {
    raster_tile_with(items, Some(index), tile, view, fonts)
}

fn raster_tile_with(items: &[DisplayItem], index: Option<&crate::item_index::ItemIndex>, tile: TileRect, view: &TileView, fonts: &dyn TextRaster) -> Canvas {
    if view.layer_shift.is_none() && index.map_or(true, |i| i.has_reach()) {
        // Backdrop filters and 3D groups read and paint beyond the tile:
        // raster a window that holds the ones it meets entirely, then crop.
        let reaches = super::reach::reaches(items, view.scale, view.scroll, view.fixed_origin);
        if let Some((x, y, w, h)) = super::reach::grown_window(((tile.x), tile.y, tile.w, tile.h), &reaches) {
            let big = raster_tile_plain(items, index, TileRect::new(x, y, w, h), view, fonts);
            let mut canvas = base_canvas(tile.w, tile.h, (tile.x, tile.y), view.background);
            for row in 0..tile.h as usize {
                let src = ((tile.y - y) as usize + row) * w as usize + (tile.x - x) as usize;
                canvas.data[row * tile.w as usize..(row + 1) * tile.w as usize].copy_from_slice(&big.data[src..src + tile.w as usize]);
            }
            return canvas;
        }
    }
    raster_tile_plain(items, index, tile, view, fonts)
}

fn raster_tile_plain(items: &[DisplayItem], index: Option<&crate::item_index::ItemIndex>, tile: TileRect, view: &TileView, fonts: &dyn TextRaster) -> Canvas {
    if view.layer_shift.is_some() {
        let mut canvas = Canvas::new(tile.w, tile.h);
        canvas.data = raster_layer_pixels(items, index, tile, view, fonts);
        return canvas;
    }
    let mut canvas = base_canvas(tile.w, tile.h, (tile.x, tile.y), view.background);
    let s = view.scale;
    canvas.push_surface_transform([s, 0.0, 0.0, s, 0.0, 0.0]);
    // The tile in CSS px, after the scroll translation the painter applies.
    let cull = Rect::new(
        tile.x as f32 / s - CULL_MARGIN,
        tile.y as f32 / s - CULL_MARGIN,
        tile.w as f32 / s + 2.0 * CULL_MARGIN,
        tile.h as f32 / s + 2.0 * CULL_MARGIN,
    );
    match index {
        Some(index) => super::paint_items_indexed(index, items, &mut canvas, fonts, view.scroll.0, view.scroll.1, cull, view.fixed_origin),
        None => paint_items(items, &mut canvas, fonts, view.scroll.0, view.scroll.1, cull, view.fixed_origin),
    }
    canvas.pop_transform();
    canvas
}

/// What a tile of a transparent layer holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayerTile {
    /// Nothing is drawn in it.
    Empty,
    /// One premultiplied ARGB colour all over.
    Solid(u32),
    /// Premultiplied ARGB pixels.
    Pixels(Vec<u32>),
}

impl LayerTile {
    /// Classify rastered pixels: nothing, one colour, or pixels.
    pub fn classify(pixels: Vec<u32>) -> LayerTile {
        match pixels.first() {
            None => LayerTile::Empty,
            Some(&p) if pixels.iter().all(|&q| q == p) => if p >> 24 == 0 { LayerTile::Empty } else { LayerTile::Solid(p) },
            _ => LayerTile::Pixels(pixels),
        }
    }
}

/// Does the layer's first drawn item paint every pixel of `tile` opaquely
/// (the viewport-sized, opaque rectangle a page wrapped in a fixed box
/// starts with)? Then nothing of what is below shows and one raster is the
/// tile. Only a first item that is a plain rectangle counts.
fn opaque_cover_tile(items: &[DisplayItem], tile: TileRect, view: &TileView) -> bool {
    let (rect, color, radius) = match items {
        [DisplayItem::PushFixed, DisplayItem::Rect { rect, color, radius }, ..] => (rect, color, radius),
        [DisplayItem::Rect { rect, color, radius }, ..] => (rect, color, radius),
        _ => return false,
    };
    let (s, (sx, sy)) = (view.scale, view.layer_shift.unwrap_or((0.0, 0.0)));
    color.a == 255 && *radius == 0.0
        && rect.x * s + sx <= tile.x as f32 && rect.y * s + sy <= tile.y as f32
        && (rect.x + rect.w) * s + sx >= (tile.x + tile.w as i32) as f32 && (rect.y + rect.h) * s + sy >= (tile.y + tile.h as i32) as f32
}

/// `tile` of a transparent layer in CSS px, with the room its drawing may need around it.
fn layer_cull(tile: TileRect, view: &TileView) -> Rect {
    let (s, shift) = (view.scale, view.layer_shift.unwrap_or((0.0, 0.0)));
    Rect::new(
        (tile.x as f32 - shift.0) / s - CULL_MARGIN,
        (tile.y as f32 - shift.1) / s - CULL_MARGIN,
        tile.w as f32 / s + 2.0 * CULL_MARGIN,
        tile.h as f32 / s + 2.0 * CULL_MARGIN,
    )
}

/// Can no item reach `tile` of a transparent layer? It is [`LayerTile::Empty`] then, and there is
/// no need to raster it and read its pixels to know.
pub fn layer_tile_is_blank(index: &crate::item_index::ItemIndex, tile: TileRect, view: &TileView) -> bool {
    index.query(layer_cull(tile, view), view.scroll, view.fixed_origin).is_empty()
}

/// The premultiplied ARGB pixels of `tile` of a transparent layer: the run
/// painted over black and over white, whose difference is the alpha. The
/// layer is `PageLayer::from_rows` per tile, which cuts the cost to the tiles
/// something is drawn in (and to one raster where an opaque rectangle covers
/// the tile). Tiles no item can reach are not painted at all.
pub(super) fn raster_layer_pixels(items: &[DisplayItem], index: Option<&crate::item_index::ItemIndex>, tile: TileRect, view: &TileView, fonts: &dyn TextRaster) -> Vec<u32> {
    let s = view.scale;
    let shift = view.layer_shift.unwrap_or((0.0, 0.0));
    let n = tile.w as usize * tile.h as usize;
    let cull = layer_cull(tile, view);
    if index.is_some_and(|ix| layer_tile_is_blank(ix, tile, view)) {
        return vec![0; n];
    }
    // The second raster reuses the image samples of the first.
    let _samples = rabbithole_gfx::canvas_ext::SampleReuse::begin();
    let paint = |backdrop: Color| -> Vec<u32> {
        let mut canvas = Canvas::new(tile.w, tile.h);
        canvas.origin = (tile.x, tile.y);
        canvas.clear(backdrop);
        canvas.push_surface_transform([s, 0.0, 0.0, s, shift.0, shift.1]);
        match index {
            Some(index) => super::paint_items_indexed(index, items, &mut canvas, fonts, view.scroll.0, view.scroll.1, cull, view.fixed_origin),
            None => paint_items(items, &mut canvas, fonts, view.scroll.0, view.scroll.1, cull, view.fixed_origin),
        }
        canvas.pop_transform();
        canvas.data
    };
    let mut black = paint(Color::BLACK);
    if opaque_cover_tile(items, tile, view) {
        for p in &mut black {
            *p = (*p & 0xffffff) | 0xff00_0000;
        }
        return black;
    }
    let white = paint(Color::WHITE);
    super::RasterForeground::from_backdrops(tile.w, black, white).0.pixels
}

/// A transparent layer's `w` x `h` window (`origin` on the surface the tiles
/// are laid out on; see [`TileView::layer_shift`]) rastered as a grid of
/// `tile_size` tiles and gathered into a [`PageLayer`](super::PageLayer) of
/// full-width bands, the way `PageLayer::fixed` and `PageLayer::scrolling`
/// make theirs in one piece.
#[allow(clippy::too_many_arguments)]
pub fn raster_layer_grid(items: &[DisplayItem], w: u32, h: u32, origin: (i32, i32), tile_size: u32, view: &TileView, fonts: &dyn TextRaster, motion: super::LayerMotion) -> super::PageLayer {
    let ts = tile_size.max(1) as i32;
    let index = crate::item_index::ItemIndex::build_items(items, &[]);
    let (col0, row0) = (origin.0.div_euclid(ts), origin.1.div_euclid(ts));
    let (col1, row1) = ((origin.0 + w as i32 - 1).div_euclid(ts), (origin.1 + h as i32 - 1).div_euclid(ts));
    let mut tiles: std::collections::HashMap<(i32, i32), LayerTile> = std::collections::HashMap::new();
    for row in row0..=row1 {
        for col in col0..=col1 {
            let px = raster_layer_pixels(items, Some(&index), TileRect::new(col * ts, row * ts, ts as u32, ts as u32), view, fonts);
            tiles.insert((col, row), LayerTile::classify(px));
        }
    }
    super::PageLayer::from_tile_rows(w, h, origin, ts as u32, motion, |c, r| match tiles.get(&(c, r)) {
        Some(LayerTile::Solid(p)) => super::TileRef::Solid(*p),
        Some(LayerTile::Pixels(px)) => super::TileRef::Pixels(px),
        _ => super::TileRef::Empty,
    })
}

/// The area `0, 0, width, height` painted as one canvas, the way a full
/// paint does it (the reference tiles are compared with).
pub fn raster_whole(items: &[DisplayItem], width: u32, height: u32, view: &TileView, fonts: &dyn TextRaster) -> Canvas {
    let mut canvas = base_canvas(width, height, (0, 0), view.background);
    let s = view.scale;
    if (s - 1.0).abs() > 1e-3 {
        canvas.push_transform([s, 0.0, 0.0, s, 0.0, 0.0]);
    }
    let all = Rect::new(0.0, 0.0, width as f32, height as f32);
    paint_items(items, &mut canvas, fonts, view.scroll.0, view.scroll.1, all, view.fixed_origin);
    canvas
}

/// The area `0, 0, width, height` rastered as a grid of `tile_size` tiles
/// (the last row and column are smaller) and stitched into one canvas.
pub fn raster_grid(items: &[DisplayItem], width: u32, height: u32, tile_size: u32, view: &TileView, fonts: &dyn TextRaster) -> Canvas {
    let mut out = Canvas::new(width, height);
    let ts = tile_size.max(1);
    let mut y = 0;
    while y < height {
        let h = ts.min(height - y);
        let mut x = 0;
        while x < width {
            let w = ts.min(width - x);
            let tile = raster_tile(items, TileRect::new(x as i32, y as i32, w, h), view, fonts);
            for row in 0..h as usize {
                let src = &tile.data[row * w as usize..(row + 1) * w as usize];
                let dst = (y as usize + row) * width as usize + x as usize;
                out.data[dst..dst + w as usize].copy_from_slice(src);
            }
            x += w;
        }
        y += h;
    }
    out
}

/// Where two canvases of one size differ.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PixelDiff {
    /// Differing pixels.
    pub pixels: u64,
    /// The largest difference of any channel.
    pub max_delta: u8,
    /// Bounding box of the differing pixels: (x0, y0, x1, y1), exclusive end.
    pub bounds: Option<(u32, u32, u32, u32)>,
    /// The first differing pixels (x, y, a, b), at most 16.
    pub samples: Vec<(u32, u32, u32, u32)>,
}

/// Compare two canvases of one size pixel by pixel.
pub fn compare(a: &Canvas, b: &Canvas) -> PixelDiff {
    assert_eq!((a.width, a.height), (b.width, b.height), "canvas sizes");
    let mut d = PixelDiff::default();
    let w = a.width as usize;
    for (i, (&p, &q)) in a.data.iter().zip(&b.data).enumerate() {
        let (p, q) = (p & 0xffffff, q & 0xffffff);
        if p == q {
            continue;
        }
        d.pixels += 1;
        for shift in [0, 8, 16] {
            let delta = ((p >> shift) & 255).abs_diff((q >> shift) & 255) as u8;
            d.max_delta = d.max_delta.max(delta);
        }
        let (x, y) = ((i % w) as u32, (i / w) as u32);
        d.bounds = Some(match d.bounds {
            None => (x, y, x + 1, y + 1),
            Some((x0, y0, x1, y1)) => (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1)),
        });
        if d.samples.len() < 16 {
            d.samples.push((x, y, p, q));
        }
    }
    d
}

/// The kinds of the display items whose painted bounds overlap the device
/// rectangle `r` (for naming what a difference is made of). Pushes, pops and
/// items without bounds are skipped; offsets are only followed for plain
/// translations.
pub fn item_kinds_in(items: &[DisplayItem], r: (u32, u32, u32, u32), view: &TileView) -> Vec<String> {
    let s = view.scale;
    let dev = Rect::new(r.0 as f32 / s - 1.0, r.1 as f32 / s - 1.0, (r.2 - r.0) as f32 / s + 2.0, (r.3 - r.1) as f32 / s + 2.0);
    let mut kinds: Vec<String> = Vec::new();
    // Items under a non-translation transform have no bounds on the surface
    // here: named with a `~` only when nothing else explains the difference.
    let mut loose: Vec<String> = Vec::new();
    let mut transformed = 0usize;
    for item in items {
        match item {
            DisplayItem::PushTransform(_) => {
                transformed += 1;
                continue;
            }
            DisplayItem::PopTransform => {
                transformed = transformed.saturating_sub(1);
                continue;
            }
            _ => {}
        }
        if matches!(item, DisplayItem::PushClip(_) | DisplayItem::PushClipRounded(..) | DisplayItem::PushClipPath { .. } | DisplayItem::PushLayer(_)) {
            continue;
        }
        let Some(b) = crate::damage::item_bounds(item) else { continue };
        let name = super::item_kind_name(item);
        if transformed > 0 {
            if !loose.contains(&name) {
                loose.push(name);
            }
            continue;
        }
        let b = b.translate(-view.scroll.0, -view.scroll.1);
        if !b.intersect(&dev).is_empty() && !kinds.contains(&name) {
            kinds.push(name);
        }
    }
    if kinds.is_empty() {
        kinds = loose.into_iter().map(|k| format!("~{k}")).collect();
    }
    kinds
}

/// The top-level items whose painted bounds contain the device pixel (`x`,
/// `y`), as the start of their `Debug` text (at most 6, for reports).
pub fn items_at(items: &[DisplayItem], x: u32, y: u32, view: &TileView) -> Vec<String> {
    let s = view.scale;
    let p = Rect::new(x as f32 / s + view.scroll.0, y as f32 / s + view.scroll.1, 1.0 / s, 1.0 / s);
    let mut out = Vec::new();
    let mut transformed = 0usize;
    for item in items {
        match item {
            DisplayItem::PushTransform(_) => transformed += 1,
            DisplayItem::PopTransform => transformed = transformed.saturating_sub(1),
            _ => {
                if transformed > 0 || matches!(item, DisplayItem::PushClip(_) | DisplayItem::PushClipRounded(..) | DisplayItem::PushClipPath { .. } | DisplayItem::PushLayer(_)) {
                    continue;
                }
                if let Some(b) = crate::damage::item_bounds(item) {
                    if !b.intersect(&p).is_empty() && out.len() < 6 {
                        out.push(super::debug_prefix(item, 150));
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::reach::needs_whole_paint_base;
    use rabbithole_gfx::{FontContext, FontId};
    use rabbithole_style::Shadow;

    fn text(x: f32, y: f32, shadows: Vec<Shadow>) -> DisplayItem {
        DisplayItem::Text {
            x, y, font: FontId(0), size: 16.0, color: Color::BLACK, text: "Shadow".into(), letter_spacing: 0.0, word_spacing: 0.0,
            shadows: shadows.into_boxed_slice(), stroke: None, small_caps: false, oblique: false,
        }
    }

    fn shadow(x: f32, y: f32, blur: f32) -> Shadow {
        Shadow { x, y, blur, spread: 0.0, color: Color::rgb(200, 0, 0), inset: false, wide: false }
    }

    fn inked(c: &Canvas) -> usize {
        c.data.iter().filter(|p| **p & 0xffffff != 0xffffff).count()
    }

    #[test]
    fn a_text_shadow_far_from_its_text_is_painted_in_the_tile_it_lands_in() {
        let fonts = FontContext::new();
        let view = TileView::new(1.0);
        // The run is 90 px above the tile, its shadow lands inside it. The
        // same for a shadow far to the left of a run to the right of the tile.
        for (items, name) in [
            (vec![text(10.0, -70.0, vec![shadow(0.0, 90.0, 0.0)])], "below"),
            (vec![text(10.0, -70.0, vec![shadow(0.0, 90.0, 4.0)])], "blurred"),
            (vec![text(150.0, 30.0, vec![shadow(-140.0, 0.0, 0.0)])], "left"),
        ] {
            let whole = raster_whole(&items, 64, 64, &view, &fonts);
            assert!(inked(&whole) > 0, "{name}: the shadow shows in the whole paint");
            let tile = raster_tile(&items, TileRect::new(0, 0, 64, 64), &view, &fonts);
            assert_eq!(compare(&whole, &tile), PixelDiff::default(), "{name}");
        }
    }

    #[test]
    fn text_outlines_cross_tile_edges_even_when_the_fill_is_outside() {
        let fonts = FontContext::new();
        let mut item = text(37.25, 29.5, vec![]);
        let DisplayItem::Text { stroke, color, .. } = &mut item else { unreachable!() };
        *color = Color::TRANSPARENT;
        *stroke = Some(crate::tree::GlyphStroke { width: 16.0, color: Color::BLACK, first: false });
        let items = [item];
        for scale in [1.0, 1.5, 2.625] {
            let view = TileView::new(scale);
            let whole = raster_whole(&items, 240, 150, &view, &fonts);
            let tiled = raster_grid(&items, 240, 150, 32, &view, &fonts);
            assert!(inked(&whole) > 0);
            assert_eq!(compare(&whole, &tiled), PixelDiff::default(), "scale {scale}");
        }
    }

    #[test]
    fn a_grid_of_tiles_equals_the_whole_paint_at_fractional_scales() {
        let fonts = FontContext::new();
        let items = vec![
            DisplayItem::Rect { rect: Rect::new(3.3, 4.7, 90.0, 40.0), color: Color::rgb(30, 90, 200), radius: 6.0 },
            text(12.4, 30.3, vec![shadow(2.0, 2.0, 3.0)]),
            text(40.6, 70.1, Vec::new()),
        ];
        for scale in [1.0, 1.5, 2.625, 3.0] {
            let view = TileView::new(scale);
            let (w, h) = ((100.0 * scale) as u32, (90.0 * scale) as u32);
            let whole = raster_whole(&items, w, h, &view, &fonts);
            for tile in [16, 37, 64] {
                let grid = raster_grid(&items, w, h, tile, &view, &fonts);
                assert_eq!(compare(&whole, &grid), PixelDiff::default(), "scale {scale}, tile {tile}");
            }
        }
    }

    #[test]
    fn a_blur_group_tiles_like_the_whole_paint_at_every_scale() {
        let fonts = FontContext::new();
        let mut failed: Vec<String> = Vec::new();
        for (sigma, scale) in [(12.0, 2.625), (12.0, 3.0), (24.0, 2.625), (40.0, 3.0), (8.0, 1.5), (30.0, 1.0)] {
            let inner = vec![
                DisplayItem::Rect { rect: Rect::new(60.4, 50.7, 70.0, 60.0), color: Color::rgb(220, 60, 40), radius: 0.0 },
                DisplayItem::Rect { rect: Rect::new(80.0, 70.0, 20.3, 20.3), color: Color::rgb(0, 0, 60), radius: 0.0 },
            ];
            let items = vec![DisplayItem::Filtered {
                // As layout makes it: the painted box grown by the blur's spread.
                bounds: Rect::new(60.0 - 3.0 * sigma, 50.0 - 3.0 * sigma, 71.0 + 6.0 * sigma, 61.0 + 6.0 * sigma),
                filters: vec![rabbithole_style::FilterOp::Blur(sigma)],
                items: inner,
                svg: None,
            }];
            let view = TileView::new(scale);
            let (w, h) = ((220.0 * scale) as u32, (190.0 * scale) as u32);
            let whole = raster_whole(&items, w, h, &view, &fonts);
            for tile in [37, 64, 100, 256] {
                let grid = raster_grid(&items, w, h, tile, &view, &fonts);
                let d = compare(&whole, &grid);
                if d != PixelDiff::default() {
                    failed.push(format!("blur {sigma}, scale {scale}, tile {tile}: {} px, delta {}, bounds {:?}", d.pixels, d.max_delta, d.bounds));
                }
            }
        }
        assert!(failed.is_empty(), "{}", failed.join("\n"));
    }

    #[test]
    fn rotated_and_clipped_paths_tile_like_the_whole_paint() {
        use crate::clip_path::PaintClip;
        use rabbithole_gfx::path::{ellipse_path, rect_path};
        use rabbithole_gfx::raster::ClipShape;
        use rabbithole_gfx::{FillRule, Point};
        let fonts = FontContext::new();
        let rotate = |deg: f32, cx: f32, cy: f32| {
            let (s, c) = deg.to_radians().sin_cos();
            [c, s, -s, c, cx - c * cx + s * cy, cy - s * cx - c * cy]
        };
        let cases: Vec<(&str, Vec<DisplayItem>)> = vec![
            ("rotated", vec![
                DisplayItem::PushTransform(rotate(23.0, 110.0, 95.0)),
                DisplayItem::Rect { rect: Rect::new(40.3, 50.7, 140.0, 90.0), color: Color::rgb(30, 90, 200), radius: 9.0 },
                text(60.2, 100.3, Vec::new()),
                DisplayItem::PopTransform,
            ]),
            ("compound clip", vec![
                DisplayItem::PushClipPath {
                    bounds: Rect::new(20.2, 20.3, 180.0, 150.0),
                    clip: PaintClip::Svg(std::sync::Arc::new(ClipShape::Intersect(Box::new((
                        ClipShape::Union([72.0, 152.0].map(|x| ClipShape::Path(
                            ellipse_path(Point::new(x, 95.1), 50.2, 71.9).into(), rabbithole_gfx::IDENTITY, FillRule::NonZero,
                        )).into()),
                        ClipShape::Path(rect_path(Rect::new(0.0, 0.0, 150.0, 110.0)).into(), rotate(13.0, 0.0, 0.0), FillRule::EvenOdd),
                    ))))),
                    anchor: Point::new(20.2, 20.3),
                },
                DisplayItem::Rect { rect: Rect::new(10.0, 10.0, 200.0, 170.0), color: Color::rgb(200, 40, 40), radius: 0.0 },
                DisplayItem::PopClip,
            ]),
            ("circle clip", vec![
                DisplayItem::PushClipPath {
                    bounds: Rect::new(20.0, 20.0, 180.0, 150.0),
                    clip: PaintClip::path(ellipse_path(Point::new(110.3, 95.1), 83.7, 71.9), FillRule::NonZero, None),
                    anchor: Point::new(20.0, 20.0),
                },
                DisplayItem::Rect { rect: Rect::new(10.0, 10.0, 200.0, 170.0), color: Color::rgb(200, 40, 40), radius: 0.0 },
                DisplayItem::PopClip,
            ]),
        ];
        for (name, items) in cases {
            for scale in [1.0, 1.5, 2.625, 3.0] {
                let view = TileView::new(scale);
                let (w, h) = ((220.0 * scale) as u32, (190.0 * scale) as u32);
                let whole = raster_whole(&items, w, h, &view, &fonts);
                assert!(inked(&whole) > 0, "{name}");
                for tile in [37, 64, 100, 256] {
                    let grid = raster_grid(&items, w, h, tile, &view, &fonts);
                    let d = compare(&whole, &grid);
                    assert_eq!(d, PixelDiff::default(), "{name}, scale {scale}, tile {tile}: {} px, delta {}", d.pixels, d.max_delta);
                }
            }
        }
    }

    /// Busy content under the effects: stripes, blocks and text.
    fn busy_backdrop() -> Vec<DisplayItem> {
        let mut items = Vec::new();
        for i in 0..24 {
            let x = 4.0 + i as f32 * 9.25;
            items.push(DisplayItem::Rect { rect: Rect::new(x, 3.25, 4.5, 180.0), color: Color::rgb((i * 40 % 256) as u8, (255 - i * 9) as u8, (i * 17 % 256) as u8), radius: 0.0 });
        }
        for j in 0..9 {
            items.push(DisplayItem::Rect { rect: Rect::new(2.0, 8.25 + j as f32 * 21.75, 216.0, 5.5), color: Color::rgb(20, (j * 28) as u8, 200), radius: 0.0 });
        }
        items.push(text(31.25, 70.25, Vec::new()));
        items.push(text(120.75, 128.5, Vec::new()));
        items
    }

    fn backdrop(rect: Rect, radius: f32, filters: Vec<rabbithole_style::FilterOp>) -> DisplayItem {
        DisplayItem::BackdropFilter { rect, radii: [(radius, radius); 4], filters, svg: None }
    }

    /// Every case against the whole paint, at several scales and tile sizes;
    /// the failures named. `effect` names what must differ from the paint
    /// without the effect (the case is not vacuous).
    fn tiles_like_whole(cases: Vec<(String, Vec<DisplayItem>)>, scales: &[f32], tiles: &[u32]) {
        let fonts = FontContext::new();
        let mut failed: Vec<String> = Vec::new();
        for (name, items) in cases {
            for &scale in scales {
                let view = TileView::new(scale);
                let (w, h) = ((220.0 * scale) as u32, (190.0 * scale) as u32);
                let whole = raster_whole(&items, w, h, &view, &fonts);
                let without: Vec<DisplayItem> = items.iter().filter(|i| !matches!(i, DisplayItem::BackdropFilter { .. })).cloned().collect();
                if !items.iter().any(|i| matches!(i, DisplayItem::BackdropFilter { .. })) || compare(&whole, &raster_whole(&without, w, h, &view, &fonts)) == PixelDiff::default() {
                    // 3D cases have no backdrop to remove: they only need ink.
                    assert!(inked(&whole) > 0, "{name}: nothing painted");
                }
                for &tile in tiles {
                    let grid = raster_grid(&items, w, h, tile, &view, &fonts);
                    let d = compare(&whole, &grid);
                    if d != PixelDiff::default() {
                        failed.push(format!("{name}, scale {scale}, tile {tile}: {} px, delta {}, bounds {:?}, samples {:x?}", d.pixels, d.max_delta, d.bounds, &d.samples[..d.samples.len().min(3)]));
                    }
                }
            }
        }
        assert!(failed.is_empty(), "{}", failed.join("\n"));
    }

    const SCALES: [f32; 4] = [1.0, 1.5, 2.625, 3.0];
    const TILE_SIZES: [u32; 4] = [37, 64, 100, 256];

    #[test]
    fn a_backdrop_filter_tiles_like_the_whole_paint() {
        use rabbithole_style::FilterOp as F;
        let mut cases: Vec<(String, Vec<DisplayItem>)> = Vec::new();
        cases.push(("no effect".into(), busy_backdrop()));
        for sigma in [0.5, 2.0, 6.0, 12.0, 25.0] {
            for radius in [0.0, 14.0] {
                let mut items = busy_backdrop();
                items.push(backdrop(Rect::new(41.25, 36.75, 113.5, 91.25), radius, vec![F::Blur(sigma)]));
                items.push(DisplayItem::Rect { rect: Rect::new(60.0, 60.0, 40.0, 20.0), color: Color::rgba(255, 255, 255, 90), radius: 0.0 });
                cases.push((format!("blur {sigma} radius {radius}"), items));
            }
        }
        let mut items = busy_backdrop();
        items.push(backdrop(Rect::new(30.0, 20.0, 150.0, 110.0), 10.0, vec![F::Blur(8.0), F::Saturate(1.8), F::Brightness(1.1)]));
        cases.push(("blur and saturate".into(), items));
        let mut items = busy_backdrop();
        items.push(backdrop(Rect::new(30.0, 20.0, 150.0, 110.0), 0.0, vec![F::Grayscale(1.0), F::Contrast(1.3)]));
        cases.push(("pixel filters".into(), items));
        // A box at the surface's edges.
        let mut items = busy_backdrop();
        items.push(backdrop(Rect::new(0.0, 0.0, 70.0, 40.0), 0.0, vec![F::Blur(6.0)]));
        items.push(backdrop(Rect::new(146.0, 146.0, 70.0, 40.0), 0.0, vec![F::Blur(6.0)]));
        cases.push(("at the corners".into(), items));
        // Two boxes whose backdrops overlap: the second reads the first.
        let mut items = busy_backdrop();
        items.push(backdrop(Rect::new(20.5, 20.5, 90.0, 80.0), 0.0, vec![F::Blur(5.0)]));
        items.push(backdrop(Rect::new(70.25, 60.25, 120.0, 100.0), 8.0, vec![F::Blur(9.0)]));
        cases.push(("chained".into(), items));
        // Under a translation and a rotation, in a fixed group.
        let mut items = busy_backdrop();
        items.push(DisplayItem::PushTransform([1.0, 0.0, 0.0, 1.0, 13.3, 9.9]));
        items.push(backdrop(Rect::new(10.0, 10.0, 100.0, 70.0), 6.0, vec![F::Blur(7.0)]));
        items.push(DisplayItem::PopTransform);
        items.push(DisplayItem::PushTransform([0.94, 0.34, -0.34, 0.94, 50.0, 0.0]));
        items.push(backdrop(Rect::new(30.0, 60.0, 80.0, 60.0), 0.0, vec![F::Blur(5.0)]));
        items.push(DisplayItem::PopTransform);
        cases.push(("translated and rotated".into(), items));
        let mut items = busy_backdrop();
        items.push(DisplayItem::PushFixed);
        items.push(backdrop(Rect::new(0.0, 0.0, 216.0, 46.25), 0.0, vec![F::Blur(10.0)]));
        items.push(DisplayItem::PopFixed);
        cases.push(("fixed bar".into(), items));
        tiles_like_whole(cases, &SCALES, &TILE_SIZES);
    }

    #[test]
    fn a_backdrop_filter_inside_groups_tiles_like_the_whole_paint() {
        use rabbithole_style::FilterOp as F;
        let mut cases: Vec<(String, Vec<DisplayItem>)> = Vec::new();
        let card = |bounds: Rect, filters: Vec<F>, blur: f32| {
            let mut items = busy_backdrop();
            items.push(DisplayItem::Filtered {
                bounds,
                filters,
                items: vec![
                    DisplayItem::Rect { rect: Rect::new(50.0, 40.0, 120.0, 100.0), color: Color::rgb(240, 200, 60), radius: 0.0 },
                    backdrop(Rect::new(70.5, 55.25, 90.0, 70.0), 12.0, vec![F::Blur(blur)]),
                    text(80.0, 90.0, Vec::new()),
                ],
                svg: None,
            });
            items
        };
        cases.push(("in opacity".into(), card(Rect::new(40.0, 30.0, 140.0, 120.0), vec![F::Opacity(0.7)], 6.0)));
        cases.push(("in a blur group".into(), card(Rect::new(10.0, 0.0, 200.0, 190.0), vec![F::Blur(3.0)], 6.0)));
        cases.push(("in a wide blur group".into(), card(Rect::new(0.0, 0.0, 220.0, 190.0), vec![F::Blur(14.0)], 10.0)));
        let mut items = busy_backdrop();
        items.push(DisplayItem::Isolated { bounds: Rect::new(30.0, 20.0, 160.0, 140.0), items: vec![
            DisplayItem::Rect { rect: Rect::new(40.0, 30.0, 100.0, 90.0), color: Color::rgb(30, 200, 90), radius: 0.0 },
            backdrop(Rect::new(60.25, 50.25, 100.0, 80.0), 0.0, vec![F::Blur(4.0)]),
        ] });
        cases.push(("isolated".into(), items));
        let mut items = busy_backdrop();
        items.push(DisplayItem::Blended { bounds: Rect::new(30.0, 20.0, 160.0, 140.0), mode: 1, opacity: 0.8, items: vec![
            DisplayItem::Rect { rect: Rect::new(40.0, 30.0, 100.0, 90.0), color: Color::rgb(230, 30, 90), radius: 0.0 },
            backdrop(Rect::new(60.25, 50.25, 100.0, 80.0), 0.0, vec![F::Blur(4.0)]),
        ] });
        cases.push(("blended".into(), items));
        tiles_like_whole(cases, &[1.0, 2.625], &[37, 100, 256]);
    }

    fn group3d(matrix: rabbithole_gfx::mat4::Mat4, preserve: bool, items: Vec<DisplayItem>) -> DisplayItem {
        DisplayItem::Transform3d(Box::new(crate::display_list::Group3d { matrix, backface_hidden: false, preserve, blend: 0, items }))
    }

    /// `matrix` applied about the centre (cx, cy) of the box, after `perspective`.
    fn about(cx: f32, cy: f32, perspective: Option<f32>, m: rabbithole_gfx::mat4::Mat4) -> rabbithole_gfx::mat4::Mat4 {
        use rabbithole_gfx::mat4::{mul, perspective as p, translate};
        mul(&translate(cx, cy, 0.0), &mul(&p(perspective), &mul(&m, &translate(-cx, -cy, 0.0))))
    }

    fn card_items() -> Vec<DisplayItem> {
        vec![
            DisplayItem::Rect { rect: Rect::new(50.25, 40.75, 120.0, 90.0), color: Color::rgb(240, 120, 60), radius: 8.0 },
            DisplayItem::Rect { rect: Rect::new(60.0, 50.0, 30.0, 20.0), color: Color::rgb(20, 60, 200), radius: 0.0 },
            text(64.25, 104.5, Vec::new()),
        ]
    }

    #[test]
    fn a_3d_transform_tiles_like_the_whole_paint() {
        use rabbithole_gfx::mat4::{mul, rotate, translate};
        let (cx, cy) = (110.0, 85.0);
        let mut cases: Vec<(String, Vec<DisplayItem>)> = Vec::new();
        let mut put = |name: &str, m| {
            let mut items = busy_backdrop();
            items.push(group3d(m, false, card_items()));
            cases.push((name.to_string(), items));
        };
        put("translate3d", translate(10.5, 7.3, 30.0));
        put("translate3d with perspective", about(cx, cy, Some(400.0), translate(10.5, 7.3, 60.0)));
        put("rotateX", about(cx, cy, Some(500.0), rotate(1.0, 0.0, 0.0, 0.6)));
        put("rotateY", about(cx, cy, Some(300.0), rotate(0.0, 1.0, 0.0, -0.7)));
        put("rotateZ", about(cx, cy, None, rotate(0.0, 0.0, 1.0, 0.4)));
        put("rotate3d", about(cx, cy, Some(450.0), mul(&translate(6.0, -4.0, 20.0), &rotate(1.0, 1.0, 0.3, 0.5))));
        put("scale3d", about(cx, cy, Some(600.0), rabbithole_gfx::mat4::scale(1.2, 0.8, 1.0)));
        // Preserve-3d: two planes crossing.
        let mut items = busy_backdrop();
        items.push(group3d(about(cx, cy, Some(500.0), rotate(0.0, 1.0, 0.0, 0.5)), true, {
            let mut v = card_items();
            v.push(group3d(rotate(1.0, 0.0, 0.0, 0.7), true, vec![DisplayItem::Rect { rect: Rect::new(70.0, 30.0, 80.0, 110.0), color: Color::rgb(30, 160, 80), radius: 0.0 }]));
            v
        }));
        cases.push(("preserve-3d".into(), items));
        // A backdrop filter inside the plane, and a group inside a clip.
        let mut items = busy_backdrop();
        let mut inner = card_items();
        inner.push(backdrop(Rect::new(60.0, 60.0, 90.0, 60.0), 6.0, vec![rabbithole_style::FilterOp::Blur(4.0)]));
        items.push(group3d(about(cx, cy, Some(500.0), rotate(1.0, 0.0, 0.0, 0.5)), false, inner));
        cases.push(("backdrop in the plane".into(), items));
        let mut items = busy_backdrop();
        items.push(DisplayItem::PushClip(Rect::new(20.5, 25.5, 170.0, 120.0)));
        items.push(group3d(about(cx, cy, Some(400.0), rotate(0.0, 1.0, 0.0, 0.5)), false, card_items()));
        items.push(DisplayItem::PopClip);
        cases.push(("in a clip".into(), items));
        tiles_like_whole(cases, &SCALES, &TILE_SIZES);
    }

    #[test]
    fn needs_whole_paint_base_keeps_only_what_tiles_cannot_repeat() {
        use rabbithole_style::FilterOp as F;
        assert!(!needs_whole_paint_base(&busy_backdrop()));
        let mut small = busy_backdrop();
        small.push(backdrop(Rect::new(40.0, 40.0, 200.0, 100.0), 4.0, vec![F::Blur(8.0)]));
        small.push(group3d(about(100.0, 100.0, Some(500.0), rabbithole_gfx::mat4::rotate(1.0, 0.0, 0.0, 0.5)), false, card_items()));
        assert!(!needs_whole_paint_base(&small), "a card and a 3D plane are tiled");
        let mut big = busy_backdrop();
        big.push(backdrop(Rect::new(0.0, 0.0, 1200.0, 900.0), 0.0, vec![F::Blur(8.0)]));
        assert!(needs_whole_paint_base(&big), "a page-sized backdrop is painted whole");
    }
}

/// Does the page use something a tile cannot draw alone (it reads the pixels
/// around it, or composites planes as a whole)? Such pages are painted whole.
pub fn needs_whole_paint(items: &[DisplayItem]) -> bool {
    use DisplayItem as D;
    items.iter().any(|it| match it {
        D::BackdropFilter { .. } | D::Transform3d(_) => true,
        D::Filtered { items, .. } | D::Isolated { items, .. } | D::Blended { items, .. } | D::LayerMask(items) => needs_whole_paint(items),
        D::MaskComposite(parts) => parts.iter().any(|(items, ..)| needs_whole_paint(items)),
        _ => false,
    })
}
