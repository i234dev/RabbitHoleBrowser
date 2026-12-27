//! `backdrop-filter` boxes a compositor paints itself: the box, its filters and how much of
//! them shows at each device pixel, apart from the items over it. The compositor filters what
//! it shows below the box at that moment, so the effect follows a scroll the page's thread
//! has not painted yet, and nothing outside the box's own shape changes.

use super::*;
use rabbithole_style::FilterOp;
use std::ops::Range;

mod gpu;
mod quick;

pub use gpu::{ColorChange, LiveBlur, MAX_BLUR_COLORS, MAX_BLUR_WEIGHTS};

/// Most runs the coverage of a box may have.
pub const MAX_COVER_RUNS: usize = 1 << 15;
/// Most filter functions a box may have.
pub const MAX_LIVE_FILTERS: usize = 16;
/// Most device pixels a compositor filters for one picture, the margins its blurs read included.
/// The page's side and the browser's count alike ([`LiveBackdrop::pixels`]).
pub const MAX_LIVE_PIXELS: u64 = 8 << 20;
/// The narrowest blur, in device px, made on a reduced copy.
const QUICK_BLUR: f32 = 1.5;

/// A `backdrop-filter` box of a viewport-fixed layer.
#[derive(Clone, Debug, PartialEq)]
pub struct LiveBackdrop {
    /// Device pixels from the layer's corner, inside its window.
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    /// Filter functions (no `url()`, no `drop-shadow()`), lengths in CSS px.
    pub filters: Vec<FilterOp>,
    /// How much of the filtered pixels shows, 0 to 255, row by row: (pixels, value).
    pub cover: Vec<(u32, u8)>,
}

/// Is it a filter function of one number, and that number one the browser takes?
pub fn filter_in_range(f: &FilterOp) -> bool {
    match *f {
        FilterOp::HueRotate(v) => v.is_finite() && v.abs() <= 1e4,
        FilterOp::Blur(v) | FilterOp::Brightness(v) | FilterOp::Contrast(v) | FilterOp::Grayscale(v) | FilterOp::Sepia(v)
            | FilterOp::Saturate(v) | FilterOp::Invert(v) | FilterOp::Opacity(v) => (0.0..=1e4).contains(&v),
        FilterOp::DropShadow { .. } | FilterOp::Url(_) => false,
    }
}

/// Can a compositor apply these filters by itself? At most one blur, among filters that change
/// colors alone: others need the whole box at full size with its margins.
pub fn filters_live(filters: &[FilterOp]) -> bool {
    let blurs = filters.iter().filter(|f| matches!(f, FilterOp::Blur(_))).count();
    filters.len() <= MAX_LIVE_FILTERS && filters.iter().all(filter_in_range)
        && (blurs == 0 || blurs == 1 && !filters.iter().any(|f| matches!(f, FilterOp::Opacity(_))))
}

/// Most device pixels of one box.
const MAX_BOX_PIXELS: f32 = (8 << 20) as f32;

impl LiveBackdrop {
    /// This box with its corner at `at` in a layer's window of `size`: the part that is in it.
    pub fn placed(&self, at: (i32, i32), size: (u32, u32)) -> Option<LiveBackdrop> {
        let (w, h) = (self.w as i64, self.h as i64);
        let (x0, y0) = ((at.0 as i64).max(0), (at.1 as i64).max(0));
        let (x1, y1) = ((at.0 as i64 + w).min(size.0 as i64), (at.1 as i64 + h).min(size.1 as i64));
        if x0 >= x1 || y0 >= y1 { return None; }
        let part = (x1 - x0, y1 - y0);
        let place = |cover| LiveBackdrop { x: x0 as u32, y: y0 as u32, w: part.0 as u32, h: part.1 as u32, filters: self.filters.clone(), cover };
        if part == (w, h) { return Some(place(self.cover.clone())); }
        let all: Vec<u8> = self.cover.iter().flat_map(|&(n, c)| std::iter::repeat_n(c, n as usize)).collect();
        let (left, top) = ((x0 - at.0 as i64) as usize, (y0 - at.1 as i64) as usize);
        let rows = all.chunks_exact(w as usize).skip(top).take(part.1 as usize).flat_map(|r| r[left..left + part.0 as usize].iter().copied());
        cover_runs(rows).map(place)
    }

    /// Is this one a compositor may paint over a window of `size` device px?
    pub fn valid(&self, size: (u32, u32)) -> bool {
        let inside = |at: u32, len: u32, all: u32| len > 0 && at.checked_add(len).is_some_and(|e| e <= all);
        inside(self.x, self.w, size.0) && inside(self.y, self.h, size.1)
            && filters_live(&self.filters)
            && self.cover.len() <= MAX_COVER_RUNS
            && self.cover.iter().try_fold(0u64, |n, r| (r.0 > 0).then_some(n + r.0 as u64)) == Some(self.w as u64 * self.h as u64)
    }

    /// Device pixels a picture of the box takes: the box, and the margin its blur reads; more
    /// than once for a long list of filters.
    pub fn pixels(&self, scale: f32) -> u64 {
        match self.one_blur() {
            Some((sigma, ..)) if sigma * scale >= QUICK_BLUR => self.w as u64 * self.h as u64 * filter_rounds(&self.filters),
            _ => filtered_pixels(&self.filters, (self.w as usize, self.h as usize), scale),
        }
    }

    /// The box where the layer's corner lies at `at`.
    pub fn rect(&self, at: (i32, i32)) -> Rect {
        Rect::new((at.0 as i64 + self.x as i64) as f32, (at.1 as i64 + self.y as i64) as f32, self.w as f32, self.h as f32)
    }

    /// Filter what `canvas` shows below the box, for a layer whose corner lies at `at`: only
    /// inside `clip`. The filter reads the box inside `area` (the page's).
    pub fn paint(&self, canvas: &mut Canvas, at: (i32, i32), area: Rect, clip: Rect, scale: f32) {
        let seen = self.rect(at).intersect(&area).intersect(&Rect::new(0.0, 0.0, canvas.width as f32, canvas.height as f32));
        if seen.is_empty() || !gfx_ext_available() { return; }
        let (x0, y0) = (seen.x.ceil() as usize, seen.y.ceil() as usize);
        let (x1, y1) = (seen.right().floor() as usize, seen.bottom().floor() as usize);
        if x1 <= x0 || y1 <= y0 { return; }
        let (w, h) = (x1 - x0, y1 - y0);
        // Where the seen part starts in the box, and how much of each pixel of the box shows.
        let (left, top) = ((x0 as i64 - at.0 as i64 - self.x as i64) as usize, (y0 as i64 - at.1 as i64 - self.y as i64) as usize);
        let (bw, cw) = (self.w as usize, canvas.width as usize);
        // What may be drawn: a part of the rows and of each row.
        let part = |from: f32, to: f32, first: usize, n: usize| ((from.ceil().max(first as f32) as usize - first).min(n), (to.floor().max(first as f32) as usize - first).min(n));
        let ((cx0, cx1), (cy0, cy1)) = (part(clip.x, clip.right(), x0, w), part(clip.y, clip.bottom(), y0, h));
        if cx0 >= cx1 || cy0 >= cy1 { return; }
        let mut runs = Runs { cover: &self.cover, next: 0 };
        // The pixels of row `y` from `cx0` on.
        let pixels = |y: usize| (y0 + y) * cw + x0 + cx0..(y0 + y) * cw + x0 + cx1;
        match self.one_blur() {
            // (Narrower ones are cheap as they are, and box sums are too coarse for them.)
            Some((sigma, before, after)) if sigma * scale >= QUICK_BLUR => {
                let b = quick::blur(&canvas.data, cw, (x0, y0, w, h), sigma * scale, |px, blurred| tint(px, if blurred { after } else { before }));
                let (mut line, mut colors) = (Vec::new(), vec![0u32; w]);
                for y in cy0..cy1 {
                    let start = (top + y) * bw + left + cx0;
                    let row = &mut canvas.data[pixels(y)];
                    let mut made = false;
                    runs.each(start..start + cx1 - cx0, |x, c| {
                        if c == 255 && x.len() == w {
                            b.row(y, &mut line, row);
                            return;
                        }
                        if !made { b.row(y, &mut line, &mut colors); }
                        made = true;
                        put(&mut row[x.clone()], &colors[cx0..][x], c);
                    });
                }
            }
            _ => {
                let rgba = filtered_box(canvas, (x0, y0, w, h), &self.filters, None, scale);
                let mut colors = vec![0u32; cx1 - cx0];
                for y in cy0..cy1 {
                    for (o, p) in colors.iter_mut().zip(rgba[(y * w + cx0) * 4..].chunks_exact(4)) { *o = (p[0] as u32) << 16 | (p[1] as u32) << 8 | p[2] as u32; }
                    let start = (top + y) * bw + left + cx0;
                    let row = &mut canvas.data[pixels(y)];
                    runs.each(start..start + cx1 - cx0, |x, c| put(&mut row[x.clone()], &colors[x], c));
                }
            }
        }
    }

    /// The box as a picture of `below` (the viewport under it) filtered, for a compositor that
    /// has no live ones: transparent wherever the filter does not show.
    pub fn still(&self, below: &Canvas, scale: f32) -> PageLayer {
        let width = below.width as usize;
        let (x, y, w, h) = (self.x as usize, self.y as usize, self.w as usize, self.h as usize);
        if !self.valid((below.width, below.height)) { return PageLayer { bands: Vec::new(), solids: Vec::new(), motion: LayerMotion::Fixed }; }
        let rgba = filtered_box(below, (x, y, w, h), &self.filters, None, scale);
        let mut px = vec![0u32; width * h];
        let mut at = 0;
        for &(n, cover) in &self.cover {
            for i in at..at + n as usize {
                let c = |k: usize| (rgba[i * 4 + k] as u32 * cover as u32 + 127) / 255;
                px[i / w * width + x + i % w] = (cover as u32) << 24 | c(0) << 16 | c(1) << 8 | c(2);
            }
            at += n as usize;
        }
        PageLayer { bands: PageLayer::bands(width, self.y, &px), solids: Vec::new(), motion: LayerMotion::Fixed }
    }

    /// The width of the only blur among the filters and what comes before and after it, when
    /// the rest changes colors alone (and could as well be done on a reduced copy).
    fn one_blur(&self) -> Option<(f32, &[FilterOp], &[FilterOp])> {
        let at = self.filters.iter().position(|f| matches!(f, FilterOp::Blur(_)))?;
        let (before, after) = (&self.filters[..at], &self.filters[at + 1..]);
        let FilterOp::Blur(sigma) = self.filters[at] else { return None };
        let plain = |f: &FilterOp| !matches!(f, FilterOp::Blur(_) | FilterOp::Opacity(_));
        (sigma > 0.0 && before.iter().chain(after).all(plain)).then_some((sigma, before, after))
    }
}

/// Color filters over the reduced copy.
fn tint(px: &mut [u64], filters: &[FilterOp]) {
    if filters.is_empty() { return; }
    let unit = 255.0 * quick::UNIT as f32;
    let mut p = crate::filter::Pixels::new(px.len(), 1);
    for (d, s) in p.px.iter_mut().zip(px.iter()) {
        let [r, g, b] = quick::fields(*s).map(|v| v as f32 / unit);
        *d = [r, g, b, 1.0];
    }
    crate::filter::apply(&mut p, filters, 1.0);
    for (d, s) in px.iter_mut().zip(&p.px) { *d = quick::word([s[0], s[1], s[2]].map(|v| (v.clamp(0.0, 1.0) * unit + 0.5) as u32)); }
}

/// The runs of a box's coverage, asked for from its first pixel to its last.
struct Runs<'a> {
    cover: &'a [(u32, u8)],
    /// The pixel of the box `cover` starts at.
    next: usize,
}

impl Runs<'_> {
    /// Call `f` for each run with something to show in `of` (pixels of the box, none before those
    /// of the last call), with its pixels from the start of `of`.
    fn each(&mut self, of: Range<usize>, mut f: impl FnMut(Range<usize>, u8)) {
        while let Some((&(n, c), rest)) = self.cover.split_first() {
            let (from, to) = (self.next, self.next + n as usize);
            if to > of.start && from < of.end && c > 0 {
                f(from.max(of.start) - of.start..to.min(of.end) - of.start, c);
            }
            if to > of.end { return; }
            (self.next, self.cover) = (to, rest);
        }
    }
}

/// Put `colors` on `row`, as much as `cover` says.
fn put(row: &mut [u32], colors: &[u32], cover: u8) {
    if cover == 255 { return row.copy_from_slice(colors); }
    for (p, &c) in row.iter_mut().zip(colors) { *p = mix(*p, c, cover as u32); }
}

/// `over` at `cover` / 255 on `under`.
fn mix(under: u32, over: u32, cover: u32) -> u32 {
    let c = cover + (cover >> 7);
    let two = |u: u32, o: u32| (u * (256 - c) + o * c + 0x80_0080) >> 8 & 0xff_00ff;
    two(under & 0xff_00ff, over & 0xff_00ff) | two(under >> 8 & 0xff, over >> 8 & 0xff) << 8
}

/// Cut a viewport-fixed run whose effects read what is below into parts to paint in order, each
/// a transparent layer of its own over the ones before: `items` and the box filtered below
/// them. `None`: an effect of the run is not a plain `backdrop-filter` below all of its group.
/// `size`: the viewport in device px.
pub fn live_parts(items: &[DisplayItem], size: (u32, u32), scale: f32, fonts: &dyn TextRaster) -> Option<Vec<(Vec<DisplayItem>, Option<LiveBackdrop>)>> {
    use DisplayItem as D;
    let mut parts: Vec<(Vec<D>, Option<LiveBackdrop>)> = Vec::new();
    for group in fixed_groups(items)? {
        let group = &items[group];
        let mut effect = None;
        for (i, item) in group.iter().enumerate() {
            match item {
                D::BackdropFilter { .. } if effect.is_none() => effect = Some(i),
                D::BackdropFilter { .. } | D::LayerBlend(_) | D::Blended { .. } => return None,
                D::Transform3d(g) if g.blend != 0 => return None,
                _ => {}
            }
        }
        let Some(at) = effect else {
            match parts.last_mut() {
                Some(last) => last.0.extend_from_slice(group),
                None => parts.push((group.to_vec(), None)),
            }
            continue;
        };
        if !group[..at].iter().all(is_scope) { return None; }
        let backdrop = live_box(group, at, Some(size), (1, (0.0, 0.0)), scale, fonts)?.map(|((x, y), b)| LiveBackdrop { x: x as u32, y: y as u32, ..b });
        let mut over = group.to_vec();
        over.remove(at);
        match (parts.last_mut(), backdrop) {
            (Some(last), None) => last.0.extend(over),
            (_, backdrop) => parts.push((over, backdrop)),
        }
    }
    Some(parts)
}

/// Opens or closes a scope, painting nothing.
fn is_scope(item: &DisplayItem) -> bool {
    use DisplayItem as D;
    matches!(item, D::PushFixed | D::PopFixed | D::PushClip(_) | D::PushClipRounded(..) | D::PushClipPath { .. } | D::PopClip | D::PushTransform(_) | D::PopTransform | D::PushLayer(_) | D::PopLayer(_))
}

/// The top-level fixed groups that make up `items`.
fn fixed_groups(items: &[DisplayItem]) -> Option<Vec<Range<usize>>> {
    use DisplayItem as D;
    let (mut out, mut start, mut depth) = (Vec::new(), 0, 0usize);
    for (i, item) in items.iter().enumerate() {
        match item {
            D::PushFixed => depth += 1,
            D::PopFixed => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    out.push(start..i + 1);
                    start = i + 1;
                }
            }
            _ if depth == 0 => return None,
            _ => {}
        }
    }
    (depth == 0).then_some(out)
}

/// The only effect of a sticky run (one scope and all in it) that reads what is below, when it is
/// a plain `backdrop-filter` below all the run paints, on a box that is only moved.
pub fn live_sticky(items: &[DisplayItem]) -> Option<usize> {
    use DisplayItem as D;
    let mut effect = None;
    for (i, item) in items.iter().enumerate() {
        match item {
            D::BackdropFilter { filters, svg: None, .. } if effect.is_none() && filters_live(filters) => effect = Some(i),
            D::BackdropFilter { .. } | D::LayerBlend(_) | D::Blended { .. } | D::PushFixed => return None,
            D::Transform3d(g) if g.blend != 0 => return None,
            _ => {}
        }
    }
    let at = effect?;
    let still = |item: &DisplayItem| is_scope(item) && match item { D::PushTransform(m) => only_moves(m), _ => true };
    items[..at].iter().all(still).then_some(at)
}

/// Does the box of `items[at]` look the same when it is drawn first and the rest of `items` over
/// it? Not when both are in a group that is drawn translucent or through a mask: what the group
/// paints over the box hides it before the group fades.
fn apart(items: &[DisplayItem], at: usize) -> bool {
    use DisplayItem as D;
    // The groups open at the box, and how many more have been opened since.
    let mut around = items[..at].iter().fold(0usize, |n, i| match i { D::PushLayer(_) => n + 1, D::PopLayer(_) => n.saturating_sub(1), _ => n });
    let (mut within, mut painted) = (0usize, false);
    for item in &items[at + 1..] {
        match item {
            _ if around == 0 => break,
            D::PushLayer(_) => within += 1,
            D::PopLayer(_) if within > 0 => within -= 1,
            D::PopLayer(o) => {
                if painted && *o < 1.0 { return false; }
                around -= 1;
            }
            D::LayerMask(_) if within == 0 => if painted { return false; },
            D::LayerMask(_) => {}
            item => painted |= !is_scope(item),
        }
    }
    true
}

/// The box of the effect [`live_sticky`] found in `items`, painted `shift` device px away: where
/// its corner lies on the page's device grid, and the box (at no place in a layer yet). `None`:
/// nothing of it shows.
pub fn live_sticky_box(items: &[DisplayItem], at: usize, shift: (f32, f32), scale: f32, fonts: &dyn TextRaster) -> Option<((i32, i32), LiveBackdrop)> {
    live_box(items, at, None, (0, shift), scale, fonts).flatten()
}

fn only_moves(m: &[f32; 6]) -> bool {
    (m[0] - 1.0).abs() <= 1e-6 && m[1].abs() <= 1e-6 && m[2].abs() <= 1e-6 && (m[3] - 1.0).abs() <= 1e-6
}

/// `pixels` as runs of equal shares.
fn cover_runs(pixels: impl Iterator<Item = u8>) -> Option<Vec<(u32, u8)>> {
    let mut cover: Vec<(u32, u8)> = Vec::new();
    for v in pixels {
        match cover.last_mut() {
            Some(last) if last.1 == v => last.0 += 1,
            _ => {
                if cover.len() == MAX_COVER_RUNS { return None; }
                cover.push((1, v));
            }
        }
    }
    Some(cover)
}

/// The box of the filter `group[at]`: `Some(None)` when nothing of it shows. `size`: only the part
/// inside such a viewport. `fixed`, `shift`: how deep in fixed scopes it is, and the device px it
/// is painted away.
#[allow(clippy::option_option, clippy::type_complexity)]
fn live_box(group: &[DisplayItem], at: usize, size: Option<(u32, u32)>, (depth, by): (i32, (f32, f32)), scale: f32, fonts: &dyn TextRaster) -> Option<Option<((i32, i32), LiveBackdrop)>> {
    use DisplayItem as D;
    let D::BackdropFilter { rect, radii, filters, svg: None } = &group[at] else { return None };
    if !filters_live(filters) || !(scale.is_finite() && scale > 0.0) { return None; }
    // Only moved, so that the box stays one of whole device pixels.
    let (mut moves, mut fixed) = (vec![(0.0f32, 0.0f32)], 0);
    for item in &group[..at] {
        match item {
            D::PushTransform(m) => {
                if !only_moves(m) { return None; }
                let last = moves[moves.len() - 1];
                moves.push((last.0 + m[4], last.1 + m[5]));
            }
            D::PopTransform => { moves.pop(); }
            D::PushFixed => fixed += 1,
            D::PopFixed => fixed -= 1,
            _ => {}
        }
    }
    let shift = *moves.last()?;
    if fixed != depth { return None; }
    // (Like `backdrop_filter`: whole device pixels at scale 1, partly covered edges at others.)
    let rect = if scale == 1.0 { snap_edges(rect.translate(shift.0, shift.1)).translate(-shift.0, -shift.1) } else { *rect };
    let d = Rect::new((rect.x + shift.0) * scale + by.0, (rect.y + shift.1) * scale + by.1, rect.w * scale, rect.h * scale);
    let d = Rect::new(d.x.floor(), d.y.floor(), d.right().ceil() - d.x.floor(), d.bottom().ceil() - d.y.floor());
    let d = size.map_or(d, |size| d.intersect(&Rect::new(0.0, 0.0, size.0 as f32, size.1 as f32)));
    if !(d.x.is_finite() && d.y.is_finite() && d.w.is_finite() && d.h.is_finite()) { return None; }
    if d.is_empty() { return Some(None); }
    if d.w * d.h > MAX_BOX_PIXELS || d.x.abs().max(d.y.abs()) > 1e8 { return None; }
    let (x, y, w, h) = (d.x as i32, d.y as i32, d.w as u32, d.h as u32);
    // How much shows: the box in white on black, under its group's scopes and mask alone.
    let mut only: Vec<D> = Vec::new();
    for (i, item) in group.iter().enumerate() {
        match item {
            _ if i == at => {
                only.push(D::PushClipRounded(rect, *radii));
                only.push(D::Rect { rect: Rect::new(rect.x - 2.0, rect.y - 2.0, rect.w + 4.0, rect.h + 4.0), color: Color::WHITE, radius: 0.0 });
                only.push(D::PopClip);
            }
            D::LayerMask(_) => only.push(item.clone()),
            item if is_scope(item) => only.push(item.clone()),
            _ => {}
        }
    }
    let paint = |items: &[D], ground: u32| {
        let mut c = Canvas::new(w, h);
        c.data.fill(ground);
        c.origin = (x, y);
        c.push_surface_transform([scale, 0.0, 0.0, scale, by.0, by.1]);
        paint_items(items, &mut c, fonts, 0.0, 0.0, Rect::new(-1e7, -1e7, 2e7, 2e7), (0.0, 0.0));
        c.pop_transform();
        c.data
    };
    let mut shows: Vec<u8> = paint(&only, 0).into_iter().map(|p| p as u8).collect();
    let joined = !apart(group, at);
    if joined {
        // What the group paints over the box hides it before the group fades: of the box shows
        // what lets the two, drawn one after the other, give what the group gives.
        let over: Vec<D> = group.iter().enumerate().filter(|(i, _)| *i != at).map(|(_, item)| item.clone()).collect();
        let (black, white) = (paint(&over, 0), paint(&over, 0xff_ffff));
        for (v, (b, w)) in shows.iter_mut().zip(black.iter().zip(&white)) {
            let clear = (w & 0xff).saturating_sub(b & 0xff);
            let left = (*v as u32 + clear).saturating_sub(255);
            // (One or two levels are the rounding of the paints.)
            *v = if left <= 2 { 0 } else { ((left * 255 + clear / 2) / clear).min(255) as u8 };
        }
    }
    // (A shape with more runs than one may have is shown in fewer steps; a shade, only in fine ones.)
    let steps: &[u32] = if joined { &[1, 17] } else { &[1, 17, 51, 255] };
    let cover = steps.iter().find_map(|step| cover_runs(shows.iter().map(|&p| ((p as u32 + step / 2) / step * step).min(255) as u8)))?;
    if cover.iter().all(|r| r.1 == 0) { return Some(None); }
    Some(Some(((x, y), LiveBackdrop { x: 0, y: 0, w, h, filters: filters.clone(), cover })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_work_of_a_box_counts_the_margins_its_blur_reads() {
        let b = |filters: Vec<FilterOp>, w: u32, h: u32| LiveBackdrop { x: 0, y: 0, w, h, filters, cover: vec![(w * h, 255)] };
        assert_eq!(b(vec![FilterOp::Invert(1.0)], 10, 20).pixels(2.0), 200);
        // Made on a reduced copy of the box alone, or at full size with three deviations around.
        assert_eq!(b(vec![FilterOp::Blur(4000.0)], 1, 2400).pixels(1.0), 2400);
        assert_eq!(b(vec![FilterOp::Blur(1.0)], 10, 20).pixels(1.0), 16 * 26);
        assert_eq!(filtered_pixels(&[FilterOp::Blur(4000.0), FilterOp::Opacity(0.99)], (1, 2400), 1.0), 4801 * 7200);
        // Many filters are as much work as a larger box.
        for (n, times) in [(0, 1), (3, 1), (4, 2), (15, 4)] {
            let after = |first| std::iter::once(first).chain(vec![FilterOp::Invert(1.0); n]).collect::<Vec<_>>();
            assert_eq!(b(after(FilterOp::Invert(1.0)), 10, 20).pixels(1.0), 200 * times, "{n} more");
            assert_eq!(b(after(FilterOp::Blur(9.0)), 10, 20).pixels(1.0), 200 * times, "a blur and {n} more");
        }
        for no in [vec![FilterOp::Blur(2.0); 2], vec![FilterOp::Blur(2.0), FilterOp::Opacity(0.9)], vec![FilterOp::Blur(-1.0)], vec![FilterOp::Blur(10001.0)], vec![FilterOp::HueRotate(f32::NAN)]] {
            assert!(!filters_live(&no), "{no:?}");
        }
        for yes in [vec![FilterOp::Opacity(0.5), FilterOp::Invert(1.0)], vec![FilterOp::Saturate(1.8), FilterOp::Blur(20.0)], vec![FilterOp::HueRotate(-90.0)]] {
            assert!(filters_live(&yes), "{yes:?}");
        }
    }

    #[test]
    fn a_box_partly_in_its_window_keeps_that_part() {
        let b = LiveBackdrop { x: 0, y: 0, w: 4, h: 3, filters: vec![FilterOp::Blur(2.0)], cover: vec![(5, 255), (3, 9), (4, 0)] };
        assert_eq!(b.placed((2, 7), (10, 10)).unwrap(), LiveBackdrop { x: 2, y: 7, ..b.clone() });
        let part = b.placed((-1, -1), (3, 10)).unwrap();
        assert_eq!((part.x, part.y, part.w, part.h, part.cover), (0, 0, 3, 2, vec![(3, 9), (3, 0)]));
        assert!(b.placed((-1, -1), (3, 10)).unwrap().valid((3, 10)));
        assert_eq!(b.placed((0, 10), (10, 10)), None);
        assert_eq!(b.placed((-4, 0), (10, 10)), None);
    }

    #[test]
    fn only_what_the_coverage_shows_changes() {
        let (w, h) = (90u32, 40u32);
        // Runs that end inside a row, at its end and rows later.
        let cover = vec![(7, 0), (3, 128), (80, 255), (90 * 5 + 11, 255), (1, 64), (78, 0), (90 * 3, 0), (90 * 30, 255)];
        for filters in [vec![FilterOp::Blur(6.0)], vec![FilterOp::Blur(1.0)], vec![FilterOp::Invert(1.0), FilterOp::Opacity(0.5)]] {
            let b = LiveBackdrop { x: 5, y: 4, w, h, filters: filters.clone(), cover: cover.clone() };
            assert!(b.valid((100, 60)));
            let full = LiveBackdrop { cover: vec![(w * h, 255)], ..b.clone() };
            let stripes = || {
                let mut c = Canvas::new(100, 60);
                for (i, p) in c.data.iter_mut().enumerate() { *p = if i % 13 < 6 { 0x102030 } else { 0xf0e0d0 }; }
                c
            };
            let start = stripes();
            let all = Rect::new(0.0, 0.0, 100.0, 60.0);
            let (mut whole, mut each) = (stripes(), Vec::new());
            full.paint(&mut whole, (0, 0), all, all, 1.0);
            for &(n, c) in &cover { each.extend(std::iter::repeat_n(c, n as usize)); }
            // (A part of the box: what is left of it does not change.)
            for clip in [all, Rect::new(8.0, 6.0, 60.0, 21.0)] {
                let mut got = stripes();
                b.paint(&mut got, (0, 0), all, clip, 1.0);
                for (i, &p) in got.data.iter().enumerate() {
                    let (x, y) = (i as u32 % 100, i as u32 / 100);
                    let inside = (5..5 + w).contains(&x) && (4..4 + h).contains(&y) && clip.contains(x as f32 + 0.5, y as f32 + 0.5);
                    let c = if inside { each[((y - 4) * w + x - 5) as usize] } else { 0 };
                    let want = match c { 0 => start.data[i], 255 => whole.data[i], c => mix(start.data[i], whole.data[i], c as u32) };
                    assert_eq!(p, want, "{x},{y} {clip:?} {}", filters.len());
                }
            }
        }
    }
}

#[cfg(test)]
mod speed {
    use super::*;

    /// `cargo test --profile ci … a_whole_box_of_a_phone_speed -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn a_whole_box_of_a_phone_speed() {
        let (w, h) = (1080u32, 263u32);
        // Round corners.
        let mut cover = Vec::new();
        for y in 0..h {
            let cut = 42u32.saturating_sub(y);
            if cut == 0 { cover.push((w, 255)); } else { cover.extend([(cut, 0), (2, 90), (w - 2 * cut - 4, 255), (2, 90), (cut, 0)]); }
        }
        let b = LiveBackdrop { x: 0, y: 1731, w, h, filters: vec![FilterOp::Blur(2.0)], cover };
        assert!(b.valid((1080, 2000)));
        let mut canvas = Canvas::new(1080, 2000);
        let all = Rect::new(0.0, 0.0, 1080.0, 2000.0);
        let mut spent = 0.0f64;
        for n in 0..60u32 {
            // (What a compositor draws before: other pixels each time.)
            for (i, p) in canvas.data.iter_mut().enumerate() { *p = (i as u32 ^ n).wrapping_mul(2654435761) & 0xffffff; }
            let t = std::time::Instant::now();
            b.paint(&mut canvas, (0, 0), all, b.rect((0, 0)), 2.625);
            spent += t.elapsed().as_secs_f64();
        }
        eprintln!("sigma whole box: {:.2} ms", spent * 1000.0 / 60.0);
    }
}
