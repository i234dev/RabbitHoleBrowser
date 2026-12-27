//! The sharp picture of a zoomed page (pinch zoom).
//!
//! A frame shows the layout viewport at the page's own scale, and the window
//! magnifies it: at once, but blurred. Once the fingers rest the frame carries
//! one layer more ([`TileLayerKind::Detail`]): the part of the page that is on
//! screen, rastered at the zoomed scale, drawn over the magnified picture.
//! Its size is the screen's (and a ring around it), whatever the zoom, so
//! memory does not grow with it.
//!
//! It is painted from the whole display list at the page scroll of the frame,
//! fixed and sticky boxes included, in the same tiles as the page's base
//! layer, on a grid of its own. A change of the page rasters the tiles its
//! damage touches; moving over the page, those that come into view.

use super::tiles::{detail_scale_valid, LayerInfo, TileBuf, TileData, TileKey, TileLayerKind, TileUpdate, TiledFrame, LayerTree, TILE_PIXELS};
use super::Frame;
use rabbithole_engine::gfx::{Canvas, Color, FontContext, Rect};
use rabbithole_engine::layout::paint::parallel::{raster_tiles, TileJob, TileSource};
use rabbithole_engine::layout::paint::pool::{Priority, RasterPool};
use rabbithole_engine::layout::paint::{grown_window, has_reach, raster_tile_indexed, reaches, TileRect, TileView, TILE_SIZE};
use rabbithole_engine::layout::{hold_groups_moved, items_damage, DisplayItem, DisplayList, ItemIndex};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

const TS: i32 = TILE_SIZE as i32;
/// Device px around the screen that are painted once the page is quiet, so
/// that a short move over it shows nothing blurred.
const RING: i32 = 192;
/// Device px added around damage (antialiasing, glyph overhang).
const DAMAGE_MARGIN: f32 = 2.0;
/// Grid coordinates stay below what a frame may name: the grid starts over
/// every this many tiles down the page.
const SPAN: i32 = 2048;
/// Most device px painted at once for boxes that must be painted whole.
const MAX_PIXELS: u64 = rabbithole_engine::layout::paint::MAX_LIVE_PIXELS;

/// What is drawn over the page by the worker (caret, highlights, rings).
pub(super) struct Marks<'a> {
    /// Differs whenever they look different.
    pub key: u64,
    /// Where they are (document CSS px).
    pub rects: Vec<Rect>,
    /// Draw them on a canvas at a scale: its corner in the document, and in
    /// the viewport (CSS px).
    pub paint: &'a dyn Fn(&mut Canvas, f32, (f32, f32), (f32, f32)),
}

pub(super) struct Input<'a> {
    pub list: &'a DisplayList,
    pub fonts: &'a FontContext,
    pub background: Color,
    /// Device px per CSS px, zoom included.
    pub scale: f32,
    /// The page scroll.
    pub scroll: (f32, f32),
    /// What the screen shows of the document (CSS px).
    pub seen: Rect,
    /// Paint the ring too.
    pub ring: bool,
    /// Two fingers are zooming: keep to the scale and place there are.
    pub pinching: bool,
    /// Something is painted by the page scroll beyond fixed and sticky boxes
    /// (`background-attachment: fixed`).
    pub depends_on_scroll: bool,
    pub marks: Marks<'a>,
}

struct Tile {
    gen: u64,
    data: TileData,
}

#[derive(Default)]
pub(super) struct Detail {
    tiles: HashMap<(i32, i32), Tile>,
    scale: f32,
    background: Option<Color>,
    /// The window of the last paint on the page (device px: left, top, right, bottom).
    window: (i32, i32, i32, i32),
    /// What is taken off page device px to get grid px.
    offset: (i32, i32),
    /// The list painted last, at this page scroll.
    items: Vec<DisplayItem>,
    scroll: (f32, f32),
    pinned: Vec<Rect>,
    marks: (u64, Vec<Rect>),
    /// Numbers the tiles: the counter of all the layers of the tab.
    gen: Arc<AtomicU64>,
    ringed: bool,
    /// Too much to paint for a part of `window`: the page is only magnified there.
    refused: bool,
    /// The base layer of frames that come as one canvas, cut into tiles.
    cut: HashMap<(i32, i32), (u64, Arc<Vec<u32>>)>,
    /// Tiles rastered since the start (tests).
    pub rastered: u64,
}

/// The fixed and viewport-sticky boxes of `list`, in document CSS px.
fn pinned(list: &DisplayList, scroll: (f32, f32)) -> Vec<Rect> {
    let mut out: Vec<Rect> = list.fixed_bounds.iter().map(|r| r.translate(scroll.0, scroll.1)).collect();
    out.extend(list.sticky.iter().filter(|p| p.port.is_none()).map(|p| match list.items.get(p.item) {
        Some(DisplayItem::PushTransform(m)) => p.bounds.translate(m[4], m[5]),
        _ => p.bounds,
    }));
    out
}

/// Does the list hold content that does not move with the page?
pub(super) fn has_pinned(list: &DisplayList) -> bool {
    !list.fixed_bounds.is_empty() || list.sticky.iter().any(|p| p.port.is_none())
}

fn device(r: &Rect, scale: f32) -> (i32, i32, i32, i32) {
    let px = |v: f32| v.clamp(-1.0e8, 1.0e8) as i32;
    (px((r.x * scale).floor()), px((r.y * scale).floor()), px((r.right() * scale).ceil()), px((r.bottom() * scale).ceil()))
}

fn overlap(a: (i32, i32, i32, i32), b: (i32, i32, i32, i32)) -> bool {
    a.0 < b.2 && b.0 < a.2 && a.1 < b.3 && b.1 < a.3
}

impl Detail {
    pub fn new(gen: Arc<AtomicU64>) -> Detail {
        Detail { gen, ..Detail::default() }
    }

    fn next_gen(&self) -> u64 {
        self.gen.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Forget the picture (the page is not zoomed, or its raster memory goes).
    pub fn clear(&mut self) {
        *self = Detail { rastered: self.rastered, ..Detail::new(self.gen.clone()) };
    }

    pub fn is_empty(&self) -> bool {
        self.tiles.is_empty()
    }

    pub fn bytes(&self) -> usize {
        let px = self.tiles.values().filter(|t| matches!(t.data, TileData::Pixels(_))).count();
        (px + self.cut.len()) * TILE_PIXELS * 4
    }

    /// Does the picture lack something of what the screen shows (`seen`,
    /// document CSS px) at `scale`?
    pub fn lacks(&self, seen: &Rect, scale: f32) -> bool {
        let s = device(seen, scale);
        let w = self.window;
        (self.tiles.is_empty() && !self.refused) || (self.scale - scale).abs() > 1e-4 || s.0 < w.0 || s.1 < w.1 || s.2 > w.2 || s.3 > w.3
    }

    /// Is the ring around the screen still to be painted?
    pub fn wants_ring(&self) -> bool {
        !self.tiles.is_empty() && !self.ringed
    }

    fn rect_of(&self, (col, row): (i32, i32)) -> (i32, i32, i32, i32) {
        let (x, y) = (col * TS + self.offset.0, row * TS + self.offset.1);
        (x, y, x + TS, y + TS)
    }

    /// Bring the picture up to date.
    pub fn update(&mut self, input: &Input) {
        if input.pinching && self.tiles.is_empty() {
            return;
        }
        let scale = if input.pinching { self.scale } else { input.scale };
        let pinned = pinned(input.list, input.scroll);
        // What changed since the last paint, in the document's CSS px (`None`: anything).
        let damage = if self.scale != scale || self.background != Some(input.background) || self.tiles.is_empty()
            || (self.scroll != input.scroll && input.depends_on_scroll) {
            None
        } else {
            let (sx, sy) = input.scroll;
            let list = items_damage(&self.items, &input.list.items, input.scroll)
                .and_then(|d| hold_groups_moved(&input.list.items, d, input.scroll, None));
            list.map(|d| {
                let mut d: Vec<Rect> = d.into_iter().map(|r| r.translate(sx, sy)).collect();
                if self.scroll != input.scroll {
                    // Fixed and stuck boxes went along with the page.
                    d.extend(self.pinned.iter().chain(&pinned));
                }
                if self.marks.0 != input.marks.key {
                    d.extend(self.marks.1.iter().chain(&input.marks.rects));
                }
                d
            })
        };
        self.scale = scale;
        self.background = Some(input.background);
        self.scroll = input.scroll;
        self.pinned = pinned;
        self.marks = (input.marks.key, input.marks.rects.clone());
        if !input.pinching {
            let s = device(&input.seen, scale);
            let ring = if input.ring { RING } else { 0 };
            // Whole tiles: a step over the page asks for another paint only
            // when it reaches a tile that is not there.
            let (down, up) = (|v: i32| v.div_euclid(TS) * TS, |v: i32| -(-v).div_euclid(TS) * TS);
            self.window = (down(s.0 - ring), down(s.1 - ring).max(0), up(s.2 + ring), up(s.3 + ring));
            self.ringed = input.ring;
            let offset = (0, self.window.1.div_euclid(SPAN * TS) * SPAN * TS);
            if offset != self.offset {
                self.tiles.clear();
                self.offset = offset;
            }
        }
        match &damage {
            None => self.tiles.clear(),
            Some(d) => {
                let hurt: Vec<_> = d.iter().map(|r| {
                    let r = device(r, scale);
                    let m = DAMAGE_MARGIN as i32;
                    (r.0 - m, r.1 - m, r.2 + m, r.3 + m)
                }).collect();
                let gone: Vec<_> = self.tiles.keys().copied().filter(|k| hurt.iter().any(|h| overlap(self.rect_of(*k), *h))).collect();
                for k in gone {
                    self.tiles.remove(&k);
                }
            }
        }
        let (c0, c1, r0, r1) = self.grid();
        self.tiles.retain(|&(c, r), _| (c0..=c1).contains(&c) && (r0..=r1).contains(&r));
        let missing: Vec<(i32, i32)> = (r0..=r1).flat_map(|r| (c0..=c1).map(move |c| (c, r))).filter(|k| !self.tiles.contains_key(k)).collect();
        self.refused = false;
        if !missing.is_empty() {
            let (alone, together, refused) = self.split(input, scale, missing);
            self.refused = refused;
            if !alone.is_empty() || together.is_some() {
                self.raster(input, scale, &alone, together);
            }
        }
        if damage.as_ref().is_none_or(|d| !d.is_empty()) || self.items.len() != input.list.items.len() {
            self.items = input.list.items.clone();
        }
    }

    /// Inclusive columns and rows of the window's tiles.
    fn grid(&self) -> (i32, i32, i32, i32) {
        let (x0, y0, x1, y1) = self.window;
        let (ox, oy) = self.offset;
        ((x0 - ox).div_euclid(TS), (x1 - ox - 1).div_euclid(TS), (y0 - oy).div_euclid(TS), (y1 - oy - 1).div_euclid(TS))
    }

    /// How the `missing` tiles are painted: those that are painted one by one,
    /// and those painted in one piece. A tile that meets a box that filters
    /// what is below it, or a 3D group, takes all of that, many times the
    /// pixels when zoomed: such tiles go together where that is less, and are
    /// left out (the flag) where it is too much as well. The page is only
    /// magnified there.
    #[allow(clippy::type_complexity)]
    fn split(&self, input: &Input, scale: f32, missing: Vec<(i32, i32)>) -> (Vec<(i32, i32)>, Option<(Vec<(i32, i32)>, TileRect)>, bool) {
        if !has_reach(&input.list.items) {
            return (missing, None, false);
        }
        let reaches = reaches(&input.list.items, scale, (0.0, 0.0), input.scroll);
        let pixels = |r: &(i32, i32, u32, u32)| r.2 as u64 * r.3 as u64;
        let grown = |r: (i32, i32, i32, i32)| {
            let r = (r.0, r.1, (r.2 - r.0) as u32, (r.3 - r.1) as u32);
            grown_window(r, &reaches).unwrap_or(r)
        };
        let (more, mut alone): (Vec<_>, Vec<_>) = missing.into_iter().partition(|k| pixels(&grown(self.rect_of(*k))) > TILE_PIXELS as u64);
        let Some(all) = more.iter().map(|k| self.rect_of(*k)).reduce(|a, b| (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3))) else {
            return (alone, None, false);
        };
        let each: u64 = more.iter().map(|k| pixels(&grown(self.rect_of(*k)))).sum();
        let all = grown(all);
        if each.min(pixels(&all)) > MAX_PIXELS {
            return (alone, None, true);
        }
        if pixels(&all) < each {
            return (alone, Some((more, TileRect::new(all.0, all.1, all.2, all.3))), false);
        }
        alone.extend(more);
        (alone, None, false)
    }

    fn raster(&mut self, input: &Input, scale: f32, alone: &[(i32, i32)], together: Option<(Vec<(i32, i32)>, TileRect)>) {
        let sticky: Vec<usize> = input.list.sticky.iter().map(|p| p.item).collect();
        let index = ItemIndex::build_items(&input.list.items, &sticky);
        let view = TileView { scale, scroll: (0.0, 0.0), fixed_origin: input.scroll, background: input.background, layer_shift: None };
        let jobs: Vec<TileJob> = alone.iter().map(|&k| {
            let r = self.rect_of(k);
            TileJob { rect: TileRect::new(r.0, r.1, TILE_SIZE, TILE_SIZE), priority: Priority::Visible }
        }).collect();
        let pool = RasterPool::global();
        let here = |j: &TileJob| Arc::new(raster_tile_indexed(&input.list.items, &index, j.rect, &view, input.fonts).data);
        let mut painted: Vec<((i32, i32), Arc<Vec<u32>>)> = alone.iter().copied().zip(if pool.threads() > 0 && jobs.len() > 1 {
            let fast = rabbithole_engine::layout::paint::fast_images();
            let src = TileSource { items: &input.list.items, index: Some(&index), view, fast: fast.as_ref() };
            raster_tiles(pool, &src, input.fonts, &jobs).0.into_iter().zip(&jobs).map(|(d, j)| d.pixels.unwrap_or_else(|_| here(j))).collect()
        } else {
            jobs.iter().map(here).collect::<Vec<_>>()
        }).collect();
        if let Some((keys, r)) = together {
            let all = raster_tile_indexed(&input.list.items, &index, r, &view, input.fonts);
            painted.extend(keys.into_iter().map(|k| {
                let at = self.rect_of(k);
                let (x, y) = ((at.0 - r.x) as usize, (at.1 - r.y) as usize);
                let row = |n: usize| &all.data[(y + n) * r.w as usize + x..][..TILE_SIZE as usize];
                (k, Arc::new((0..TILE_SIZE as usize).flat_map(|n| row(n).iter().copied()).collect()))
            }));
        }
        let marked: Vec<_> = input.marks.rects.iter().map(|r| device(r, scale)).collect();
        for (key, mut px) in painted {
            let at = self.rect_of(key);
            if marked.iter().any(|m| overlap(at, *m)) {
                let mut canvas = Canvas::from_pixels(TILE_SIZE, TILE_SIZE, px.to_vec());
                let origin = (at.0 as f32 / scale, at.1 as f32 / scale);
                (input.marks.paint)(&mut canvas, scale, origin, (origin.0 - input.scroll.0, origin.1 - input.scroll.1));
                px = Arc::new(std::mem::take(&mut canvas.data));
            }
            self.rastered += 1;
            let first = px.first().map_or(0, |p| p & 0xff_ffff);
            let data = if px.iter().all(|p| p & 0xff_ffff == first) {
                TileData::Solid(first)
            } else {
                match TileBuf::owned(px) {
                    Some(b) => TileData::Pixels(b),
                    None => continue,
                }
            };
            let gen = self.next_gen();
            self.tiles.insert(key, Tile { gen, data });
        }
    }

    /// The picture as layer `id` of a frame's tree, with its tiles. `loose`:
    /// nothing in the frame tells where the fixed boxes are, so the picture
    /// only holds at the scroll the frame was painted for.
    pub fn layer(&self, id: u16, loose: bool) -> Option<(LayerInfo, Vec<TileUpdate>)> {
        if self.tiles.is_empty() {
            return None;
        }
        let (x0, y0, x1, y1) = self.window;
        let info = LayerInfo {
            id,
            kind: TileLayerKind::Detail { scale: self.scale.to_bits(), loose },
            origin_dev: (x0 - self.offset.0, y0 - self.offset.1),
            size_dev: ((x1 - x0).max(1) as u32, (y1 - y0).max(1) as u32),
            offset_dev: self.offset,
            opaque: true,
            sticky: None,
            props: None,
            backdrop: None,
        };
        let updates = self.tiles.iter().map(|(&(col, row), t)| TileUpdate { key: TileKey { layer: id, col, row }, gen: t.gen, data: t.data.clone(), patch: None }).collect();
        Some((info, updates))
    }

    /// Give `frame` the picture. A frame that comes as one canvas (text being
    /// edited, a page the tiles cannot hold) gets its canvas cut into tiles,
    /// as only a frame of tiles can carry more layers.
    pub fn attach(&mut self, frame: &mut Frame, loose: bool) {
        if frame.tiles.is_none() {
            self.cut_canvas(frame);
        } else {
            self.cut.clear();
        }
        let Some(t) = frame.tiles.as_mut() else { return };
        // (Kept under two fingers while the page itself got another scale.)
        if !detail_scale_valid(self.scale, t.tree.scale) {
            return;
        }
        let Some((info, updates)) = self.layer(t.tree.layers.len() as u16, loose) else { return };
        let mut tree = (*t.tree).clone();
        tree.layers.push(info);
        // (The last layer: its keys come after all the others.)
        let mut all = std::mem::take(&mut t.updates);
        all.extend(updates);
        *t = TiledFrame::new(Arc::new(tree), all);
    }

    fn cut_canvas(&mut self, frame: &mut Frame) {
        let (w, h) = (frame.canvas.width, frame.canvas.height);
        if w == 0 || h == 0 || frame.canvas.data.len() < w as usize * h as usize {
            return;
        }
        let origin = ((frame.origin.0 * frame.scale).round() as i32, (frame.origin.1 * frame.scale).round() as i32);
        let info = LayerInfo { id: 0, kind: TileLayerKind::Base, origin_dev: origin, size_dev: (w, h), offset_dev: (0, 0), opaque: true, sticky: None, props: None, backdrop: None };
        let (c0, c1, r0, r1) = info.grid();
        let src: &[u32] = &frame.canvas.data;
        let mut old = std::mem::take(&mut self.cut);
        let mut updates = Vec::new();
        for row in r0..=r1 {
            for col in c0..=c1 {
                let (tx, ty) = (col * TS - origin.0, row * TS - origin.1);
                let (a, b) = (tx.max(0), (tx + TS).min(w as i32));
                let mut px = vec![0u32; TILE_PIXELS];
                for y in ty.max(0)..(ty + TS).min(h as i32) {
                    let from = y as usize * w as usize;
                    let to = ((y - ty) * TS + a - tx) as usize;
                    px[to..to + (b - a) as usize].copy_from_slice(&src[from + a as usize..from + b as usize]);
                }
                // Equal pixels are the same tile: most of them, from one key press to the next.
                let (gen, px) = match old.remove(&(col, row)) {
                    Some((gen, kept)) if *kept == px => (gen, kept),
                    _ => (self.next_gen(), Arc::new(px)),
                };
                self.cut.insert((col, row), (gen, px.clone()));
                let Some(buf) = TileBuf::owned(px) else { continue };
                updates.push(TileUpdate { key: TileKey { layer: 0, col, row }, gen, data: TileData::Pixels(buf), patch: None });
            }
        }
        let tree = LayerTree { layers: vec![info], scale: frame.scale, background: frame.background };
        frame.tiles = Some(TiledFrame::new(Arc::new(tree), updates));
        frame.canvas = Arc::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(items: Vec<DisplayItem>) -> DisplayList {
        DisplayList { items, ..DisplayList::default() }
    }

    fn rect(x: f32, y: f32, w: f32, h: f32, color: Color) -> DisplayItem {
        DisplayItem::Rect { rect: Rect::new(x, y, w, h), color, radius: 0.0 }
    }

    const RED: Color = Color { r: 255, g: 0, b: 0, a: 255 };
    const BLUE: Color = Color { r: 0, g: 0, b: 255, a: 255 };

    fn paint(d: &mut Detail, list: &DisplayList, seen: Rect, scale: f32, scroll: (f32, f32), ring: bool, pinching: bool) {
        let fonts = FontContext::new();
        let nothing = |_: &mut Canvas, _: f32, _: (f32, f32), _: (f32, f32)| {};
        d.update(&Input { list, fonts: &fonts, background: Color::WHITE, scale, scroll, seen, ring, pinching, depends_on_scroll: false, marks: Marks { key: 0, rects: Vec::new(), paint: &nothing } });
    }

    /// The colour the picture has at a document point (CSS px).
    fn at(d: &Detail, x: f32, y: f32) -> u32 {
        let (px, py) = ((x * d.scale) as i32 - d.offset.0, (y * d.scale) as i32 - d.offset.1);
        match &d.tiles[&(px.div_euclid(TS), py.div_euclid(TS))].data {
            TileData::Solid(p) => *p,
            TileData::Pixels(b) => b.as_slice()[(py.rem_euclid(TS) * TS + px.rem_euclid(TS)) as usize] & 0xff_ffff,
            TileData::Unchanged => unreachable!(),
        }
    }

    #[test]
    fn only_the_screen_is_painted_and_the_ring_when_it_is_quiet() {
        let l = list(vec![rect(0.0, 0.0, 400.0, 5000.0, RED), rect(110.0, 1010.0, 10.0, 10.0, BLUE)]);
        let mut d = Detail::default();
        let seen = Rect::new(100.0, 1000.0, 100.0, 200.0);
        assert!(d.lacks(&seen, 4.0));
        paint(&mut d, &l, seen, 4.0, (0.0, 900.0), false, false);
        assert!(!d.lacks(&seen, 4.0) && d.wants_ring());
        assert_eq!((at(&d, 115.0, 1015.0), at(&d, 125.0, 1015.0)), (0x0000ff, 0xff0000));
        // 400 x 800 device px from (400, 4000): columns 1 to 3, rows 15 to 18.
        assert_eq!(d.tiles.len(), 3 * 4);
        let n = d.rastered;
        paint(&mut d, &l, seen, 4.0, (0.0, 900.0), true, false);
        assert!(!d.wants_ring());
        assert_eq!(d.rastered - n, d.tiles.len() as u64 - n, "the tiles there were are kept");
        let near = seen.translate(20.0, 30.0);
        assert!(!d.lacks(&near, 4.0) && d.lacks(&seen.translate(130.0, 0.0), 4.0) && d.lacks(&seen, 4.1));
    }

    #[test]
    fn a_change_rasters_the_tiles_it_touches() {
        let mut items = vec![rect(0.0, 0.0, 400.0, 5000.0, RED), rect(10.0, 10.0, 10.0, 10.0, BLUE)];
        let mut d = Detail::default();
        let seen = Rect::new(0.0, 0.0, 200.0, 400.0);
        paint(&mut d, &list(items.clone()), seen, 2.0, (0.0, 0.0), false, false);
        let n = d.rastered;
        paint(&mut d, &list(items.clone()), seen, 2.0, (0.0, 0.0), false, false);
        assert_eq!(d.rastered, n, "nothing changed");
        items[1] = rect(12.0, 10.0, 10.0, 10.0, BLUE);
        paint(&mut d, &list(items), seen, 2.0, (0.0, 0.0), false, false);
        assert_eq!(d.rastered, n + 1);
        assert_eq!((at(&d, 11.0, 15.0), at(&d, 21.0, 15.0)), (0xff0000, 0x0000ff));
    }

    #[test]
    fn a_box_that_blurs_what_is_below_is_painted_whole_or_left_to_the_magnified_page() {
        let blurred = |h: f32| {
            let mut items: Vec<_> = (0..40).map(|i| rect(i as f32 * 10.0, 0.0, 5.0, 900.0, BLUE)).collect();
            items.push(DisplayItem::BackdropFilter { rect: Rect::new(20.0, 30.0, 360.0, h), radii: [(0.0, 0.0); 4], filters: vec![rabbithole_engine::style::FilterOp::Blur(6.0)], svg: None });
            list(items)
        };
        let seen = Rect::new(0.0, 0.0, 200.0, 300.0);
        let small = blurred(60.0);
        let mut d = Detail::default();
        paint(&mut d, &small, seen, 3.0, (0.0, 0.0), false, false);
        // As in one paint of all of it: no seam where two tiles meet.
        let view = TileView { scale: 3.0, scroll: (0.0, 0.0), fixed_origin: (0.0, 0.0), background: Color::WHITE, layer_shift: None };
        let index = ItemIndex::build_items(&small.items, &[]);
        let all = raster_tile_indexed(&small.items, &index, TileRect::new(0, 0, 1280, 1024), &view, &FontContext::new());
        for x in 0..190 {
            for y in [10.0, 50.0, 84.0, 86.0, 88.0, 120.0] {
                let p = all.data[(y * 3.0) as usize * 1280 + x * 3] & 0xff_ffff;
                assert_eq!(at(&d, x as f32, y), p, "at {x},{y}");
            }
        }
        // One of 1800 x 6000 device px is more than the limit.
        let big = blurred(1200.0);
        let mut d = Detail::default();
        paint(&mut d, &big, seen, 5.0, (0.0, 0.0), false, false);
        assert!(d.is_empty() && !d.lacks(&seen, 5.0), "it is not tried again for the same place");
        assert!(d.lacks(&seen.translate(0.0, 300.0), 5.0) && d.lacks(&seen, 2.0));
        paint(&mut d, &small, seen, 5.0, (0.0, 0.0), false, false);
        assert!(!d.is_empty(), "the box is smaller now");
    }

    /// A bar that blurs what is below it, a little above the screen: with the
    /// tiles around the screen it is too much, and costs those next to it only.
    #[test]
    fn a_blurred_bar_does_not_take_the_sharp_text_away_from_it() {
        let mut l = list((0..200).map(|i| rect(0.0, i as f32 * 20.0, 411.0, 10.0, RED)).collect());
        l.items.extend([DisplayItem::PushFixed, DisplayItem::BackdropFilter { rect: Rect::new(0.0, 0.0, 411.4, 44.0), radii: [(0.0, 0.0); 4], filters: vec![rabbithole_engine::style::FilterOp::Blur(8.0)], svg: None }, DisplayItem::PopFixed]);
        l.fixed_bounds = vec![Rect::new(0.0, 0.0, 411.4, 44.0)];
        // (The screen of a phone, 1080 x 1858 px.)
        let scroll = (0.0, 899.0);
        for (zoom, x, y, ring) in [(2.795, 132.0, 88.2, false), (2.795, 132.0, 88.2, true), (5.0, 150.0, 50.0, false), (5.0, 150.0, 50.0, true)] {
            let scale = 2.625 * zoom;
            let seen = Rect::new(x, scroll.1 + y, 1080.0 / scale, 1858.0 / scale);
            let mut d = Detail::default();
            paint(&mut d, &l, seen, scale, scroll, ring, false);
            let row = ((seen.bottom() - 30.0) / 20.0).floor() * 20.0;
            assert_eq!((at(&d, seen.x + 40.0, row + 5.0), at(&d, seen.x + 40.0, row + 15.0)), (0xff0000, 0xffffff), "zoom {zoom}, ring {ring}");
            let n = d.rastered;
            assert!(!d.lacks(&seen, scale));
            paint(&mut d, &l, seen, scale, scroll, ring, false);
            assert_eq!(d.rastered, n, "what was left out is not tried again and again");
        }
    }

    #[test]
    fn a_fixed_box_is_where_the_page_scroll_puts_it() {
        let mut l = list(vec![rect(0.0, 0.0, 400.0, 5000.0, RED), DisplayItem::PushFixed, rect(0.0, 0.0, 400.0, 20.0, BLUE), DisplayItem::PopFixed]);
        l.fixed_bounds = vec![Rect::new(0.0, 0.0, 400.0, 20.0)];
        let mut d = Detail::default();
        paint(&mut d, &l, Rect::new(0.0, 300.0, 200.0, 400.0), 2.0, (0.0, 300.0), false, false);
        assert_eq!((at(&d, 50.0, 310.0), at(&d, 50.0, 330.0)), (0x0000ff, 0xff0000));
        paint(&mut d, &l, Rect::new(0.0, 310.0, 200.0, 400.0), 2.0, (0.0, 310.0), false, false);
        assert_eq!((at(&d, 50.0, 325.0), at(&d, 50.0, 335.0)), (0x0000ff, 0xff0000));
    }

    #[test]
    fn fingers_on_the_page_keep_the_scale_but_not_stale_pixels() {
        let mut items = vec![rect(0.0, 0.0, 400.0, 5000.0, RED)];
        let mut d = Detail::default();
        let seen = Rect::new(0.0, 0.0, 200.0, 400.0);
        paint(&mut d, &list(items.clone()), seen, 3.0, (0.0, 0.0), false, true);
        assert!(d.is_empty(), "nothing to keep");
        paint(&mut d, &list(items.clone()), seen, 2.0, (0.0, 0.0), false, false);
        items.push(rect(10.0, 10.0, 10.0, 10.0, BLUE));
        paint(&mut d, &list(items), Rect::new(20.0, 20.0, 50.0, 100.0), 3.0, (0.0, 0.0), false, true);
        assert_eq!((d.scale, at(&d, 15.0, 15.0)), (2.0, 0x0000ff));
    }

    #[test]
    fn far_down_a_long_page_the_grid_stays_in_range() {
        let l = list(vec![rect(0.0, 0.0, 400.0, 400_000.0, RED), rect(0.0, 300_010.0, 50.0, 10.0, BLUE)]);
        let mut d = Detail::default();
        paint(&mut d, &l, Rect::new(0.0, 300_000.0, 100.0, 200.0), 13.0, (0.0, 300_000.0), true, false);
        assert_eq!(at(&d, 20.0, 300_015.0), 0x0000ff);
        let (info, updates) = d.layer(1, false).unwrap();
        assert!(updates.iter().all(|u| u.key.row.abs() <= super::super::tiles::MAX_COORD), "{info:?}");
        assert_eq!(info.origin_dev.1 + info.offset_dev.1, d.window.1);
        // The browser takes the frame.
        let mut frame = crate::gui::snapshots::frame_from(&mut Canvas::new(300, 600), 400_000.0);
        frame.scale = 3.0;
        d.attach(&mut frame, false);
        let t = frame.tiles.as_ref().unwrap();
        assert!(t.tree.layers[1].offset_dev.1 > 3_000_000 && t.valid(), "{:?}", t.tree.layers[1]);
        // But not one that is smaller than the page, or larger than a zoom makes it.
        for scale in [14.0, 1.0] {
            let mut frame = crate::gui::snapshots::frame_from(&mut Canvas::new(300, 600), 400_000.0);
            frame.scale = scale;
            d.attach(&mut frame, false);
            let t = frame.tiles.unwrap();
            assert!(t.valid() && t.tree.layers.len() == 1);
            let mut tree = (*t.tree).clone();
            tree.layers.push(info.clone());
            assert!(!super::super::tiles::tree_valid(&tree), "a page at {scale}");
        }
    }

    #[test]
    fn a_canvas_frame_is_cut_into_tiles_that_show_the_same() {
        let (w, h) = (300u32, 520u32);
        let px: Vec<u32> = (0..w * h).map(|i| i * 7 % 0xff_ffff).collect();
        let frame = || {
            let mut f = crate::gui::snapshots::frame_from(&mut Canvas::from_pixels(w, h, px.clone()), 1000.0);
            (f.origin, f.scale) = ((0.0, 100.0), 2.0);
            f
        };
        let mut frame_a = frame();
        let mut d = Detail::default();
        d.attach(&mut frame_a, false);
        let t = frame_a.tiles.as_ref().unwrap();
        assert!(t.valid() && frame_a.canvas.data.is_empty());
        assert_eq!(&t.compose(0, 0).data[..], &px[..]);
        let gens: Vec<u64> = t.updates.iter().map(|u| u.gen).collect();
        let mut again = frame();
        d.attach(&mut again, false);
        assert_eq!(again.tiles.unwrap().updates.iter().map(|u| u.gen).collect::<Vec<_>>(), gens, "equal pixels are no news");
    }
}
