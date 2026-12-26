//! What the owner painted under its remote frames, for those without a background.
//!
//! The browser paints such a frame over the owner's layers below the one with
//! the frame's placeholder, which it has. What the owner painted under the
//! placeholder inside that same layer is lost behind it: that is made here, in
//! pieces, for the part of the frame inside the painted canvas (not only the
//! viewport), so that scrolling ahead of the next paint uncovers nothing.
//!
//! It is made for every remote frame: whether one has a background is that
//! document's to know, and a page that did more work for those without would
//! show the difference to its scripts.
//!
//! A piece is painted again only when something under it changes. The pieces
//! together have a limit, [`MAX_UNDER_BYTES`]; those farthest from the viewport
//! are left out first.
//!
//! Opacity, masks and clips around the frame need nothing more: they are
//! linear, and the frame's matte (see [`RemoteMatte`]) applies them to the
//! frame together with what is under it. Under a blend mode, a filter, a 3D
//! group or a rotation, scale or skew, or over an effect that reads what is
//! below it, there is no answer and the browser shows the frame opaque.
use super::*;
use rabbithole_gfx::Color;
use rabbithole_layout::paint::{LayerMotion, PageLayer};
use rabbithole_layout::DisplayItem;
use std::sync::atomic::{AtomicU64, Ordering};

/// Side of a piece, device px (the last ones of a frame are smaller).
pub const UNDER_PIECE: u32 = 256;
/// Most pieces of one frame of the page, and bytes of their pixels together:
/// what the renderer keeps to and the browser accepts. (A photograph takes 8
/// bytes a pixel: this is more than a viewport of it.)
pub const MAX_UNDER_PIECES: usize = 2048;
/// Most remote frames told about.
pub const MAX_UNDER_FRAMES: usize = 64;
pub const MAX_UNDER_BYTES: usize = if cfg!(target_os = "android") { 24 << 20 } else { 80 << 20 };

/// What the owner painted under one remote frame inside the layer that holds
/// its placeholder.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RemoteUnder {
    /// [`RemoteFrame::id`] of the frame.
    pub id: u64,
    /// The layer with the placeholder, counted from the page's base (0).
    pub layer: u16,
    pub pieces: Vec<UnderPiece>,
}

#[derive(Clone, Debug, Default)]
pub struct UnderPiece {
    /// Names the pixels: others have another stamp, in the whole process.
    pub stamp: u64,
    /// Device px from the corner of the layer's own window.
    pub offset: (i32, i32),
    pub width: u32,
    pub height: u32,
    /// Premultiplied `0xAARRGGBB`, row-major; opaque in the base.
    pub pixels: MattePixels,
}

impl PartialEq for UnderPiece {
    fn eq(&self, other: &Self) -> bool {
        (self.stamp, self.offset, self.width, self.height) == (other.stamp, other.offset, other.width, other.height)
    }
}

/// The part of the display list painted into one layer of a frame.
#[derive(Clone, Debug)]
pub struct UnderRun {
    pub items: UnderItems,
    pub layer: u16,
    pub motion: LayerMotion,
}

#[derive(Clone, Debug)]
pub enum UnderItems {
    /// Of the page's display list.
    Range(std::ops::Range<usize>),
    /// A layer cut out of a run, with the scopes around it.
    Cut(Vec<DisplayItem>),
}

/// The canvas a frame of the page is painted on.
#[derive(Clone, Copy, Debug)]
pub struct UnderCanvas {
    pub scale: f32,
    pub scroll: (f32, f32),
    /// Document position (CSS px) of the canvas' corner.
    pub origin: (f32, f32),
    /// Its size, and that of the viewport (device px).
    pub size: (u32, u32),
    pub viewport: (u32, u32),
    /// What the base is filled with over white before the list is painted.
    pub fill: Color,
}

/// Where a frame lies in its layer, on a grid that does not move with the canvas.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Place {
    left: i32,
    top: i32,
    width: u32,
    height: u32,
    scale: u32,
    motion: LayerMotion,
    /// Where between two pixels (in 64ths) the canvas begins: a page scrolled
    /// by a part of a pixel is painted anew.
    phase: (i32, i32),
    /// The canvas, for a layer whose pixels depend on where it is.
    origin: (u32, u32),
    /// The scroll, for fixed content painted into a layer that moves.
    scroll: (u32, u32),
    /// The colour under the base; None in the layers above it.
    fill: Option<Color>,
}

/// What is kept of a frame between two paints of the page.
struct Kept {
    id: u64,
    place: Place,
    items: Vec<DisplayItem>,
    /// The raster of the local child it lies in, for the state of that child.
    inner: Option<(u64, Arc<Image>)>,
    /// The state of the display list `items` was taken from, and which part.
    list: Option<((u64, u64), u64, std::ops::Range<usize>)>,
    pieces: Vec<((u32, u32), UnderPiece)>,
}

#[derive(Default)]
pub(super) struct UnderCache { kept: Vec<Kept> }

fn next_stamp() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The items of `items` up to the one at `at`, with the scopes open there
/// closed. With `near`, only those that can paint on that rectangle of the
/// document. None when some of them reads the pixels below it.
fn before(items: &[DisplayItem], at: usize, near: Option<Rect>) -> Option<Vec<DisplayItem>> {
    use DisplayItem as D;
    let mut out: Vec<DisplayItem> = Vec::new();
    // Where each open scope starts in `out`, what closes it, and how far the
    // scopes around it move what is in them (None: not only that).
    let mut open: Vec<(usize, DisplayItem, Option<(f32, f32)>)> = Vec::new();
    let mut shift = Some((0.0f32, 0.0f32));
    for item in &items[..at] {
        let close = match item {
            D::PushClip(_) | D::PushClipRounded(..) | D::PushClipPath { .. } => Some(D::PopClip),
            D::PushTransform(_) => Some(D::PopTransform),
            D::PushLayer(_) => Some(D::PopLayer(1.0)),
            D::PushFixed => Some(D::PopFixed),
            _ => None,
        };
        if let Some(close) = close {
            if open.len() >= 4096 { return None; }
            open.push((out.len(), close, shift));
            shift = match item {
                D::PushTransform(m) => shift.filter(|_| m[..4] == [1.0, 0.0, 0.0, 1.0]).map(|(x, y)| (x + m[4], y + m[5])),
                D::PushFixed => None,
                _ => shift,
            };
            out.push(item.clone());
            continue;
        }
        match item {
            D::PopClip | D::PopTransform | D::PopLayer(_) | D::PopFixed => {
                let (start, _, around) = open.pop()?;
                shift = around;
                // (A scope with nothing in it paints nothing.)
                if out.len() == start + 1 { out.truncate(start); } else { out.push(item.clone()); }
            }
            D::BackdropFilter { .. } => return None,
            D::LayerBlend(_) | D::LayerMask(_) | D::MaskComposite(_) => out.push(item.clone()),
            _ => {
                let reaches = match (near, shift, rabbithole_layout::display_item_bounds(item)) {
                    (Some(near), Some((x, y)), Some(b)) => !b.translate(x, y).intersect(&near).is_empty(),
                    _ => true,
                };
                if reaches { out.push(item.clone()); }
            }
        }
    }
    out.extend(open.into_iter().rev().map(|(_, close, _)| close));
    Some(out)
}

/// Whether a scope open at `at` ends in a blend mode.
fn blended(items: &[DisplayItem], at: usize) -> bool {
    use DisplayItem as D;
    let mut depth = 0i32;
    items[at..].iter().any(|item| match item {
        D::PushClip(_) | D::PushClipRounded(..) | D::PushClipPath { .. } | D::PushTransform(_) | D::PushLayer(_) | D::PushFixed => { depth += 1; false }
        D::PopClip | D::PopTransform | D::PopLayer(_) | D::PopFixed => { depth -= 1; false }
        // It acts on the layer around it.
        D::LayerBlend(_) => depth <= 0,
        _ => false,
    })
}

fn position(items: &[DisplayItem], image: &Arc<Image>) -> Option<usize> {
    items.iter().position(|i| matches!(i, DisplayItem::Image { image: i, .. } if Arc::ptr_eq(i, image)))
}

/// The raster of the local child `c` with only what it paints under the
/// placeholder `marker`, found through the local children at `path`.
fn child_under(c: &mut ChildFrame, path: &[usize], marker: &Arc<Image>, scale: f32) -> Option<Image> {
    let shown = c.image.clone()?;
    let child = c.page.as_mut()?;
    let (target, inner) = match path.split_first() {
        None => (Arc::clone(marker), None),
        Some((&next, rest)) => {
            let inner = child.frames.children.get_mut(next)?;
            (inner.image.clone()?, Some(Arc::new(child_under(inner, rest, marker, scale)?)))
        }
    };
    let at = position(&child.display_list.items, &target)?;
    if blended(&child.display_list.items, at) { return None; }
    let items = with_inner(&child.display_list.items, at, inner, None)?;
    let kept = std::mem::replace(&mut child.display_list.items, items);
    let rgba = paint_frame(child, &child.display_list, (shown.width, shown.height), scale, c.backdrop);
    child.display_list.items = kept;
    let mut image = (*shown).clone();
    image.rgba = Arc::new(rgba);
    Some(image)
}

/// [`before`], and then the item at `at` itself with `inner` for its image.
fn with_inner(items: &[DisplayItem], at: usize, inner: Option<Arc<Image>>, near: Option<Rect>) -> Option<Vec<DisplayItem>> {
    let mut out = before(items, at, near)?;
    let Some(inner) = inner else { return Some(out) };
    // Inside the scopes that were open there: before their ends.
    let closers = open_at(items, at);
    let mut item = items[at].clone();
    if let DisplayItem::Image { image, .. } = &mut item { *image = inner; }
    let place = out.len() - closers;
    out.insert(place, item);
    Some(out)
}

/// How many scopes are open at `at`.
fn open_at(items: &[DisplayItem], at: usize) -> usize {
    use DisplayItem as D;
    items[..at].iter().fold(0usize, |n, item| match item {
        D::PushClip(_) | D::PushClipRounded(..) | D::PushClipPath { .. } | D::PushTransform(_) | D::PushLayer(_) | D::PushFixed => n + 1,
        D::PopClip | D::PopTransform | D::PopLayer(_) | D::PopFixed => n.saturating_sub(1),
        _ => n,
    })
}

/// The first whole pixel of an edge at `v`, which may be a rounding error
/// away from where another paint finds it, and one more.
fn outer(v: f32) -> i32 { (v + 1.0 / 64.0).floor() as i32 - 1 }

fn phase(v: f32) -> i32 { ((v - v.round()) * 64.0).round() as i32 }

/// A frame to make pieces of.
struct Wanted {
    kept: Kept,
    layer: u16,
    /// From the grid of `place` to the layer's own window.
    corner: (i32, i32),
}

impl Page {
    /// What this page painted under each of its remote frames, in the layers
    /// `runs` of a frame painted on `canvas` (see the module's text). A frame
    /// without an entry can only be shown opaque.
    pub fn remote_frame_unders(&mut self, canvas: UnderCanvas, runs: &[UnderRun]) -> Vec<RemoteUnder> {
        let UnderCanvas { scale, scroll, origin, size, viewport, fill } = canvas;
        let mut cache = std::mem::take(&mut self.frames.under_cache).kept;
        if !scale.is_finite() || scale <= 0.0 { return Vec::new(); }
        let mut markers = Vec::new();
        self.remote_markers(&mut Vec::new(), &mut markers);
        let layers = self.remote_frame_layers();
        let nested = self.nested_stamp();
        let list_state = (self.incr.generation(), self.incr.stats.paint_only_patches);
        let mut wanted: Vec<Wanted> = Vec::new();
        for (id, marker, path) in markers {
            // What this page paints: the placeholder, or the raster of the local child with it.
            let image = match path.first() {
                None => Arc::clone(&marker),
                Some(&child) => {
                    let host = &self.frames.children[child];
                    // (One not picked up yet is not what this page shows: the next paint makes it.)
                    if host.unpainted { continue; }
                    let Some(image) = host.image.clone() else { continue };
                    image
                }
            };
            let Some(frame) = layers.iter().find(|l| l.id == id && !l.warped && !l.clip.is_empty()) else { continue };
            let list = &self.display_list.items;
            let Some((run, items, at)) = runs.iter().find_map(|run| {
                let items = match &run.items { UnderItems::Range(r) => list.get(r.clone())?, UnderItems::Cut(items) => items };
                Some((run, items, position(items, &image)?))
            }) else { continue };
            if blended(items, at) { continue; }
            // Where the frame shows. A layer that scrolls has a grid of its own,
            // the document's; the others are their window.
            let (fixed, scrolls) = (run.motion == LayerMotion::Fixed, run.motion == LayerMotion::Scroll);
            let delta = frame.anchor.offset(scroll);
            let from = if fixed { scroll } else if scrolls { (0.0, 0.0) } else { origin };
            let shift = rabbithole_layout::paint::sticky_shift(run.motion, origin, scale);
            let (x, y) = ((frame.clip.x + delta.0 - from.0) * scale + shift.0, (frame.clip.y + delta.1 - from.1) * scale + shift.1);
            let (w, h) = (frame.clip.w * scale, frame.clip.h * scale);
            if ![x, y, w, h].iter().all(|v| v.is_finite() && v.abs() < 1.0e9) { continue; }
            // A pixel more on each side: the frame is placed on whole pixels.
            let (left, top) = (outer(x), outer(y));
            let (width, height) = ((w.ceil() + 3.0) as u32, (h.ceil() + 3.0) as u32);
            let corner = if scrolls { ((origin.0 * scale).round() as i32, (origin.1 * scale).round() as i32) } else { (0, 0) };
            let bits = |(x, y): (f32, f32)| (x.to_bits(), y.to_bits());
            let mut place = Place {
                left, top, width, height, scale: scale.to_bits(), motion: run.motion,
                phase: if scrolls { (phase(origin.0 * scale), phase(origin.1 * scale)) } else { (0, 0) },
                origin: if scrolls || fixed { (0, 0) } else { bits(origin) },
                scroll: (0, 0),
                fill: (run.layer == 0).then_some(fill),
            };
            // The items keep their place in the document only in a layer that scrolls.
            let margin = rabbithole_layout::paint::CULL_MARGIN;
            let near = scrolls.then(|| Rect::new(left as f32 / scale - margin, top as f32 / scale - margin, width as f32 / scale + 2.0 * margin, height as f32 / scale + 2.0 * margin));
            let list_now = match &run.items { UnderItems::Range(r) => Some((list_state, nested, r.clone())), UnderItems::Cut(_) => None };
            let mut old = cache.iter().position(|k| k.id == id).map(|i| cache.swap_remove(i));
            let old_scale = old.as_ref().map(|k| k.place.scale);
            let inner = match path.split_first() {
                None => None,
                Some((&child, rest)) => {
                    let known = old.as_mut().and_then(|k| k.inner.take()).filter(|(stamp, _)| *stamp == nested && old_scale == Some(place.scale));
                    match known {
                        Some(known) => Some(known),
                        None => match child_under(&mut self.frames.children[child], rest, &marker, scale) { Some(image) => Some((nested, Arc::new(image))), None => continue },
                    }
                }
            };
            let changed = |old: &Kept| old.list.is_none() || old.list != list_now || Place { scroll: (0, 0), ..old.place } != place;
            let (items, same) = match &mut old {
                Some(old) if !changed(&*old) => (std::mem::take(&mut old.items), true),
                _ => {
                    let items = match &run.items { UnderItems::Range(r) => &self.display_list.items[r.clone()], UnderItems::Cut(items) => items };
                    let Some(items) = with_inner(items, at, inner.as_ref().map(|(_, image)| image.clone()), near) else { continue };
                    (items, false)
                }
            };
            // Fixed content painted into a layer that moves is elsewhere after a scroll.
            if !fixed && items.iter().any(|i| matches!(i, DisplayItem::PushFixed)) { place.scroll = bits(scroll); }
            let pieces = match old {
                Some(old) if old.place == place && !matte::list_animated(&items) => {
                    if same { old.pieces } else {
                        match rabbithole_layout::items_damage(&old.items, &items, (0.0, 0.0)) {
                            Some(damage) if damage.is_empty() => old.pieces,
                            Some(damage) if scrolls => {
                                let touched: Vec<Rect> = damage.iter().map(|r| Rect::new(r.x * scale - 2.0, r.y * scale - 2.0, r.w * scale + 4.0, r.h * scale + 4.0)).collect();
                                old.pieces.into_iter().filter(|((c, r), p)| {
                                    let piece = Rect::new((left + (c * UNDER_PIECE) as i32) as f32, (top + (r * UNDER_PIECE) as i32) as f32, p.width as f32, p.height as f32);
                                    touched.iter().all(|t| t.intersect(&piece).is_empty())
                                }).collect()
                            }
                            _ => Vec::new(),
                        }
                    }
                }
                _ => Vec::new(),
            };
            wanted.push(Wanted { kept: Kept { id, place, items, inner, list: list_now, pieces }, layer: run.layer, corner });
        }

        // The pieces inside the canvas, those in the viewport or nearest to it first.
        let mut order: Vec<(i64, usize, (u32, u32))> = Vec::new();
        for (n, want) in wanted.iter().enumerate() {
            let place = &want.kept.place;
            let (w, h) = if place.motion == LayerMotion::Fixed { viewport } else { size };
            let (x, y) = (place.left - want.corner.0, place.top - want.corner.1);
            let from = if place.motion == LayerMotion::Fixed { (0, 0) } else { (((scroll.0 - origin.0) * scale) as i64, ((scroll.1 - origin.1) * scale) as i64) };
            let side = |start: i32, len: u32, end: u32| {
                let step = i64::from(UNDER_PIECE);
                let first = (-i64::from(start)).max(0) / step;
                let last = (i64::from(end) - i64::from(start)).min(i64::from(len));
                (first as u32, if last <= 0 { 0 } else { ((last + step - 1) / step) as u32 })
            };
            let (cols, rows) = (side(x, place.width, w), side(y, place.height, h));
            for r in rows.0..rows.1 {
                for c in cols.0..cols.1 {
                    // How far outside the viewport it begins.
                    let away = |start: i32, i: u32, from: i64, len: u32| {
                        let at = i64::from(start) + i64::from(i * UNDER_PIECE);
                        (from - at - i64::from(UNDER_PIECE)).max(at - from - i64::from(len)).max(0)
                    };
                    order.push((away(x, c, from.0, viewport.0).max(away(y, r, from.1, viewport.1)), n, (c, r)));
                }
            }
        }
        order.sort_unstable();
        let mut bytes = 0;
        let fixed_origin = (scroll.0 - origin.0, scroll.1 - origin.1);
        let mut made: Vec<Vec<((u32, u32), UnderPiece)>> = wanted.iter().map(|_| Vec::new()).collect();
        for (count, (_, n, (c, r))) in order.into_iter().enumerate() {
            if count >= MAX_UNDER_PIECES { break; }
            let want = &mut wanted[n];
            let place = want.kept.place;
            let (dx, dy) = (c * UNDER_PIECE, r * UNDER_PIECE);
            let offset = (place.left - want.corner.0 + dx as i32, place.top - want.corner.1 + dy as i32);
            let old = want.kept.pieces.iter().position(|p| p.0 == (c, r)).map(|i| want.kept.pieces.swap_remove(i).1);
            let piece = match old {
                Some(old) => UnderPiece { offset, ..old },
                None => {
                    let (width, height) = (UNDER_PIECE.min(place.width - dx), UNDER_PIECE.min(place.height - dy));
                    self.frames.under_rasters += 1;
                    let below = place.fill.map(|fill| [Color::WHITE, fill]);
                    let words = PageLayer::region(&want.kept.items, offset, (width, height), scale, &self.fonts, origin, fixed_origin, place.motion, below);
                    let mut pixels = MatteBuilder::default();
                    for run in words.chunk_by(|a, b| a == b) { pixels.push(run[0], run.len() as u32); }
                    UnderPiece { stamp: next_stamp(), offset, width, height, pixels: pixels.finish() }
                }
            };
            bytes += piece.pixels.wire_bytes();
            if bytes > MAX_UNDER_BYTES { break; }
            made[n].push(((c, r), piece));
        }
        let mut out = Vec::with_capacity(wanted.len());
        for (want, mut pieces) in wanted.into_iter().zip(made) {
            pieces.sort_unstable_by_key(|p| (p.0.1, p.0.0));
            // (One with no piece at all is as if it had no answer.)
            if !pieces.is_empty() && out.len() < MAX_UNDER_FRAMES { out.push(RemoteUnder { id: want.kept.id, layer: want.layer, pieces: pieces.iter().map(|p| p.1.clone()).collect() }); }
            self.frames.under_cache.kept.push(Kept { pieces, ..want.kept });
        }
        out
    }

    /// How many pieces [`Page::remote_frame_unders`] has painted so far.
    #[doc(hidden)]
    pub fn under_rasters(&self) -> u64 { self.frames.under_rasters }
}
