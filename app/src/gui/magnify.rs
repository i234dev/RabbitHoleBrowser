//! Drawing a zoomed page (pinch zoom): the picture of the layout viewport,
//! composed as ever, magnified; and over it the sharp tiles the page painted
//! for what is on screen (`content/detail.rs`), where they still hold.
//!
//! Both ways of showing a page use the geometry here: the GPU draws the
//! magnified picture from a texture (`gpu/scene.rs`), the CPU from a canvas
//! ([`Magnify::draw`]).

use super::content::{clip_ints, Frame, TileData, TileKey, TileLayerKind, TileUpdate};
use super::gpu::scene::IRect;
use super::visual::Visual;
use super::App;
use rabbithole_engine::gfx::{Canvas, Rect};
use rabbithole_engine::layout::paint::{LayerMotion, TILE_SIZE};

const TS: i32 = TILE_SIZE as i32;

/// How the picture of the layout viewport maps to the window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Magnify {
    /// The page area (window px), and where the unmagnified picture has the
    /// layout viewport.
    pub area: IRect,
    /// Window px per picture px.
    pub k: f32,
    /// The picture px (from the area's corner) at the area's corner.
    pub at: (f32, f32),
}

impl Magnify {
    /// `None` when the page is not zoomed. `scale`: device px per CSS px.
    pub fn new(visual: Visual, area: IRect, scale: f32) -> Option<Magnify> {
        (visual.zoomed() && !area.is_empty()).then_some(Magnify { area, k: visual.scale, at: (visual.x * scale, visual.y * scale) })
    }

    /// A picture rectangle in the window.
    pub fn to_window(&self, r: Rect) -> Rect {
        let (ax, ay) = (self.area.x as f32, self.area.y as f32);
        Rect::new(ax + (r.x - ax - self.at.0) * self.k, ay + (r.y - ay - self.at.1) * self.k, r.w * self.k, r.h * self.k)
    }

    /// The picture coordinate (px, in both axes) window position `p` shows.
    pub fn to_picture(&self, p: (f32, f32)) -> (f32, f32) {
        let (ax, ay) = (self.area.x as f32, self.area.y as f32);
        (ax + self.at.0 + (p.0 - ax) / self.k, ay + self.at.1 + (p.1 - ay) / self.k)
    }

    /// The part of the picture that is on screen, with the pixels around it
    /// the filter reads.
    pub fn visible(&self) -> IRect {
        let (x0, y0) = self.to_picture((self.area.x as f32, self.area.y as f32));
        let (x1, y1) = self.to_picture((self.area.right() as f32, self.area.bottom() as f32));
        let (x, y) = (x0.floor() as i32 - 1, y0.floor() as i32 - 1);
        IRect::new(x, y, x1.ceil() as i32 + 1 - x, y1.ceil() as i32 + 1 - y).intersect(&self.area)
    }

    /// Draw the magnified picture into the page area of `dst` (bilinear, the
    /// pixels of the page area only).
    pub fn draw(&self, dst: &mut Canvas, picture: &Canvas) {
        let area = self.area.intersect(&IRect::new(0, 0, dst.width as i32, dst.height as i32));
        if area.is_empty() || (dst.width, dst.height) != (picture.width, picture.height) {
            return;
        }
        let w = dst.width as usize;
        // Per axis: the two picture pixels and the weight (0..=256) of the second.
        let axis = |from: i32, to: i32, start: i32, end: i32, map: &dyn Fn(f32) -> f32| -> Vec<(usize, usize, u32)> {
            (from..to).map(|p| {
                let v = map(p as f32 + 0.5) - 0.5;
                let i = v.floor();
                let hold = |n: i32| n.clamp(start, end - 1) as usize;
                (hold(i as i32), hold(i as i32 + 1), ((v - i) * 256.0) as u32)
            }).collect()
        };
        let xs = axis(area.x, area.right(), self.area.x, area.right(), &|p| self.to_picture((p, 0.0)).0);
        let ys = axis(area.y, area.bottom(), self.area.y, area.bottom(), &|p| self.to_picture((0.0, p)).1);
        let mix = |a: u32, b: u32, t: u32| -> u32 {
            let rb = ((a & 0xff00ff) * (256 - t) + (b & 0xff00ff) * t) >> 8 & 0xff00ff;
            let g = ((a & 0xff00) * (256 - t) + (b & 0xff00) * t) >> 8 & 0xff00;
            rb | g
        };
        for (y, &(y0, y1, ty)) in (area.y as usize..).zip(&ys) {
            let (top, bottom) = (&picture.data[y0 * w..(y0 + 1) * w], &picture.data[y1 * w..(y1 + 1) * w]);
            let row = &mut dst.data[y * w + area.x as usize..y * w + area.right() as usize];
            for (out, &(x0, x1, tx)) in row.iter_mut().zip(&xs) {
                *out = mix(mix(top[x0], top[x1], tx), mix(bottom[x0], bottom[x1], tx), ty);
            }
        }
    }
}

impl App {
    /// How the active tab's page is magnified right now, in whole window px.
    pub(super) fn magnify(&self, w: u32, h: u32) -> Option<Magnify> {
        let visual = self.tab()?.shown_visual();
        if !visual.zoomed() {
            return None;
        }
        let (x0, y0, x1, y1) = clip_ints(w, h, self.chrome().page_area())?;
        Magnify::new(visual, IRect::new(x0, y0, (x1 - x0).max(0), (y1 - y0).max(0)), self.page_scale())
    }

    /// The rectangles of the unmagnified picture that do not come from the
    /// page's own process (or not from its tiles).
    pub(super) fn picture_holes(&self, area: Rect, scale: f32) -> Vec<Rect> {
        let Some(tab) = self.tabs.get(self.active) else { return Vec::new() };
        let Some(frame) = &tab.frame else { return Vec::new() };
        let mut out = frame.video_rects(area, tab.shown_scroll(), scale);
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        {
            out.extend(tab.embeds.patch_rects(frame, area, tab.shown_scroll(), scale));
            out.extend(tab.embeds.placeholders().map(|(r, _, _)| r));
        }
        out
    }

    /// The CPU way of showing a zoomed page: `picture` is the unmagnified one.
    pub(super) fn draw_magnified(&mut self, m: &Magnify, picture: &Canvas) {
        m.draw(&mut self.canvas, picture);
        let (area, scale) = (self.chrome().page_area(), self.page_scale());
        let holes = self.picture_holes(area, scale);
        let Some(tab) = self.tabs.get(self.active) else { return };
        if let Some(s) = tab.frame.as_ref().and_then(|f| sharp(f, m, tab.shown_scroll(), scale, &holes)) {
            s.draw(&mut self.canvas);
        }
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if self.zoom_rests() {
            let tab = &self.tabs[self.active];
            if let Some(root) = &tab.frame {
                tab.embeds.draw_sharp(&mut self.canvas, m, root);
            }
        }
    }
}

/// A visible part of a sharp tile.
pub struct Piece<'a> {
    pub tile: &'a TileUpdate,
    /// Its corner on the page (px at the tiles' scale).
    pub page: (i32, i32),
    /// Where the whole tile lies in the window, and the part of it to draw.
    pub whole: IRect,
    pub part: IRect,
}

/// More fixed boxes, frames and videos than this over the sharp picture, and
/// the page is only magnified: each of them cuts every tile.
const MAX_CUTS: usize = 64;

/// The sharp tiles to draw over the magnified picture.
pub struct Sharp<'a> {
    pub pieces: Vec<Piece<'a>>,
    /// Window px per tile px: 1 unless the zoom changed since they were painted.
    pub k: f32,
    /// Where the page's corner lies in the window (px): tile px `p` of the
    /// page is at `at + p * k`.
    pub at: (f32, f32),
}

/// `r` without the `cuts`: disjoint rectangles.
fn without(r: IRect, cuts: &[IRect]) -> Vec<IRect> {
    let mut parts = vec![r];
    for c in cuts {
        let mut next = Vec::with_capacity(parts.len());
        for p in parts {
            let i = p.intersect(c);
            if i.is_empty() {
                next.push(p);
                continue;
            }
            for q in [
                IRect::new(p.x, p.y, p.w, i.y - p.y),
                IRect::new(p.x, i.bottom(), p.w, p.bottom() - i.bottom()),
                IRect::new(p.x, i.y, i.x - p.x, i.h),
                IRect::new(i.right(), i.y, p.right() - i.right(), i.h),
            ] {
                if !q.is_empty() {
                    next.push(q);
                }
            }
        }
        parts = next;
    }
    parts
}

fn outward(r: Rect) -> IRect {
    let px = |v: f32| v.clamp(-1.0e8, 1.0e8) as i32;
    let (x, y) = (px(r.x.floor()), px(r.y.floor()));
    IRect::new(x, y, px(r.right().ceil()) - x, px(r.bottom().ceil()) - y)
}

/// Where the fixed and sticky boxes of `frame` are in the unmagnified picture
/// at page scroll `scroll`, and where the pixels painted under and into them
/// at the frame's own scroll have gone since.
fn pinned(frame: &Frame, area: Rect, scroll: (f32, f32), scale: f32) -> Vec<Rect> {
    let mut out = Vec::new();
    let gone = ((frame.scroll.0 - scroll.0) * scale, (frame.scroll.1 - scroll.1) * scale);
    let place = |scroll| {
        let (s, x, y) = frame.placement(area, scroll, scale);
        (s, (x as i32, y as i32), frame.painted_origin(area, s))
    };
    let (s, base, painted) = place(scroll);
    let (_, base_then, _) = place(frame.scroll);
    let mut add = |now: (f32, f32), then: (f32, f32), ink: Rect| {
        out.push(ink.translate(now.0, now.1));
        out.push(ink.translate(then.0 + gone.0, then.1 + gone.1));
    };
    if let Some(t) = &frame.tiles {
        for (i, l) in t.tree.layers.iter().enumerate().filter(|(_, l)| matches!(l.kind, TileLayerKind::Fixed | TileLayerKind::Sticky)) {
            let ink = t.layer_ink_bounds(i).map(|b| Rect::new((b.0 - l.origin_dev.0) as f32, (b.1 - l.origin_dev.1) as f32, (b.2 - b.0) as f32, (b.3 - b.1) as f32));
            // (What a box filters below it goes with it, painted or not.)
            let live = l.backdrop.as_ref().map(|b| b.rect((0, 0)));
            let Some(ink) = ink.into_iter().chain(live).reduce(|a, b| a.union(&b)) else { continue };
            let at = |scroll, base| {
                let p = frame.tile_layer_origin(l, area, base, painted, scroll, s);
                (p.0 as f32, p.1 as f32)
            };
            add(at(scroll, base), at(frame.scroll, base_then), ink);
        }
    }
    let f = |p: (i32, i32)| (p.0 as f32, p.1 as f32);
    for l in frame.layers.iter().filter(|l| !matches!(l.motion, LayerMotion::Scroll)) {
        let (now, then) = (l.position(area, f(base), f(painted), scroll, s), l.position(area, f(base_then), f(painted), frame.scroll, s));
        for (bounds, _) in l.band_list() {
            add(now, then, *bounds);
        }
        for band in l.solid_bands() {
            let (top, rows, width, _) = band.parts();
            add(now, then, Rect::new(0.0, top as f32, width as f32, rows as f32));
        }
    }
    out
}

/// The sharp tiles of `frame` for the page scroll and the zoom of the moment.
/// `holes`: rectangles of the unmagnified picture the page's process does not
/// paint (frames of other processes, video): the magnified picture stays
/// there. `None`: the frame has no sharp tiles, or they do not hold any more.
pub fn sharp<'a>(frame: &'a Frame, m: &Magnify, scroll: (f32, f32), scale: f32, holes: &[Rect]) -> Option<Sharp<'a>> {
    let t = frame.tiles.as_ref()?;
    let (id, info) = t.tree.layers.iter().enumerate().next_back()?;
    let TileLayerKind::Detail { scale: bits, loose } = info.kind else { return None };
    let moved = scroll != frame.scroll;
    #[cfg(target_os = "android")]
    let held = frame.hold_scroll;
    #[cfg(not(target_os = "android"))]
    let held = false;
    if moved && (loose || held || !frame.video.is_empty()) {
        return None;
    }
    let painted = f32::from_bits(bits);
    let mut k = scale * m.k / painted;
    let area = m.area;
    // The page px at the area's corner.
    let page = ((scroll.0 * scale + m.at.0) * m.k / k, (scroll.1 * scale + m.at.1) * m.k / k);
    let mut at = (area.x as f32 - page.0 * k, area.y as f32 - page.1 * k);
    // The zoom they were painted for (within half a pixel over the window):
    // whole pixels, copied.
    if ((k - 1.0) * area.w.max(area.h) as f32).abs() < 0.5 {
        k = 1.0;
        at = ((area.x as f32 - page.0).round(), (area.y as f32 - page.1).round());
    }
    let mut cuts: Vec<IRect> = holes.iter().map(|r| outward(m.to_window(*r))).collect();
    if moved && frame.has_moving_layers() {
        let picture = Rect::new(area.x as f32, area.y as f32, area.w as f32, area.h as f32);
        cuts.extend(pinned(frame, picture, scroll, scale).into_iter().map(|r| outward(m.to_window(r))));
    }
    cuts.retain(|c| !c.intersect(&area).is_empty());
    if cuts.len() > MAX_CUTS {
        return None;
    }
    let edge = |v: i32, at: f32| (at + v as f32 * k).round() as i32;
    let start = t.updates.partition_point(|u| (u.key.layer as usize) < id);
    let mut pieces = Vec::new();
    for u in &t.updates[start..] {
        if matches!(u.data, TileData::Unchanged) {
            continue;
        }
        let TileKey { col, row, .. } = u.key;
        let (x, y) = (col * TS + info.offset_dev.0, row * TS + info.offset_dev.1);
        let (x0, y0) = (edge(x, at.0), edge(y, at.1));
        let whole = IRect::new(x0, y0, edge(x + TS, at.0) - x0, edge(y + TS, at.1) - y0);
        let shown = whole.intersect(&area);
        if shown.is_empty() {
            continue;
        }
        pieces.extend(without(shown, &cuts).into_iter().map(|part| Piece { tile: u, page: (x, y), whole, part }));
    }
    Some(Sharp { pieces, k, at })
}

impl Sharp<'_> {
    /// Draw the tiles into `dst` (the CPU way of showing a page). Tiles of
    /// another zoom are left out: fingers are on the page, and the magnified
    /// picture does for them.
    pub fn draw(&self, dst: &mut Canvas) {
        self.draw_spans(dst, |_, _, from, to| vec![(from, to)]);
    }

    /// The same, only the pixels `shows` says yes to.
    pub fn draw_where(&self, dst: &mut Canvas, shows: impl Fn(i32, i32) -> bool) {
        self.draw_spans(dst, |_, y, from, to| {
            let mut spans: Vec<(i32, i32)> = Vec::new();
            for x in (from..to).filter(|&x| shows(x, y)) {
                match spans.last_mut() {
                    Some(s) if s.1 == x => s.1 = x + 1,
                    _ => spans.push((x, x + 1)),
                }
            }
            spans
        });
    }

    fn draw_spans(&self, dst: &mut Canvas, spans: impl Fn(&Piece, i32, i32, i32) -> Vec<(i32, i32)>) {
        if self.k != 1.0 {
            return;
        }
        let window = IRect::new(0, 0, dst.width as i32, dst.height as i32);
        let w = dst.width as usize;
        for p in &self.pieces {
            let part = p.part.intersect(&window);
            for y in part.y..part.bottom() {
                let row = y as usize * w;
                for (x0, x1) in spans(p, y, part.x, part.right()) {
                let out = &mut dst.data[row + x0 as usize..row + x1 as usize];
                match &p.tile.data {
                    TileData::Solid(c) => out.fill(c & 0xff_ffff),
                    TileData::Pixels(b) => {
                        let from = ((y - p.whole.y) * TS + x0 - p.whole.x) as usize;
                        if let Some(src) = b.as_slice().get(from..from + out.len()) {
                            for (o, s) in out.iter_mut().zip(src) {
                                *o = s & 0xff_ffff;
                            }
                        }
                    }
                    TileData::Unchanged => {}
                }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: IRect = IRect::new(0, 10, 40, 30);

    #[test]
    fn a_point_of_the_window_shows_the_same_point_of_the_page_as_input_uses() {
        let v = Visual { scale: 2.5, x: 4.0, y: 6.0 };
        let m = Magnify::new(v, AREA, 2.0).unwrap();
        let (x, y) = m.to_picture((20.0, 30.0));
        // Input: window px to CSS px of the area, then the visual viewport.
        let (cx, cy) = v.to_layout((20.0 / 2.0, (30.0 - 10.0) / 2.0));
        assert!((x - cx * 2.0).abs() < 1e-3 && (y - 10.0 - cy * 2.0).abs() < 1e-3);
        let back = m.to_window(Rect::new(x, y, 2.0, 2.0));
        assert!((back.x - 20.0).abs() < 1e-3 && (back.y - 30.0).abs() < 1e-3 && back.w == 5.0);
        assert!(Magnify::new(Visual::default(), AREA, 2.0).is_none());
    }

    #[test]
    fn magnified_pixels_are_the_picture_and_nothing_outside_the_area_changes() {
        let mut picture = Canvas::new(40, 40);
        for (i, p) in picture.data.iter_mut().enumerate() {
            *p = if i % 40 < 10 { 0xff0000 } else { 0x0000ff };
        }
        let mut dst = Canvas::new(40, 40);
        dst.data.fill(0x123456);
        let m = Magnify { area: AREA, k: 2.0, at: (0.0, 0.0) };
        m.draw(&mut dst, &picture);
        assert!(dst.data[..400].iter().all(|&p| p == 0x123456));
        let row = &dst.data[20 * 40..21 * 40];
        assert!(row[..19].iter().all(|&p| p == 0xff0000) && row[21..].iter().all(|&p| p == 0x0000ff), "{row:x?}");
        // Whatever the zoom, only what is on screen of the picture is read.
        let m = Magnify { area: AREA, k: 4.0, at: (5.0, 7.0) };
        assert_eq!(m.visible(), IRect::new(4, 16, 12, 10));
    }

    #[test]
    fn cutting_leaves_disjoint_parts_that_cover_the_rest() {
        let r = IRect::new(0, 0, 20, 20);
        let cuts = [IRect::new(5, 5, 4, 4), IRect::new(7, 7, 30, 3), IRect::new(-5, 18, 100, 9)];
        let parts = without(r, &cuts);
        for y in 0..20 {
            for x in 0..20 {
                let p = IRect::new(x, y, 1, 1);
                let n = parts.iter().filter(|q| q.intersects(&p)).count();
                assert_eq!(n, usize::from(!cuts.iter().any(|c| c.intersects(&p))), "{x},{y}");
            }
        }
        assert!(without(r, &[IRect::new(-1, -1, 40, 40)]).is_empty());
    }

    #[test]
    fn a_page_with_too_much_over_it_is_only_magnified() {
        use crate::gui::content::{LayerInfo, LayerTree, TileData, TiledFrame};
        use rabbithole_engine::gfx::Color;
        use std::sync::Arc;
        let info = |id, kind, size| LayerInfo { id, kind, origin_dev: (0, 0), size_dev: size, offset_dev: (0, 0), opaque: true, sticky: None, props: None, backdrop: None };
        let kind = TileLayerKind::Detail { scale: 2.0f32.to_bits(), loose: false };
        let tree = LayerTree { layers: vec![info(0, TileLayerKind::Base, (512, 512)), info(1, kind, (16384, 16384))], scale: 1.0, background: Color::WHITE };
        let tiles = (0..4096).map(|i| TileUpdate { key: TileKey { layer: 1, col: i % 64, row: i / 64 }, gen: 1, data: TileData::Solid(0), patch: None }).collect();
        let mut frame = crate::gui::snapshots::frame_from(&mut Canvas::new(512, 512), 512.0);
        frame.tiles = Some(TiledFrame::new(Arc::new(tree), tiles));
        let m = Magnify { area: IRect::new(0, 0, 512, 512), k: 2.0, at: (0.0, 0.0) };
        let bands = |n: usize| (0..n).map(|i| Rect::new((i % 64) as f32 * 4.0, (i / 64) as f32 / 64.0, 1.0, 0.5)).collect::<Vec<_>>();
        assert_eq!(sharp(&frame, &m, (0.0, 0.0), 1.0, &[]).unwrap().pieces.len(), 4);
        assert!(sharp(&frame, &m, (0.0, 0.0), 1.0, &bands(MAX_CUTS)).unwrap().pieces.len() > 64);
        assert!(sharp(&frame, &m, (0.0, 0.0), 1.0, &bands(16_000)).is_none());
    }
}
