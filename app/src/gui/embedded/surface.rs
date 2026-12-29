//! Browser-only pixel ownership. A child can replace only the parent's
//! marker within the clipped content box. Input uses exactly the pixels
//! copied, so an overlaid foreground or an occluded sibling wins hit tests.

use rabbithole_engine::{MatteThrough, RemoteAnchor, RemoteMatte, gfx::{Canvas, Rect}};

/// How far (per channel) the owner's pixel may be from what its matte
/// predicts and still count as "composed as the matte says".
const MATTE_TOLERANCE: u32 = 3;
/// The same for the partly covered pixels at the edge of a warped frame.
const WARP_EDGE_TOLERANCE: u32 = 12;

/// `t * c / 255`, rounded: one channel of a transmittance applied to a colour.
fn mul(t: u32, c: u32) -> u32 {
    // round(v / 255) without a division (255 is odd, so there are no ties);
    // `mul_matches_the_division` checks every pair.
    let v = t * c + 128;
    (v + (v >> 8)) >> 8
}

/// [`mul`] on two 16-bit lanes at once (`x` holds two channels, one per lane, each below 256): a lane of
/// `t * c + 128` is at most 65153 and the lane sum `v + (v >> 8)` at most 65407, so nothing carries
/// across lanes. `swar_matches_mul` checks every pair.
fn mul2(t: u32, x: u32) -> u32 {
    const LANES: u32 = 0x00ff_00ff;
    let v = x * t + 0x0080_0080;
    let v = v + ((v >> 8) & LANES);
    (v >> 8) & LANES
}

/// `K + t * c` clamped to 255 for the three colour channels of `c` (alpha is dropped), two lanes a time:
/// `k_rb` and `k_ga` are K's red/blue and green lanes (same layout as the lanes of `c & 0x00ff00ff`
/// and `(c >> 8) & 0x00ff00ff`).
fn k_plus_t_times(k_rb: u32, k_ga: u32, t: u32, c: u32) -> u32 {
    const LANES: u32 = 0x00ff_00ff;
    let clamp = |s: u32| (s | ((s >> 8) & 0x0001_0001) * 255) & LANES;
    let rb = clamp(mul2(t, c & LANES) + k_rb);
    let ga = clamp(mul2(t, (c >> 8) & LANES) + k_ga);
    rb | ((ga << 8) & 0x0000_ff00)
}

fn channels(rgb: u32) -> [u32; 3] { [(rgb >> 16) & 255, (rgb >> 8) & 255, rgb & 255] }

fn pack([r, g, b]: [u32; 3]) -> u32 { (r.min(255) << 16) | (g.min(255) << 8) | b.min(255) }

/// Locate the subframe and its clip on the same pixel grid as the
/// owner's raster. A fixed subframe is still confined to the owner.
pub(super) fn placement(rect: Rect, clip: Rect, anchor: RemoteAnchor, parent: (f32, f32), scroll: (f32, f32),
    parent_clip: Rect, scale: f32, baked_at: Option<(f32, f32)>) -> ((f32, f32), Rect)
{
    // A flattened marker keeps its painted offset until the next raster.
    let delta = anchor.offset(baked_at.unwrap_or(scroll));
    let offset = (scroll.0 - delta.0, scroll.1 - delta.1);
    let x = parent.0 + ((rect.x - offset.0) * scale).round();
    let y = parent.1 + ((rect.y - offset.1) * scale).round();
    let visible = Rect::new(x + (clip.x - rect.x) * scale, y + (clip.y - rect.y) * scale, clip.w * scale, clip.h * scale);
    ((x, y), visible.intersect(&parent_clip))
}

/// Where the picture of a page starts when it is shown in `area`.
pub(super) fn page_corner(area: Rect) -> (f32, f32) { (area.x.floor(), area.y.floor()) }

/// The device pixels that the owner's raster covers in full with the subframe
/// placed by [`placement`] (same arguments). The raster has the box at its
/// fractional position: the pixels at an edge are mixed with what is around it.
pub(super) fn painted(rect: Rect, clip: Rect, anchor: RemoteAnchor, parent: (f32, f32), scroll: (f32, f32),
    scale: f32, baked_at: Option<(f32, f32)>) -> Rect
{
    let delta = anchor.offset(baked_at.unwrap_or(scroll));
    let offset = (scroll.0 - delta.0, scroll.1 - delta.1);
    // A scroll between two pixels is in the raster, or rounded when it is shown.
    let axis = |parent: f32, clip: f32, size: f32, offset: f32| {
        let (a, b) = ((clip - offset) * scale, clip * scale - (offset * scale).round());
        let (from, to) = (parent.round() + a.max(b).ceil(), parent.round() + (a.min(b) + size * scale).floor());
        (from, (to - from).max(0.0))
    };
    let ((x, w), (y, h)) = (axis(parent.0, clip.x, clip.w, offset.0), axis(parent.1, clip.y, clip.h, offset.1));
    Rect::new(x, y, w, h)
}

#[derive(Default)]
pub(super) struct Surface {
    width: usize,
    height: usize,
    ownership: Vec<u8>,
    /// Source columns for a bounded raster displayed at the window scale.
    columns: Vec<usize>,
    /// Full rows that may carry ownership tags from the last composition.
    written: Option<std::ops::Range<usize>>,
    /// Per-pixel accumulation for documents composed through a matte that
    /// have children of their own: what the pixel shows is
    /// `A + T * (the document's raster)`, per channel. `T` is `0x00RRGGBB`
    /// and zero (the cleared value) means "not recorded": identity, that is
    /// `A == 0` and `T == 255`. Allocated on the first matte write that asks
    /// for it, cleared with the ownership rows, never per frame.
    plane_a: Vec<u32>,
    plane_t: Vec<u32>,
    /// Pixels a document composed although an occluder above them keeps the
    /// input with the owner: the token of that document (0: none). Its own
    /// children still compose there; only the ownership tag stays behind.
    plane_by: Vec<u8>,
    /// Rows of `plane_t` that may be non-zero.
    plane_rows: Option<std::ops::Range<usize>>,
    /// Tokens (bit set) with at least one recorded pixel this composition.
    planar: [u128; 2],
    /// The occluders of the matte being composed, as absolute pixel rects.
    occluders: Vec<(i64, i64, i64, i64)>,
    /// Scratch rows of `put_composed`: the child's samples for a scaled source, and
    /// the occluder mask (zero between rows).
    row_src: Vec<u32>,
    row_occ: Vec<u8>,
}

impl Surface {
    pub(super) fn reset(&mut self, canvas: &Canvas) -> bool {
        let Some(len) = (canvas.width as usize).checked_mul(canvas.height as usize) else { return false };
        if len == 0 || len > 16 * 1024 * 1024 || len > canvas.data.len() { return false; }
        if self.width == canvas.width as usize && self.height == canvas.height as usize {
            if let Some(rows) = self.written.take() {
                self.ownership[rows].fill(0);
            }
            if let Some(rows) = self.plane_rows.take() {
                self.plane_by[rows.clone()].fill(0);
                self.plane_t[rows].fill(0);
            }
        } else {
            self.plane_a = Vec::new();
            self.plane_t = Vec::new();
            self.plane_by = Vec::new();
            self.plane_rows = None;
            self.width = canvas.width as usize;
            self.height = canvas.height as usize;
            self.ownership.clear();
            self.ownership.resize(len, 0);
            self.written = None;
        }
        self.planar = [0; 2];
        true
    }

    pub(super) fn hit(&self, x: f32, y: f32) -> Option<u8> {
        if !(0.0..self.width as f32).contains(&x) || !(0.0..self.height as f32).contains(&y) {
            return None;
        }
        self.ownership.get(y as usize * self.width + x as usize).copied()
    }

    /// Every pixel touched by an overlay must belong to the same layer,
    /// including pixels under the text and the edges of the rectangle.
    pub(super) fn owns(&self, token: u8, rect: Rect) -> bool {
        if token == 0 || ![rect.x, rect.y, rect.w, rect.h].iter().all(|v| v.is_finite())
            || rect.is_empty() || rect.x < 0.0 || rect.y < 0.0
            || rect.right() > self.width as f32 || rect.bottom() > self.height as f32 {
            return false;
        }
        let (x, y) = (rect.x.floor() as usize, rect.y.floor() as usize);
        let (right, bottom) = (rect.right().ceil() as usize, rect.bottom().ceil() as usize);
        x < right && y < bottom && (y..bottom).all(|row| {
            let at = row * self.width;
            self.ownership[at + x..at + right].iter().all(|&owner| owner == token)
        })
    }

    pub(super) fn bytes(&self) -> usize {
        self.ownership.capacity() + self.columns.capacity() * std::mem::size_of::<usize>()
            + (self.plane_a.capacity() + self.plane_t.capacity()) * 4 + self.plane_by.capacity()
            + self.occluders.capacity() * std::mem::size_of::<(i64, i64, i64, i64)>()
            + self.row_src.capacity() * 4 + self.row_occ.capacity()
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn put(
        &mut self, dst: &mut Canvas, src: &Canvas, origin: (f32, f32), clip: Rect,
        marker: u32, owner: u8, token: u8,
    ) -> bool {
        self.put_sized(dst, src, (src.width, src.height), origin, clip, marker, owner, token)
    }

    /// The integer origin and the destination box (device px) a child at
    /// `origin` of `size` may write, or `None` when nothing can be written.
    /// Remembers the rows as possibly tagged for the next reset.
    #[allow(clippy::too_many_arguments)]
    fn bounds(&mut self, dst: &Canvas, src: &Canvas, size: (u32, u32), origin: (f32, f32), clip: Rect, owner: u8, token: u8)
        -> Option<(i64, i64, i64, i64, i64, i64)>
    {
        if size.0 == 0 || size.1 == 0 || token == 0 || token == owner || self.width != dst.width as usize || self.height != dst.height as usize
            || ![origin.0, origin.1, clip.x, clip.y, clip.w, clip.h].iter().all(|f| f.is_finite())
            || clip.is_empty() || src.width == 0 || src.height == 0 {
            return None;
        }
        let (x, y) = (origin.0.round() as i64, origin.1.round() as i64);
        let x0 = (clip.x.ceil() as i64).max(x).max(0);
        let y0 = (clip.y.ceil() as i64).max(y).max(0);
        let x1 = (clip.right().floor() as i64).min(x.saturating_add(i64::from(size.0))).min(self.width as i64);
        let y1 = (clip.bottom().floor() as i64).min(y.saturating_add(i64::from(size.1))).min(self.height as i64);
        if x1 <= x0 || y1 <= y0 { return None; }
        // Clear all possibly written rows on the next reset, including
        // those of clipped siblings, before using any tags for input.
        let rows = y0 as usize * self.width..y1 as usize * self.width;
        self.written = Some(match self.written.take() {
            Some(old) => old.start.min(rows.start)..old.end.max(rows.end),
            None => rows,
        });
        Some((x, y, x0, y0, x1, y1))
    }

    /// A resizing player has no pixels yet. Keep only the exact, exposed
    /// markers identifiable during the gap. This neither writes the canvas
    /// nor authorizes dispatch to the child.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn mark_gap(
        &mut self, dst: &Canvas, size: (u32, u32), origin: (f32, f32), clip: Rect,
        marker: u32, owner: u8, token: u8,
    ) -> bool {
        if self.is_planar(owner) { return false; }
        let Some((_, _, x0, y0, x1, y1)) = self.bounds(dst, dst, size, origin, clip, owner, token) else { return false };
        let mut any = false;
        for dy in y0..y1 {
            let at = dy as usize * self.width + x0 as usize;
            let row = at..at + (x1 - x0) as usize;
            for (&pixel, tag) in dst.data[row.clone()].iter().zip(&mut self.ownership[row]) {
                if *tag == owner && pixel & 0x00ff_ffff == marker {
                    *tag = token;
                    any = true;
                }
            }
        }
        any
    }

    /// The clip, ownership tags and origin are always in device pixels.
    /// Sample only the child image. Even for a smaller raster every
    /// destination pixel must still be a marker owned by the parent.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn put_sized(
        &mut self, dst: &mut Canvas, src: &Canvas, size: (u32, u32), origin: (f32, f32), clip: Rect,
        marker: u32, owner: u8, token: u8,
    ) -> bool {
        let Some((x, y, x0, y0, x1, y1)) = self.bounds(dst, src, size, origin, clip, owner, token) else { return false };
        let mut any = false;
        let scaled = size != (src.width, src.height);
        let sample = |at: i64, from: u32, to: u32| {
            ((at as u64 * u64::from(from) + u64::from(from / 2)) / u64::from(to)) as usize
        };
        if scaled {
            self.columns.clear();
            self.columns.extend((x0..x1).map(|dx| sample(dx - x, src.width, size.0)));
        }
        let len = (x1 - x0) as usize;
        for dy in y0..y1 {
            let at = dy as usize * self.width + x0 as usize;
            let pixels = &mut dst.data[at..at + len];
            let tags = &mut self.ownership[at..at + len];
            if scaled {
                let start = sample(dy - y, src.height, size.1) * src.width as usize;
                let row = &src.data[start..start + src.width as usize];
                for ((pixel, tag), &column) in pixels.iter_mut().zip(tags).zip(&self.columns) {
                    if *tag == owner && *pixel & 0x00ff_ffff == marker {
                        *pixel = row[column];
                        *tag = token;
                        any = true;
                    }
                }
                continue;
            }
            let source = (dy - y) as usize * src.width as usize + (x0 - x) as usize;
            let row = &src.data[source..source + len];
            // Most visible rows belong entirely to this child. The OR of
            // all differences is zero only when every marker and owner
            // matches. Check the first pixel cheaply on fully covered rows.
            if pixels[0] & 0x00ff_ffff == marker && tags[0] == owner
                && pixels.iter().fold(0, |diff, &p| diff | ((p & 0x00ff_ffff) ^ marker)) == 0
                && tags.iter().fold(0, |diff, &t| diff | (t ^ owner)) == 0
            {
                pixels.copy_from_slice(row);
                tags.fill(token);
                any = true;
                continue;
            }
            // A foreground or sibling overlaps part of the row.
            for ((pixel, tag), &src) in pixels.iter_mut().zip(tags.iter_mut()).zip(row) {
                let mine = (*tag == owner) & (*pixel & 0x00ff_ffff == marker);
                *pixel = if mine { src } else { *pixel };
                *tag = if mine { token } else { *tag };
                any |= mine;
            }
        }
        any
    }

    pub(super) fn is_planar(&self, token: u8) -> bool { self.planar[usize::from(token >> 7)] >> (token & 127) & 1 != 0 }

    /// Compose a child like [`put_sized`](Self::put_sized) and, where the
    /// owner's `matte` says how the owner's own layers changed the child's
    /// marker, under them too. Without a matte and under an owner that was
    /// not itself composed through one, this is exactly `put_sized`.
    ///
    /// Returns `(owned, composed)`: the child owns input pixels, or only
    /// composed some under occluders (its children still need its layer).
    ///
    /// Everything is per pixel and only on pixels tagged `owner` (or composed
    /// by `owner` under an occluder, see `plane_by`). Let `D` be
    /// the destination pixel, `M` the marker, `c` the child's sample, and
    /// `(A, Tp)` what the owner's own composition recorded for the pixel
    /// (zero `Tp` means identity: `A = 0`, `Tp = 255`; see `plane_t`).
    /// - Inside the matte `(K, Tm)`: when `Tm == 0` the owner covers the
    ///   child completely, leave `D` and the tag. When `D` is not within
    ///   [`MATTE_TOLERANCE`] of `A + Tp * (K + Tm * M)` the owner composed
    ///   something the matte does not explain (a scroll ahead of a repaint):
    ///   leave `D` and the tag. Otherwise `D = A + Tp * (K + Tm * c)` and,
    ///   outside `occluders`, the pixel is the child's (token); under one
    ///   the tag stays with the owner (input goes there) but `plane_by`
    ///   remembers the child as the pixel's composer. With
    ///   `record` the pixel then remembers `A' = A + Tp * K` and
    ///   `Tp' = Tp * Tm`, so a grandchild with its own matte composes as
    ///   `A' + Tp' * (K2 + Tm2 * g)`.
    /// - Outside the matte: identity pixels follow the old rule (exactly the
    ///   marker); a recorded pixel `(A, Tp)` must be within tolerance of
    ///   `A + Tp * M` and becomes `A + Tp * c`, inheriting `(A, Tp)`, so the
    ///   marker rule below a matte-composed parent composes as `A + Tp * g`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn put_composed(
        &mut self, dst: &mut Canvas, src: &Canvas, size: (u32, u32), origin: (f32, f32), clip: Rect,
        marker: u32, owner: u8, token: u8, matte: Option<&RemoteMatte>, record: bool,
    ) -> (bool, bool) {
        let planar = self.is_planar(owner);
        if matte.is_none() && !planar {
            let owned = self.put_sized(dst, src, size, origin, clip, marker, owner, token);
            return (owned, owned);
        }
        let Some((x, y, x0, y0, x1, y1)) = self.bounds(dst, src, size, origin, clip, owner, token) else { return (false, false) };
        let width = self.width;
        let m = channels(marker);
        // The matte rectangle (absolute px) and its occluders, once per call.
        let placed = matte.filter(|m| m.width > 0 && m.height > 0
            && m.pixels.len() as u64 == u64::from(m.width) * u64::from(m.height)
            && m.tint.as_ref().is_none_or(|t| t.len() == m.pixels.len()))
            .map(|m| (m, x + i64::from(m.offset.0), y + i64::from(m.offset.1)));
        self.occluders.clear();
        if let Some((m, mx, my)) = placed {
            self.occluders.extend(m.occluders.iter().map(|&(ox, oy, ow, oh)|
                (mx + i64::from(ox), my + i64::from(oy), mx + i64::from(ox) + i64::from(ow), my + i64::from(oy) + i64::from(oh))));
        }
        if (record || planar) && self.plane_t.len() != width * self.height {
            self.plane_a = vec![0; width * self.height];
            self.plane_t = vec![0; width * self.height];
            self.plane_by = vec![0; width * self.height];
        }
        if record || planar {
            let rows = y0 as usize * width..y1 as usize * width;
            self.plane_rows = Some(match self.plane_rows.take() {
                Some(old) => old.start.min(rows.start)..old.end.max(rows.end),
                None => rows,
            });
        }
        let scaled = size != (src.width, src.height);
        let sample = |at: i64, from: u32, to: u32| ((at as u64 * u64::from(from) + u64::from(from / 2)) / u64::from(to)) as usize;
        if scaled {
            self.columns.clear();
            self.columns.extend((x0..x1).map(|dx| sample(dx - x, src.width, size.0)));
        }
        let rowlen = (x1 - x0) as usize;
        // Per-row scratch, taken out of `self` so the loops can borrow its other fields.
        let mut cbuf = std::mem::take(&mut self.row_src);
        let mut occ = std::mem::take(&mut self.row_occ);
        // `occ` is all zero between rows and calls.
        if occ.len() < rowlen { occ.resize(rowlen, 0); }
        if scaled { cbuf.resize(rowlen, 0); }
        let general = planar || record;
        // Dense rows of the matte, and the run of the matte the previous row ended in.
        let (mut mbuf, mut tbuf, mut run): (Vec<u32>, Vec<u32>, usize) = (Vec::new(), Vec::new(), 0);
        let (mut any, mut seen, mut recorded) = (false, false, false);
        for dy in y0..y1 {
            let srow = (if scaled { sample(dy - y, src.height, size.1) } else { (dy - y) as usize }) * src.width as usize;
            let crow: &[u32] = if scaled {
                for (v, &col) in cbuf.iter_mut().zip(&self.columns) { *v = src.data[srow + col]; }
                &cbuf
            } else {
                let from = srow + (x0 - x) as usize;
                &src.data[from..from + rowlen]
            };
            // Where this row meets the matte: pixels `ms..me` (relative to x0), which
            // start at index `from` of the matte's planes.
            let (mut ms, mut me, mut from, mut row_matte): (usize, usize, usize, Option<&RemoteMatte>) = (rowlen, rowlen, 0, None);
            if let Some((mt, mx, my)) = placed.filter(|&(mt, _, my)| dy >= my && dy < my + i64::from(mt.height)) {
                let (lo, hi) = (x0.max(mx), x1.min(mx + i64::from(mt.width)));
                if lo < hi {
                    (ms, me) = ((lo - x0) as usize, (hi - x0) as usize);
                    from = (dy - my) as usize * mt.width as usize + (lo - mx) as usize;
                    row_matte = Some(mt);
                }
            }
            // Dense words of the row, for the per-pixel loops (tinted mattes, recorded planes).
            let dense = row_matte.is_some() && (general || row_matte.is_some_and(|mt| mt.tint.is_some()));
            let (mut mrow, mut trow): (&[u32], Option<&[u32]>) = (&[], None);
            if let (true, Some(mt)) = (dense, row_matte) {
                mbuf.resize(me - ms, 0);
                mt.pixels.copy_to(from, &mut mbuf);
                mrow = &mbuf;
                if let Some(t) = &mt.tint {
                    tbuf.resize(me - ms, 0);
                    t.copy_to(from, &mut tbuf);
                    trow = Some(&tbuf);
                }
            }
            // Occluder spans over the matte part of the row, as a mask.
            let mut marked = false;
            if ms < me {
                for &(l, t, r, b) in &self.occluders {
                    if dy < t || dy >= b { continue; }
                    let (lo, hi) = (l.max(x0 + ms as i64), r.min(x0 + me as i64));
                    if lo < hi { occ[(lo - x0) as usize..(hi - x0) as usize].fill(1); marked = true; }
                }
            }
            let at = dy as usize * width + x0 as usize;
            let pixels = &mut dst.data[at..at + rowlen];
            let tags = &mut self.ownership[at..at + rowlen];
            if general {
                let (pa, pt, pby) = (&mut self.plane_a[at..at + rowlen], &mut self.plane_t[at..at + rowlen], &mut self.plane_by[at..at + rowlen]);
                for j in 0..rowlen {
                    // The owner's pixel, or one the owner composed under an occluder.
                    let visual = planar && owner != 0 && tags[j] != owner && pby[j] == owner;
                    if tags[j] != owner && !visual { continue; }
                    let (c, d) = (crow[j], pixels[j]);
                    let identity = !planar || pt[j] == 0;
                    let (a, tp) = if identity { ([0; 3], [255; 3]) } else { (channels(pa[j]), channels(pt[j])) };
                    if j < ms || j >= me {
                        // The old marker rule, composed under a recorded parent pixel.
                        if identity {
                            if d & 0x00ff_ffff != marker { continue; }
                            pixels[j] = c;
                            tags[j] = token;
                            any = true;
                            seen = true;
                            continue;
                        }
                        let want = [0, 1, 2].map(|k| a[k] + mul(tp[k], m[k]));
                        let have = channels(d);
                        if (0..3).any(|k| have[k].abs_diff(want[k].min(255)) > MATTE_TOLERANCE) { continue; }
                        let cc = channels(c);
                        pixels[j] = (d & 0xff00_0000) | pack([0, 1, 2].map(|k| a[k] + mul(tp[k], cc[k])));
                        if visual { pby[j] = token; } else { tags[j] = token; any = true; }
                        if record {
                            pa[j] = pack(a);
                            pt[j] = pack(tp);
                            recorded = true;
                        }
                        seen = true;
                        continue;
                    }
                    let word = mrow[j - ms];
                    let tt = word >> 24;
                    if tt == 0 { continue; }
                    let k = channels(word);
                    let tm = match trow { Some(t) => channels(t[j - ms]), None => [tt; 3] };
                    let want = [0, 1, 2].map(|q| a[q] + mul(tp[q], (k[q] + mul(tm[q], m[q])).min(255)));
                    let have = channels(d);
                    if (0..3).any(|q| have[q].abs_diff(want[q].min(255)) > MATTE_TOLERANCE) { continue; }
                    let cc = channels(c);
                    let shown = [0, 1, 2].map(|q| (k[q] + mul(tm[q], cc[q])).min(255));
                    pixels[j] = (d & 0xff00_0000) | pack([0, 1, 2].map(|q| a[q] + mul(tp[q], shown[q])));
                    // Under an occluder the input stays with the owner, but the
                    // pixel is composed and its children compose through it.
                    let occluded = visual || occ[j] != 0;
                    if occluded { if record { pby[j] = token; } } else { tags[j] = token; any = true; }
                    seen = true;
                    if record {
                        let t = [0, 1, 2].map(|q| mul(tp[q], tm[q]));
                        pa[j] = pack([0, 1, 2].map(|q| a[q] + mul(tp[q], k[q])));
                        pt[j] = if t == [0; 3] { 1 } else { pack(t) };
                        recorded = true;
                    }
                }
            } else {
                // Identity parent, nothing to record: the plain marker rule outside the
                // matte and, inside it, only the matte's own arithmetic per pixel.
                let owned = marker_run(&mut pixels[..ms], &mut tags[..ms], &crow[..ms], marker, owner, token);
                let owned_tail = marker_run(&mut pixels[me..], &mut tags[me..], &crow[me..], marker, owner, token);
                any |= owned | owned_tail;
                seen |= owned | owned_tail;
                let (mut hit, mut tagged) = (false, false);
                if trow.is_some() {
                    (hit, tagged) = matte_run(&mut pixels[ms..me], &mut tags[ms..me], &crow[ms..me], mrow, trow, &occ[ms..me], m, owner, token);
                } else if let Some(mt) = row_matte {
                    // Run by run: a dimmer is one run, a fractional edge adds a few short ones.
                    let runs = mt.pixels.runs();
                    while runs[run].0 as usize <= from { run += 1; }
                    let (mut at, end) = (from, from + (me - ms));
                    while at < end {
                        let (stop, word) = runs[run];
                        let to = (stop as usize).min(end);
                        let (a, b) = (ms + at - from, ms + to - from);
                        let (h, t) = const_run(&mut pixels[a..b], &mut tags[a..b], &crow[a..b], &occ[a..b], word, m, owner, token);
                        hit |= h;
                        tagged |= t;
                        at = to;
                        if to == stop as usize { run += 1; }
                    }
                }
                any |= tagged;
                seen |= hit;
            }
            if marked { occ[ms..me].fill(0); }
        }
        // Where the owner shows nothing of the frame and nothing above it takes the pointer, the frame still does.
        if let Some((mt, mx, my)) = placed.filter(|(mt, ..)| mt.through != MatteThrough::No) {
            if self.claim_through(dst, mt, (mx, my), (x0, y0, x1, y1), owner, token) { any = true; seen = true; }
        }
        self.row_src = cbuf;
        self.row_occ = occ;
        if recorded { self.planar[usize::from(token >> 7)] |= 1 << (token & 127); }
        (any, seen)
    }
}

impl Surface {
    /// Give the child the input of the owner's pixels the matte hides (`through`): `Clear`: those with
    /// `T = 0` that the owner painted as `K` (within tolerance); `Blind`: all of the matte. Never under
    /// an occluder. Nothing is composed: the owner's pixels stay exactly as they are. Run after the
    /// matte's own composition, whose pixels are no longer the owner's.
    fn claim_through(&mut self, dst: &Canvas, m: &RemoteMatte, (mx, my): (i64, i64), (x0, y0, x1, y1): (i64, i64, i64, i64), owner: u8, token: u8) -> bool {
        let (lo, hi) = (x0.max(mx), x1.min(mx + i64::from(m.width)));
        if lo >= hi { return false; }
        let mut words = vec![0u32; (hi - lo) as usize];
        let mut covered = vec![false; (hi - lo) as usize];
        let mut any = false;
        for dy in y0.max(my)..y1.min(my + i64::from(m.height)) {
            if m.through == MatteThrough::Clear { m.pixels.copy_to((dy - my) as usize * m.width as usize + (lo - mx) as usize, &mut words); }
            covered.fill(false);
            for &(l, t, r, b) in &self.occluders {
                let (a, z) = (l.max(lo), r.min(hi));
                if dy >= t && dy < b && a < z { covered[(a - lo) as usize..(z - lo) as usize].fill(true); }
            }
            for dx in lo..hi {
                let at = dy as usize * self.width + dx as usize;
                if self.ownership[at] != owner || covered[(dx - lo) as usize] { continue; }
                if m.through == MatteThrough::Clear {
                    let word = words[(dx - lo) as usize];
                    let (k, have) = (channels(word), channels(dst.data[at]));
                    if word >> 24 != 0 || (0..3).any(|q| have[q].abs_diff(k[q]) > MATTE_TOLERANCE) { continue; }
                }
                self.ownership[at] = token;
                any = true;
            }
        }
        any
    }

    /// Compose a child drawn under a rotation, scale or skew: `matte.xform`
    /// maps a device pixel relative to `origin` to the child's raster (at
    /// `size`, the box the child is shown in). Inside the matte, for every
    /// pixel the owner painted as `K + T * marker` (within [`MATTE_TOLERANCE`]),
    /// the pixel becomes `K + T * child` with the child sampled bilinearly at
    /// the pixel's centre. A pixel whose sample falls more than a pixel
    /// outside the child, or that is not the owner's marker mix, is left alone.
    /// The pixels written belong to `token` except under an occluder (input
    /// stays with the owner there). Only an owner without per-pixel records is
    /// supported: a warped frame below a matte-composed parent is not composed.
    /// Returns `(owned, composed)` like [`put_composed`](Self::put_composed).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn put_warped(
        &mut self, dst: &mut Canvas, src: &Canvas, size: (u32, u32), origin: (f32, f32), clip: Rect,
        marker: u32, owner: u8, token: u8, matte: &RemoteMatte,
    ) -> (bool, bool) {
        let Some(a) = matte.xform else { return (false, false) };
        if size.0 == 0 || size.1 == 0 || token == 0 || token == owner || self.is_planar(owner)
            || self.width != dst.width as usize || self.height != dst.height as usize
            || src.width == 0 || src.height == 0 || src.data.len() < src.width as usize * src.height as usize
            || ![origin.0, origin.1, clip.x, clip.y, clip.w, clip.h].iter().all(|f| f.is_finite())
            || !a.iter().all(|v| v.is_finite() && v.abs() < 1.0e7)
            || clip.is_empty() || matte.width == 0 || matte.height == 0
            || matte.pixels.len() as u64 != u64::from(matte.width) * u64::from(matte.height)
            || matte.tint.as_ref().is_some_and(|t| t.len() != matte.pixels.len()) {
            return (false, false);
        }
        let (x, y) = (origin.0.round() as i64, origin.1.round() as i64);
        let (mx, my) = (x + i64::from(matte.offset.0), y + i64::from(matte.offset.1));
        // The clip is the bounding box of a shape that cuts through pixels: round outwards.
        let x0 = (clip.x.floor() as i64).max(mx).max(0);
        let y0 = (clip.y.floor() as i64).max(my).max(0);
        let x1 = (clip.right().ceil() as i64).min(mx + i64::from(matte.width)).min(self.width as i64);
        let y1 = (clip.bottom().ceil() as i64).min(my + i64::from(matte.height)).min(self.height as i64);
        if x1 <= x0 || y1 <= y0 { return (false, false); }
        let rows = y0 as usize * self.width..y1 as usize * self.width;
        self.written = Some(match self.written.take() {
            Some(old) => old.start.min(rows.start)..old.end.max(rows.end),
            None => rows,
        });
        let width = self.width;
        let m = channels(marker);
        // Source pixels per target pixel (a child kept at a smaller backing store).
        let (kx, ky) = (src.width as f32 / size.0 as f32, src.height as f32 / size.1 as f32);
        let (sw, sh) = (src.width as i64, src.height as i64);
        let (fw, fh) = (size.0 as f32, size.1 as f32);
        let occluders: Vec<(i64, i64, i64, i64)> = matte.occluders.iter().map(|&(ox, oy, ow, oh)|
            (mx + i64::from(ox), my + i64::from(oy), mx + i64::from(ox) + i64::from(ow), my + i64::from(oy) + i64::from(oh))).collect();
        let (mut any, mut seen) = (false, false);
        let mut occ: Vec<(i64, i64)> = Vec::new();
        // The run-length matte rows, expanded one row at a time.
        let (mut mbuf, mut tbuf) = (vec![0u32; (x1 - x0) as usize], vec![0u32; if matte.tint.is_some() { (x1 - x0) as usize } else { 0 }]);
        for dy in y0..y1 {
            let at = dy as usize * width + x0 as usize;
            let len = (x1 - x0) as usize;
            let pixels = &mut dst.data[at..at + len];
            let tags = &mut self.ownership[at..at + len];
            let mat = (dy - my) as usize * matte.width as usize + (x0 - mx) as usize;
            matte.pixels.copy_to(mat, &mut mbuf);
            let mrow = &mbuf[..];
            let trow = matte.tint.as_ref().map(|t| { t.copy_to(mat, &mut tbuf); &tbuf[..] });
            // The child position of this row's first pixel centre, and its step per pixel.
            let (u, v) = ((x0 - x) as f32 + 0.5, (dy - y) as f32 + 0.5);
            let (mut cx, mut cy) = (a[0] * u + a[2] * v + a[4], a[1] * u + a[3] * v + a[5]);
            occ.clear();
            occ.extend(occluders.iter().filter(|o| dy >= o.1 && dy < o.3).map(|o| (o.0, o.2)));
            // The marker mix of the last word seen: a run of one word decides once.
            let (mut cur, mut ck, mut ctm, mut cwant, mut cwant_px, mut ctol, mut straight) = (u32::MAX, [0u32; 3], [0u32; 3], [0u32; 3], 0u32, 0u32, false);
            for j in 0..len {
                let (px, py) = (cx, cy);
                // Outside the child (more than a pixel): nothing to compose. The sums
                // accumulate exactly as before; once a coordinate is out and moving
                // further away (adding a non-positive step never raises it), the rest of
                // the row is out as well.
                if px < -1.0 || py < -1.0 || px > fw + 1.0 || py > fh + 1.0 {
                    if (px < -1.0 && a[0] <= 0.0) || (px > fw + 1.0 && a[0] >= 0.0) || (py < -1.0 && a[1] <= 0.0) || (py > fh + 1.0 && a[1] >= 0.0) { break; }
                    cx += a[0];
                    cy += a[1];
                    continue;
                }
                cx += a[0];
                cy += a[1];
                if tags[j] != owner { continue; }
                let word = mrow[j];
                if word >> 24 == 0 { continue; }
                // A tint differs per pixel; otherwise the same word is the same arithmetic.
                if trow.is_some() || word != cur {
                    let tt = word >> 24;
                    ck = channels(word);
                    ctm = match trow { Some(t) => channels(t[j]), None => [tt; 3] };
                    cwant = [0, 1, 2].map(|q| (ck[q] + mul(ctm[q], m[q])).min(255));
                    cwant_px = (cwant[0] << 16) | (cwant[1] << 8) | cwant[2];
                    // The anti-aliased edge of a turned box is not exactly linear in the
                    // marker (the owner resamples its placeholder): allow more there.
                    ctol = if tt >= 250 && trow.is_none() { MATTE_TOLERANCE } else { WARP_EDGE_TOLERANCE };
                    // Nothing behind a fully opaque matte: the child's colour as it is (`mul(255, c) == c`).
                    straight = ck == [0; 3] && ctm == [255; 3];
                    cur = word;
                }
                let d = pixels[j];
                if (d ^ cwant_px) & 0x00ff_ffff != 0 {
                    let have = channels(d);
                    if (0..3).any(|q| have[q].abs_diff(cwant[q]) > ctol) { continue; }
                }
                // Bilinear at the pixel centre; the border pixels extend by one pixel.
                let (sx, sy) = ((px * kx - 0.5).clamp(0.0, (sw - 1) as f32), (py * ky - 0.5).clamp(0.0, (sh - 1) as f32));
                let (ix, iy) = (sx as usize, sy as usize);
                let (fx, fy) = (((sx - ix as f32) * 256.0) as u32, ((sy - iy as f32) * 256.0) as u32);
                let (ix1, iy1) = ((ix + 1).min(sw as usize - 1), (iy + 1).min(sh as usize - 1));
                let stride = src.width as usize;
                let (r0, r1) = (&src.data[iy * stride..iy * stride + stride], &src.data[iy1 * stride..iy1 * stride + stride]);
                let (p00, p10, p01, p11) = (r0[ix], r0[ix1], r1[ix], r1[ix1]);
                // Red and blue in the two halves of a u64 (each lane stays below 2^32), green alone.
                let spread = |p: u32| u64::from(p & 0xff) | (u64::from((p >> 16) & 255) << 32);
                let (wx0, wx1, wy0, wy1) = (u64::from(256 - fx), u64::from(fx), u64::from(256 - fy), u64::from(fy));
                let top = spread(p00) * wx0 + spread(p10) * wx1;
                let bottom = spread(p01) * wx0 + spread(p11) * wx1;
                let rb = (top * wy0 + bottom * wy1 + 0x0000_8000_0000_8000) >> 16;
                let (cb, cr) = ((rb & 255) as u32, ((rb >> 32) & 255) as u32);
                let g = |p: u32| (p >> 8) & 255;
                let gt = g(p00) * (256 - fx) + g(p10) * fx;
                let gb = g(p01) * (256 - fx) + g(p11) * fx;
                let cg = (gt * (256 - fy) + gb * fy + 32768) >> 16;
                let cc = [cr, cg, cb];
                pixels[j] = (d & 0xff00_0000) | if straight { (cr << 16) | (cg << 8) | cb } else { pack([0, 1, 2].map(|q| ck[q] + mul(ctm[q], cc[q]))) };
                seen = true;
                let abs = x0 + j as i64;
                if !occ.iter().any(|&(l, r)| abs >= l && abs < r) { tags[j] = token; any = true; }
            }
        }
        (any, seen)
    }
}

/// The marker rule over a run: an owner pixel that is exactly the marker becomes the child's.
fn marker_run(pixels: &mut [u32], tags: &mut [u8], child: &[u32], marker: u32, owner: u8, token: u8) -> bool {
    let mut any = false;
    for ((p, t), &c) in pixels.iter_mut().zip(tags.iter_mut()).zip(child) {
        let mine = (*t == owner) & (*p & 0x00ff_ffff == marker);
        if mine { *p = c; *t = token; }
        any |= mine;
    }
    any
}

/// `matte_run` for one non-zero word `(K, tt)`: `K + tt * child` per channel. The run goes in
/// chunks: a chunk whose pixels are all exactly what the owner composed, owned and not under an
/// occluder (nearly every chunk of a dimmer) is checked with a few folds and written with plain
/// integer arithmetic that vectorizes; any other chunk takes the per-pixel rule with its tolerance.
#[allow(clippy::too_many_arguments)]
fn uniform_run(pixels: &mut [u32], tags: &mut [u8], child: &[u32], occ: &[u8], word: u32, m: [u32; 3], owner: u8, token: u8) -> (bool, bool) {
    const CHUNK: usize = 64;
    let tt = word >> 24;
    let k = [(word >> 16) & 255, (word >> 8) & 255, word & 255];
    let want = [0, 1, 2].map(|q| (k[q] + mul(tt, m[q])).min(255));
    let want_px = (want[0] << 16) | (want[1] << 8) | want[2];
    let (k_rb, k_ga) = ((k[0] << 16) | k[2], k[1]);
    let (mut seen, mut tagged) = (false, false);
    let chunks = pixels.chunks_mut(CHUNK).zip(tags.chunks_mut(CHUNK)).zip(child.chunks(CHUNK)).zip(occ.chunks(CHUNK));
    for (((p, t), c), o) in chunks {
        // Nearly every chunk of a dimmer is exact: the owner's colour, owned, no occluder. A separate
        // check pass and a store pass each vectorize; fusing them into one loop does not (measured).
        let exact = p.iter().fold(0, |acc, &d| acc | ((d & 0x00ff_ffff) ^ want_px)) == 0
            && t.iter().fold(0, |acc, &g| acc | (g ^ owner)) == 0
            && o.iter().fold(0, |acc, &g| acc | g) == 0;
        if exact {
            for (d, &c) in p.iter_mut().zip(c) { *d = (*d & 0xff00_0000) | k_plus_t_times(k_rb, k_ga, tt, c); }
            t.fill(token);
            (seen, tagged) = (true, true);
            continue;
        }
        for (((d, g), &c), &o) in p.iter_mut().zip(t.iter_mut()).zip(c).zip(o) {
            let have = *d;
            let (dr, dg, db) = ((have >> 16) & 255, (have >> 8) & 255, have & 255);
            let ok = (*g == owner)
                & (dr.abs_diff(want[0]) <= MATTE_TOLERANCE) & (dg.abs_diff(want[1]) <= MATTE_TOLERANCE) & (db.abs_diff(want[2]) <= MATTE_TOLERANCE);
            let r = (k[0] + mul(tt, (c >> 16) & 255)).min(255);
            let gg = (k[1] + mul(tt, (c >> 8) & 255)).min(255);
            let b = (k[2] + mul(tt, c & 255)).min(255);
            let set = ok & (o == 0);
            *d = if ok { (have & 0xff00_0000) | (r << 16) | (gg << 8) | b } else { have };
            *g = if set { token } else { *g };
            seen |= ok;
            tagged |= set;
        }
    }
    (seen, tagged)
}

/// The matte rule over a run without recorded planes. Returns (composed any, tagged any).
#[allow(clippy::too_many_arguments)]
fn matte_run(pixels: &mut [u32], tags: &mut [u8], child: &[u32], matte: &[u32], tint: Option<&[u32]>, occ: &[u8], m: [u32; 3], owner: u8, token: u8) -> (bool, bool) {
    // A dimmer is one word over the whole run: no per-pixel matte reads.
    if let (Some(&first), None) = (matte.first(), tint) {
        if matte.iter().all(|&w| w == first) {
            let tt = first >> 24;
            if tt == 0 { return (false, false); }
            return uniform_run(pixels, tags, child, occ, first, m, owner, token);
        }
    }
    matte_pixels(pixels, tags, child, matte, tint, occ, m, owner, token)
}

/// `matte_pixels` over a run of one word: chunked for a long run, directly for a short one.
#[allow(clippy::too_many_arguments)]
fn const_run(pixels: &mut [u32], tags: &mut [u8], child: &[u32], occ: &[u8], word: u32, m: [u32; 3], owner: u8, token: u8) -> (bool, bool) {
    let tt = word >> 24;
    if tt == 0 { return (false, false); }
    if pixels.len() >= 32 { return uniform_run(pixels, tags, child, occ, word, m, owner, token); }
    let words = [word; 32];
    matte_pixels(pixels, tags, child, &words[..pixels.len()], None, occ, m, owner, token)
}

/// The matte rule per pixel. Returns (composed any, tagged any).
#[allow(clippy::too_many_arguments)]
fn matte_pixels(pixels: &mut [u32], tags: &mut [u8], child: &[u32], matte: &[u32], tint: Option<&[u32]>, occ: &[u8], m: [u32; 3], owner: u8, token: u8) -> (bool, bool) {
    let (mut seen, mut tagged) = (false, false);
    // Uniform mattes (a dimmer) repeat the same word: keep its expected colour.
    let (mut last, mut last_tint, mut want) = (u32::MAX, u32::MAX, [0u32; 3]);
    for j in 0..pixels.len() {
        if tags[j] != owner { continue; }
        let word = matte[j];
        let tt = word >> 24;
        if tt == 0 { continue; }
        let tint_word = tint.map_or(0, |t| t[j]);
        let tm = if tint.is_some() { channels(tint_word) } else { [tt; 3] };
        let k = [(word >> 16) & 255, (word >> 8) & 255, word & 255];
        if word != last || tint_word != last_tint {
            want = [(k[0] + mul(tm[0], m[0])).min(255), (k[1] + mul(tm[1], m[1])).min(255), (k[2] + mul(tm[2], m[2])).min(255)];
            (last, last_tint) = (word, tint_word);
        }
        let d = pixels[j];
        let have = [(d >> 16) & 255, (d >> 8) & 255, d & 255];
        if have[0].abs_diff(want[0]) > MATTE_TOLERANCE || have[1].abs_diff(want[1]) > MATTE_TOLERANCE || have[2].abs_diff(want[2]) > MATTE_TOLERANCE { continue; }
        let c = child[j];
        let r = (k[0] + mul(tm[0], (c >> 16) & 255)).min(255);
        let g = (k[1] + mul(tm[1], (c >> 8) & 255)).min(255);
        let b = (k[2] + mul(tm[2], c & 255)).min(255);
        pixels[j] = (d & 0xff00_0000) | (r << 16) | (g << 8) | b;
        seen = true;
        if occ[j] == 0 { tags[j] = token; tagged = true; }
    }
    (seen, tagged)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rabbithole_engine::gfx::Color;

    fn fill(width: u32, height: u32, color: u32) -> Canvas {
        let mut canvas = Canvas::new(width, height);
        canvas.clear(Color::from_u32(color));
        canvas
    }

    #[test]
    fn bounded_child_raster_keeps_occlusion_and_input_at_display_resolution() {
        let marker = 0x157192;
        let mut dst = fill(9, 6, marker);
        let mut child = fill(3, 2, 0x445566);
        child.data[0] = 0x123456;
        child.data[5] = 0x987654;
        dst.data[2] = 0x111111; // foreground on one of two enlarged pixels
        let mut map = Surface::default();
        assert!(map.reset(&dst));
        let clip = Rect::new(1.0, 0.0, 6.0, 4.0);
        assert!(map.put_sized(&mut dst, &child, (6, 4), (1.0, 0.0), clip, marker, 0, 1));
        assert_eq!(&dst.data[1..4], &[0x123456, 0x111111, 0x445566]);
        assert_eq!(dst.data[3 * 9 + 6], 0x987654);
        assert_eq!(map.hit(1.5, 0.5), Some(1));
        assert_eq!(map.hit(2.5, 0.5), Some(0));
        assert_eq!(map.hit(6.5, 3.5), Some(1));
        assert_eq!(map.hit(7.5, 3.5), Some(0));
        assert!(!map.put_sized(&mut dst, &child, (6, 4), (1.0, 0.0), clip, 0x445566, 0, 2));
        assert!(map.put_sized(&mut dst, &child, (6, 4), (1.0, 0.0), clip, 0x445566, 1, 2));
        assert_eq!(map.hit(3.5, 0.5), Some(2));
        assert_eq!(map.hit(1.5, 0.5), Some(1));
    }

    #[test]
    fn scaled_child_sampling_accounts_for_the_clipped_origin() {
        let mut dst = fill(7, 5, 0x112233);
        let mut child = fill(3, 2, 0xaaaaaa);
        child.data[5] = 0xbbccdd;
        let mut map = Surface::default();
        assert!(map.reset(&dst));
        let clip = Rect::new(1.0, 1.0, 6.0, 4.0);
        assert!(map.put_sized(&mut dst, &child, (7, 5), (-2.0, -1.0), clip, 0x112233, 0, 1));
        assert_eq!(dst.data[7 + 4], 0xbbccdd);
        assert_eq!(dst.data[7 + 5], 0x112233);
        assert_eq!(map.hit(3.5, 3.5), Some(1));
        assert_eq!(map.hit(3.5, 4.5), Some(0));
        assert_eq!(map.hit(0.5, 2.5), Some(0));
    }

    #[test]
    fn popup_needs_every_pixel_including_fractional_edges() {
        let mut map = Surface::default();
        assert!(map.reset(&fill(8, 8, 0)));
        map.ownership.fill(1);
        map.ownership[3 * 8 + 4] = 2;
        assert!(map.owns(1, Rect::new(0.0, 0.0, 4.0, 8.0)));
        assert!(!map.owns(1, Rect::new(0.0, 0.0, 4.1, 8.0)));
        assert!(!map.owns(1, Rect::new(0.0, 0.0, 8.0, 8.0)));
        assert!(!map.owns(1, Rect::new(0.0, 0.0, f32::NAN, 1.0)));
        assert!(!map.owns(1, Rect::new(-1.0, 0.0, 3.0, 3.0)));
        assert!(!map.owns(0, Rect::new(1.0, 1.0, 3.0, 3.0)));
    }

    #[test]
    fn sticky_placement_moves_its_clip_inside_the_parent_and_releases_at_the_edge() {
        use rabbithole_engine::layout::display_list::StickyAnchor;
        let parent = (10., 14.);
        let bounds = Rect::new(10., 14., 640., 800.);
        let rect = Rect::new(16., 40., 100., 80.);
        let clip = Rect::new(19., 41., 60., 55.);
        let anchor = RemoteAnchor::Sticky(StickyAnchor {
            border: rect, margin: rect, container: Rect::new(0., 0., 600., 700.),
            viewport: (320., 400.), inset: [Some(8.), None, None, Some(4.)],
        });
        for (scroll, point) in [((0., 0.), (42., 94.)), ((20., 45.), (18., 30.)), ((85., 616.), (18., 22.))] {
            let (origin, visible) = placement(rect, clip, anchor, parent, scroll, bounds, 2., None);
            assert_eq!(origin, point);
            assert_eq!(visible, Rect::new(point.0 + 6., point.1 + 2., 120., 110.));
        }
        assert!(placement(rect, clip, anchor, parent, (0., 710.), bounds, 2., None).1.is_empty());
    }

    #[test]
    fn fixed_child_stays_clipped_and_only_receives_input_on_its_own_pixels() {
        let parent = (2.0, 1.0);
        let bounds = Rect::new(2.0, 1.0, 9.0, 8.0);
        let rect = Rect::new(0.0, 3.0, 8.0, 3.0);
        let clip = Rect::new(1.0, 3.0, 7.0, 3.0);
        let mut raster = fill(14, 11, 0xbbaa33);
        raster.data[7 * 14 + 6] = 0xff1155;
        let child = fill(12, 5, 0x778899);
        let mut surface = Surface::default();
        use RemoteAnchor::{Document, Viewport};
        for (anchor, scroll, expected) in [(Viewport, 0.0, 6), (Viewport, 2.0, 6), (Document, 2.0, 3)] {
            let (origin, visible) = placement(rect, clip, anchor, parent, (0.0, scroll), bounds, 1.5, None);
            assert_eq!(origin, (2.0, expected as f32));
            let mut dst = fill(14, 11, 0);
            dst.data.copy_from_slice(&raster.data);
            assert!(surface.reset(&dst));
            assert!(surface.put(&mut dst, &child, origin, visible, 0xbbaa33, 0, 1));
            for y in 0..11 {
                for x in 0..14 {
                    let covered = (4..11).contains(&x) && (expected..(expected + 4).min(9)).contains(&y) && (x, y) != (6, 7);
                    assert_eq!(surface.hit(x as f32, y as f32), Some(u8::from(covered)));
                    let at = y * 14 + x;
                    assert_eq!(dst.data[at], if covered { 0x778899 } else { raster.data[at] });
                }
            }
        }
    }

    #[test]
    fn flattened_anchor_follows_the_shifted_raster_until_repainted() {
        let rect = Rect::new(12.0, 20.0, 80.0, 30.0);
        let bounds = Rect::new(2.0, 5.0, 150.0, 90.0);
        let locate = |at| placement(rect, rect, RemoteAnchor::Viewport, (2., 5.), (9., 64.), bounds, 1., at);
        assert_eq!(locate(Some((4., 40.))), ((9., 1.), Rect::new(9., 5., 80., 26.)));
        assert_eq!(locate(Some((9., 64.))), locate(None));
        assert_eq!(locate(None), ((14., 25.), Rect::new(14., 25., 80., 30.)));
    }

    #[test]
    fn clipped_surface_preserves_foreground_and_excludes_chrome_from_input() {
        let mut dst = fill(9, 7, 0xbbaa33);
        dst.data[3 * 9 + 1] = 0xff1155;
        let src = fill(5, 5, 0x778899);
        let mut map = Surface::default();
        assert!(map.reset(&dst));
        assert!(map.put(&mut dst, &src, (-2.0, 0.0), Rect::new(0.0, 2.0, 7.0, 3.0), 0xbbaa33, 0, 1));
        for y in 0..7 {
            for x in 0..9 {
                let overlay = (x, y) == (1, 3);
                let covered = x < 3 && (2..5).contains(&y) && !overlay;
                assert_eq!(map.hit(x as f32, y as f32), Some(u8::from(covered)));
                assert_eq!(dst.data[y * 9 + x], if overlay { 0xff1155 } else if covered { 0x778899 } else { 0xbbaa33 });
            }
        }
        assert_eq!(map.hit(f32::NAN, 1.0), None);
        assert_eq!(map.hit(-0.2, 1.0), None);
        assert_eq!(map.hit(9.0, 1.0), None);
    }

    #[test]
    fn copying_whole_rows_obeys_clipping_overlaps_and_pixel_ownership() {
        let marker = 0x11_2233;
        let mut dst = fill(271, 5, marker);
        let mut child = fill(275, 5, 0);
        for (i, p) in child.data.iter_mut().enumerate() { *p = 0x55_0000 + i as u32; }
        let mut map = Surface::default();
        assert!(map.reset(&dst));
        // A sibling paints exactly the same marker. Its ownership alone
        // must protect the middle and final pixels of two clipped rows.
        let sibling = fill(1, 1, marker);
        let area = Rect::new(0.0, 0.0, 271.0, 5.0);
        for (x, y) in [(129.0, 1.0), (267.0, 2.0)] {
            assert!(map.put(&mut dst, &sibling, (x, y), area, marker, 0, 1));
        }
        dst.data[3 * 271 + 267] ^= 1; // foreground at the row's end
        dst.data[4 * 271 + 131] |= 0xff00_0000; // the marker ignores alpha
        let clip = Rect::new(2.5, 0.0, 266.0, 5.0);
        assert!(map.put(&mut dst, &child, (-2.0, 0.0), clip, marker, 0, 2));
        for y in 0..5 {
            for x in 0..271 {
                let (owner, pixel) = match (x, y) {
                    (129, 1) | (267, 2) => (1, marker),
                    (267, 3) => (0, marker ^ 1),
                    (3..=267, _) => (2, child.data[y * 275 + x + 2]),
                    _ => (0, marker),
                };
                assert_eq!(map.hit(x as f32, y as f32), Some(owner), "{x}, {y}");
                assert_eq!(dst.data[y * 271 + x], pixel, "{x}, {y}");
            }
        }
    }

    #[test]
    fn ownership_is_erased_between_frames_with_disjoint_children_and_after_resize() {
        let mut dst = fill(9, 8, 99);
        let child = fill(3, 2, 55);
        let mut map = Surface::default();
        let full = Rect::new(0.0, 0.0, 9.0, 8.0);
        assert!(map.reset(&dst));
        assert!(map.put(&mut dst, &child, (4.0, 6.0), full, 99, 0, 1));
        assert!(map.put(&mut dst, &child, (0.0, 0.0), full, 99, 0, 2));
        assert_eq!(map.hit(0., 0.), Some(2));
        assert_eq!(map.hit(6., 7.), Some(1));
        assert!(map.reset(&dst));
        assert!(map.ownership.iter().all(|&b| b == 0));
        assert!(map.put(&mut dst, &child, (4.0, 3.0), full, 99, 0, 3));
        assert!(map.reset(&fill(8, 9, 99)));
        assert!(map.ownership.iter().all(|&b| b == 0));
        assert_eq!(map.hit(8., 1.), None);
        assert_eq!(map.hit(1., 8.), Some(0));
    }

    #[test]
    fn nested_and_sibling_layers_cannot_escape_their_owner_even_with_equal_markers() {
        let mut dst = fill(4, 4, 99);
        let same = fill(4, 4, 99);
        let red = fill(4, 4, 0xff0000);
        let mut map = Surface::default();
        assert!(map.reset(&dst));
        let full = Rect::new(0.0, 0.0, 4.0, 4.0);
        assert!(map.put(&mut dst, &same, (0.0, 0.0), Rect::new(1.0, 1.0, 2.0, 2.0), 99, 0, 1));
        assert!(map.put(&mut dst, &red, (0.0, 0.0), full, 99, 1, 2));
        assert_eq!(map.ownership.iter().filter(|&&v| v == 2).count(), 4);
        assert!(!map.put(&mut dst, &same, (0.0, 0.0), full, 0xff0000, 0, 3));
        assert!(!map.put(&mut dst, &same, (f32::INFINITY, 0.0), full, 99, 0, 3));
        assert!(!map.put(&mut dst, &same, (f32::MAX, 0.0), full, 99, 0, 3));
        assert!(map.reset(&dst));
        assert_eq!(map.hit(1.0, 1.0), Some(0));
    }

    // ---- mattes: composing a child under the owner's own layers

    const MARKER: u32 = 0x157192;

    fn matte(offset: (i32, i32), width: u32, height: u32, pixels: Vec<u32>) -> RemoteMatte {
        assert_eq!(pixels.len(), (width * height) as usize);
        RemoteMatte { id: 1, offset, width, height, pixels: pixels.into(), tint: None, occluders: Vec::new(), xform: None, through: Default::default() }
    }

    /// What the owner composes over a marker: `K + T * M`.
    fn owner_pixel(k: u32, t: [u32; 3], marker: u32) -> u32 {
        let (k, m) = (channels(k), channels(marker));
        pack([0, 1, 2].map(|j| k[j] + mul(t[j], m[j])))
    }

    /// An owner canvas of `w x h` with `D = K + T * M` where the matte says so.
    fn owner(w: u32, h: u32, matte: &RemoteMatte, origin: (i32, i32)) -> Canvas {
        let mut dst = fill(w, h, MARKER);
        for dy in 0..h as i32 {
            for dx in 0..w as i32 {
                let (mx, my) = (dx - origin.0 - matte.offset.0, dy - origin.1 - matte.offset.1);
                if mx < 0 || my < 0 || mx >= matte.width as i32 || my >= matte.height as i32 { continue; }
                let at = (my as u32 * matte.width + mx as u32) as usize;
                let word = matte.pixels[at];
                let t = match &matte.tint { Some(t) => channels(t[at]), None => [word >> 24; 3] };
                dst.data[(dy as u32 * w + dx as u32) as usize] = owner_pixel(word, t, MARKER);
            }
        }
        dst
    }

    fn compose(dst: &mut Canvas, map: &mut Surface, child: &Canvas, size: (u32, u32), origin: (f32, f32), m: Option<&RemoteMatte>, owner: u8, token: u8, record: bool) -> bool {
        let clip = Rect::new(0.0, 0.0, dst.width as f32, dst.height as f32);
        map.put_composed(dst, child, size, origin, clip, MARKER, owner, token, m, record).0
    }

    #[test]
    fn a_translucent_overlay_composes_exactly_k_plus_t_times_the_child() {
        // A 0.2 black dimmer (K = 0, T = 204) on the left half, a white
        // sheet at 25% (K = 0x40, T = 191) on the right half.
        let m = matte((0, 0), 4, 2, [204 << 24, 204 << 24, 0x0040_4040 | 191 << 24, 0x0040_4040 | 191 << 24].repeat(2));
        let mut dst = owner(4, 2, &m, (0, 0));
        let mut map = Surface::default();
        assert!(map.reset(&dst));
        let child = fill(4, 2, 0xff8000);
        assert!(compose(&mut dst, &mut map, &child, (4, 2), (0.0, 0.0), Some(&m), 0, 1, false));
        let want = |k: u32, t: u32| pack(channels(0xff8000).map(|c| k + mul(t, c)));
        assert_eq!(dst.data[0], want(0, 204));
        assert_eq!(dst.data[2], want(0x40, 191));
        assert_eq!(channels(dst.data[0]), [204, mul(204, 0x80), 0]);
        assert!((0..8).all(|i| map.hit((i % 4) as f32, (i / 4) as f32) == Some(1)));
    }

    #[test]
    fn a_pixel_the_matte_does_not_explain_keeps_its_colour_and_owner() {
        let m = matte((0, 0), 3, 1, vec![204 << 24; 3]);
        let mut dst = owner(3, 1, &m, (0, 0));
        dst.data[1] = 0x00ff_0000; // the owner painted something else (a stale matte)
        dst.data[2] = owner_pixel(0, [196; 3], MARKER); // just outside the tolerance
        let before = dst.data.clone();
        let mut map = Surface::default();
        assert!(map.reset(&dst));
        assert!(compose(&mut dst, &mut map, &fill(3, 1, 0xffffff), (3, 1), (0.0, 0.0), Some(&m), 0, 1, false));
        assert_eq!(dst.data[0], 0xcccccc);
        assert_eq!(&dst.data[1..], &before[1..]);
        assert_eq!([map.hit(0.0, 0.0), map.hit(1.0, 0.0), map.hit(2.0, 0.0)], [Some(1), Some(0), Some(0)]);
        // Within the tolerance it still composes.
        let mut dst = owner(3, 1, &m, (0, 0));
        dst.data[1] = owner_pixel(0, [204 + 3; 3], MARKER);
        assert!(map.reset(&dst));
        assert!(compose(&mut dst, &mut map, &fill(3, 1, 0xffffff), (3, 1), (0.0, 0.0), Some(&m), 0, 1, false));
        assert_eq!(map.hit(1.0, 0.0), Some(1));
    }

    #[test]
    fn a_fully_covered_pixel_is_left_to_the_owner() {
        let m = matte((0, 0), 2, 1, vec![0x0012_3456, 0x8000_0000 | 0x0012_3456]);
        let mut dst = owner(2, 1, &m, (0, 0));
        let before = dst.data.clone();
        let mut map = Surface::default();
        assert!(map.reset(&dst));
        assert!(compose(&mut dst, &mut map, &fill(2, 1, 0xffffff), (2, 1), (0.0, 0.0), Some(&m), 0, 1, false));
        assert_eq!(dst.data[0], before[0]);
        assert_eq!(map.hit(0.0, 0.0), Some(0));
        assert_eq!(map.hit(1.0, 0.0), Some(1));
        // Nothing visible at all: nothing is claimed.
        let m = matte((0, 0), 2, 1, vec![0x0012_3456; 2]);
        let mut dst = owner(2, 1, &m, (0, 0));
        assert!(map.reset(&dst));
        assert!(!compose(&mut dst, &mut map, &fill(2, 1, 0xffffff), (2, 1), (0.0, 0.0), Some(&m), 0, 1, false));
    }

    #[test]
    fn a_matte_that_lets_the_pointer_through_hands_over_input_and_leaves_the_pixels_alone() {
        // Pixel 0: shown (T = 128). 1: hidden, painted as K. 2: hidden but painted otherwise since (stale).
        // 3: hidden and under an occluder. 4: hidden, painted as K.
        let k = 0x0012_3456;
        let mut m = matte((0, 0), 5, 1, vec![128 << 24, k, k, k, k]);
        m.occluders = vec![(3, 0, 1, 1)];
        m.through = MatteThrough::Clear;
        let mut dst = owner(5, 1, &m, (0, 0));
        dst.data[2] = 0x00ff_0000;
        let hidden = dst.data.clone();
        let mut map = Surface::default();
        assert!(map.reset(&dst));
        assert!(compose(&mut dst, &mut map, &fill(5, 1, 0xffffff), (5, 1), (0.0, 0.0), Some(&m), 0, 1, false));
        assert_eq!(&dst.data[1..], &hidden[1..], "hidden pixels are not touched");
        assert_eq!((0..5).map(|x| map.hit(x as f32, 0.0)).collect::<Vec<_>>(), vec![Some(1), Some(1), Some(0), Some(0), Some(1)]);
        // Without `through` those pixels stay with the owner.
        m.through = MatteThrough::No;
        let mut dst = owner(5, 1, &m, (0, 0));
        assert!(map.reset(&dst));
        assert!(compose(&mut dst, &mut map, &fill(5, 1, 0xffffff), (5, 1), (0.0, 0.0), Some(&m), 0, 1, false));
        assert_eq!((0..5).map(|x| map.hit(x as f32, 0.0)).collect::<Vec<_>>(), vec![Some(1), Some(0), Some(0), Some(0), Some(0)]);
    }

    #[test]
    fn a_blind_matte_hands_over_every_owner_pixel_outside_its_occluders() {
        // The owner never painted the marker: whatever the pixels are, they go to the frame.
        let mut m = matte((1, 0), 3, 1, vec![0; 3]);
        m.occluders = vec![(2, 0, 1, 1)];
        m.through = MatteThrough::Blind;
        let mut dst = fill(5, 1, 0x336699);
        dst.data[1] = 0x102030;
        let before = dst.data.clone();
        let mut map = Surface::default();
        assert!(map.reset(&dst));
        assert!(compose(&mut dst, &mut map, &fill(5, 1, 0xffffff), (5, 1), (0.0, 0.0), Some(&m), 0, 1, false));
        assert_eq!(dst.data, before);
        assert_eq!((0..5).map(|x| map.hit(x as f32, 0.0)).collect::<Vec<_>>(), vec![Some(0), Some(1), Some(1), Some(0), Some(0)]);
        // A pixel another layer owns stays with it.
        let mut map = Surface::default();
        assert!(map.reset(&dst));
        map.ownership[1] = 7;
        assert!(compose(&mut dst, &mut map, &fill(5, 1, 0xffffff), (5, 1), (0.0, 0.0), Some(&m), 0, 1, false));
        assert_eq!(map.hit(1.0, 0.0), Some(7));
    }

    #[test]
    fn an_occluder_keeps_the_owners_input_but_the_pixel_is_still_composed() {
        let mut m = matte((0, 0), 4, 1, vec![204 << 24; 4]);
        m.occluders = vec![(1, 0, 2, 1)];
        let mut dst = owner(4, 1, &m, (0, 0));
        let mut map = Surface::default();
        assert!(map.reset(&dst));
        assert!(compose(&mut dst, &mut map, &fill(4, 1, 0xffffff), (4, 1), (0.0, 0.0), Some(&m), 0, 1, false));
        assert_eq!(dst.data, vec![0xcccccc; 4]);
        assert_eq!((0..4).map(|x| map.hit(x as f32, 0.0)).collect::<Vec<_>>(), vec![Some(1), Some(0), Some(0), Some(1)]);
    }

    #[test]
    fn a_tint_gives_each_channel_its_own_transmittance() {
        let mut m = matte((0, 0), 2, 1, vec![0x8000_0000 | 0x0010_0000; 2]);
        m.tint = Some(vec![0x00ff_8000; 2].into());
        let mut dst = owner(2, 1, &m, (0, 0));
        let mut map = Surface::default();
        assert!(map.reset(&dst));
        assert!(compose(&mut dst, &mut map, &fill(2, 1, 0x80_80_ff), (2, 1), (0.0, 0.0), Some(&m), 0, 1, false));
        assert_eq!(channels(dst.data[0]), [0x10 + 0x80, mul(0x80, 0x80), 0]);
    }

    #[test]
    fn a_scaled_child_is_sampled_like_the_marker_rule_samples_it() {
        // A 2x1 child shown at 6x2, under a half-transparent matte at an offset.
        let m = matte((1, 0), 4, 2, vec![128 << 24; 8]);
        let mut child = fill(2, 1, 0x000000);
        child.data[1] = 0xffffff;
        let mut a = owner(6, 2, &m, (0, 0));
        let mut map = Surface::default();
        assert!(map.reset(&a));
        assert!(compose(&mut a, &mut map, &child, (6, 2), (0.0, 0.0), Some(&m), 0, 1, false));
        // The same geometry with the plain rule: which pixels are the right half.
        let mut plain = fill(6, 2, MARKER);
        let mut map2 = Surface::default();
        assert!(map2.reset(&plain));
        assert!(map2.put_sized(&mut plain, &child, (6, 2), (0.0, 0.0), Rect::new(0.0, 0.0, 6.0, 2.0), MARKER, 0, 1));
        for dy in 0..2usize {
            for dx in 1..5usize {
                let right = plain.data[dy * 6 + dx] == 0xffffff;
                assert_eq!(a.data[dy * 6 + dx], if right { mul(128, 255) * 0x010101 } else { 0 }, "({dx}, {dy})");
            }
            // Outside the matte the marker rule applies unchanged.
            assert_eq!(a.data[dy * 6], plain.data[dy * 6]);
            assert_eq!(a.data[dy * 6 + 5], plain.data[dy * 6 + 5]);
        }
    }

    #[test]
    fn a_matte_partly_outside_the_canvas_or_at_a_negative_offset_is_safe() {
        let m = matte((-2, -1), 6, 4, vec![204 << 24; 24]);
        let mut dst = owner(3, 3, &m, (1, 1));
        let dimmed = dst.data[0];
        let mut map = Surface::default();
        assert!(map.reset(&dst));
        // The child starts at (1, 1): the matte covers x -1..5, y 0..4 around it.
        let clipped = Rect::new(1.0, 1.0, 5.0, 5.0);
        assert!(map.put_composed(&mut dst, &fill(6, 6, 0xffffff), (6, 6), (1.0, 1.0), clipped, MARKER, 0, 1, Some(&m), false).0);
        assert_eq!(dst.data[3 + 1], 0xcccccc);
        assert_eq!(dst.data[0], dimmed, "outside the child's clip");
        // A matte far away, a child far outside, and a hostile matte size do nothing.
        let far = matte((1000, -1000), 2, 2, vec![204 << 24; 4]);
        assert!(map.reset(&dst));
        assert!(!compose(&mut dst, &mut map, &fill(3, 3, 0xffffff), (3, 3), (0.0, 0.0), Some(&far), 0, 1, false));
        let mut bad = matte((0, 0), 2, 2, vec![204 << 24; 4]);
        bad.pixels = vec![204 << 24; 3].into();
        let mut dst = fill(2, 2, MARKER);
        assert!(map.reset(&dst));
        // A matte whose pixel count lies is ignored: the plain rule composes the child.
        assert!(compose(&mut dst, &mut map, &fill(2, 2, 0x112233), (2, 2), (0.0, 0.0), Some(&bad), 0, 1, false));
        assert_eq!(dst.data, vec![0x112233; 4]);
        let wide = RemoteMatte { id: 1, offset: (i32::MIN, i32::MAX), width: u32::MAX, height: u32::MAX, pixels: Vec::<u32>::new().into(), tint: None, occluders: vec![(i32::MAX, i32::MIN, u32::MAX, u32::MAX)], xform: None, through: Default::default() };
        assert!(map.reset(&dst));
        let _ = compose(&mut dst, &mut map, &fill(2, 2, 0x112233), (2, 2), (0.0, 0.0), Some(&wide), 0, 1, false);
    }

    #[test]
    fn nested_children_compose_under_a_matte_composed_parent() {
        // Parent p (token 1): K = (0x10, 0x20, 0x30), T = 200. Its raster shows
        // the grandchild's marker plainly, or a 50% white veil over it.
        let kp = 0x102030;
        let mp = matte((0, 0), 2, 1, vec![kp | 200 << 24; 2]);
        let compose_parent = |dst: &mut Canvas, map: &mut Surface, raster: &Canvas| {
            assert!(map.reset(dst));
            assert!(compose(dst, map, raster, (2, 1), (0.0, 0.0), Some(&mp), 0, 1, true));
        };
        let g = 0xff00ff;
        let tp = [200; 3];
        let under_parent = |r: u32| { let (k, r) = (channels(kp), channels(r)); pack([0, 1, 2].map(|j| k[j] + mul(tp[j], r[j]))) };

        // (1) a grandchild with only the marker rule: A + Tp * g.
        let mut dst = owner(2, 1, &mp, (0, 0));
        let mut map = Surface::default();
        compose_parent(&mut dst, &mut map, &fill(2, 1, MARKER));
        assert_eq!(dst.data, vec![under_parent(MARKER); 2]);
        assert!(map.is_planar(1));
        assert!(compose(&mut dst, &mut map, &fill(2, 1, g), (2, 1), (0.0, 0.0), None, 1, 2, false));
        assert_eq!(dst.data, vec![under_parent(g); 2]);
        assert_eq!(map.hit(0.0, 0.0), Some(2));

        // (2) a grandchild with its own matte (K = 0x80 grey veil, T = 128) in the
        // parent's raster: A + Tp * (K + Tc * g).
        let mc = matte((0, 0), 2, 1, vec![0x0080_8080 | 128 << 24; 2]);
        let veil = owner(2, 1, &mc, (0, 0));
        let mut dst = owner(2, 1, &mp, (0, 0));
        compose_parent(&mut dst, &mut map, &veil);
        assert_eq!(dst.data, vec![under_parent(veil.data[0]); 2]);
        assert!(compose(&mut dst, &mut map, &fill(2, 1, g), (2, 1), (0.0, 0.0), Some(&mc), 1, 2, false));
        let shown = pack(channels(g).map(|c| 0x80 + mul(128, c)));
        assert_eq!(dst.data, vec![under_parent(shown); 2]);
        assert_eq!(map.hit(1.0, 0.0), Some(2));

        // (3) the grandchild's matte does not explain the pixel: nothing changes.
        let mut dst = owner(2, 1, &mp, (0, 0));
        compose_parent(&mut dst, &mut map, &fill(2, 1, MARKER)); // parent shows no veil
        let before = dst.data.clone();
        assert!(!compose(&mut dst, &mut map, &fill(2, 1, g), (2, 1), (0.0, 0.0), Some(&mc), 1, 2, false));
        assert_eq!(dst.data, before);

        // (4) the records are cleared with the next composition.
        assert!(map.reset(&dst));
        assert!(!map.is_planar(1) && map.plane_t.iter().all(|&t| t == 0));
    }

    #[test]
    fn children_compose_through_a_parent_that_sits_wholly_under_an_occluder() {
        // The owner's dimmer takes the pointer over the whole parent: the parent
        // owns no input pixel, but it and its children are still drawn.
        let mut mp = matte((0, 0), 2, 1, vec![200 << 24; 2]);
        mp.occluders = vec![(0, 0, 2, 1)];
        let g = 0xff00ff;
        let mut dst = owner(2, 1, &mp, (0, 0));
        let mut map = Surface::default();
        assert!(map.reset(&dst));
        let (owned, composed) = map.put_composed(&mut dst, &map_child(MARKER), (2, 1), (0.0, 0.0), Rect::new(0.0, 0.0, 2.0, 1.0), MARKER, 0, 1, Some(&mp), true);
        assert!(!owned && composed, "composed, not owned");
        assert_eq!(map.hit(0.0, 0.0), Some(0));
        // A marker-only grandchild still composes through it: A + Tp * g, input stays with the owner.
        let (owned, composed) = map.put_composed(&mut dst, &map_child(g), (2, 1), (0.0, 0.0), Rect::new(0.0, 0.0, 2.0, 1.0), MARKER, 1, 2, None, false);
        assert!(!owned && composed);
        assert_eq!(dst.data, vec![pack(channels(g).map(|c| mul(200, c))); 2]);
        assert_eq!(map.hit(1.0, 0.0), Some(0));
        // A second grandchild cannot take the same pixels again, and the records clear.
        assert!(!map.put_composed(&mut dst, &map_child(0x112233), (2, 1), (0.0, 0.0), Rect::new(0.0, 0.0, 2.0, 1.0), MARKER, 1, 3, None, false).1);
        assert!(map.reset(&dst));
        assert!(map.plane_by.iter().all(|&b| b == 0));
    }

    fn map_child(color: u32) -> Canvas { fill(2, 1, color) }

    // ---- the optimized composition against a straightforward per-pixel reference

    fn mul_ref(t: u32, c: u32) -> u32 { (t * c + 127) / 255 }

    /// Long rows go through the chunked uniform path (64 pixels at a time): stale pixels, foreign
    /// owners and occluders in the middle of a chunk, and a K that makes `K + T * c` clamp.
    #[test]
    fn wide_runs_equal_the_per_pixel_reference() {
        let mut r = Rng(0x71de_5eed);
        let mut composed = 0;
        for round in 0..200 {
            let quiet = round % 2 == 0;
            let (w, h) = (40 + r.below(200), 2 + r.below(4));
            let tt = match r.below(4) { 0 => 255, 1 => 1 + r.below(40), _ => 1 + r.below(255) };
            let k = match r.below(3) { 0 => 0, 1 => 0x00ff_ffff & r.next(), _ => 0x00f0_f0f0 };
            let word = (tt << 24) | k;
            let band = r.below(2) == 0;
            let pixels: Vec<u32> = (0..w * h).map(|i| if band && (i % w < 3 || i % w + 3 >= w) { (r.below(256) << 24) | (r.next() & 0x00ff_ffff) } else { word }).collect();
            let occluders = (0..r.below(3)).map(|_| (r.range(0, w as i32), r.range(0, h as i32), r.below(w), r.below(h))).collect();
            let m = RemoteMatte { id: 1, offset: (0, 0), width: w, height: h, pixels: pixels.into(), tint: None, occluders, xform: None, through: Default::default() };
            let child = noisy_owner(&mut r, w, h, None, (0, 0), false);
            let da0 = noisy_owner(&mut r, w, h, Some(&m), (0, 0), quiet);
            let (mut da, mut db) = (Canvas::new(w, h), Canvas::new(w, h));
            da.data.copy_from_slice(&da0.data);
            db.data.copy_from_slice(&da0.data);
            let (mut a, mut b) = (Surface::default(), Surface::default());
            assert!(a.reset(&da) && b.reset(&db));
            let clip = Rect::new(0.0, 0.0, w as f32, h as f32);
            let ra = a.put_composed(&mut da, &child, (w, h), (0.0, 0.0), clip, MARKER, 0, 1, Some(&m), false);
            let rb = b.put_composed_reference(&mut db, &child, (w, h), (0.0, 0.0), clip, MARKER, 0, 1, Some(&m), false);
            assert_eq!(ra, rb, "round {round}");
            same(&a, &b, &da, &db, &format!("round {round}"));
            composed += usize::from(ra.1);
        }
        assert!(composed > 150, "composed {composed}");
    }

    #[test]
    fn swar_matches_mul() {
        for t in 0..256u32 {
            for c in (0..256u32).step_by(1) {
                let x = mul2(t, c | (((c * 7 + 3) & 255) << 16));
                assert_eq!((x & 255, x >> 16), (mul(t, c), mul(t, (c * 7 + 3) & 255)), "t {t} c {c}");
            }
        }
        for (k, t, c) in [(0xff00ff, 200, 0xffffff), (0x102030, 255, 0xff80ff), (0xf0f0f0, 128, 0x00ffff00)] {
            let want = pack([0, 1, 2].map(|q| channels(k)[q] + mul(t, channels(c)[q])));
            assert_eq!(k_plus_t_times((k >> 16) << 16 | (k & 255), (k >> 8) & 255, t, c), want);
        }
    }

    #[test]
    fn mul_matches_the_division() {
        for t in 0..=255 {
            for c in 0..=255 {
                assert_eq!(mul(t, c), mul_ref(t, c), "{t} * {c}");
            }
        }
    }

    impl Surface {
    #[allow(clippy::too_many_arguments)]
    fn put_composed_reference(
        &mut self, dst: &mut Canvas, src: &Canvas, size: (u32, u32), origin: (f32, f32), clip: Rect,
        marker: u32, owner: u8, token: u8, matte: Option<&RemoteMatte>, record: bool,
    ) -> (bool, bool) {
        let planar = self.is_planar(owner);
        if matte.is_none() && !planar {
            let owned = self.put_sized(dst, src, size, origin, clip, marker, owner, token);
            return (owned, owned);
        }
        let Some((x, y, x0, y0, x1, y1)) = self.bounds(dst, src, size, origin, clip, owner, token) else { return (false, false) };
        let width = self.width;
        let m = channels(marker);
        // The matte rectangle (absolute px) and its occluders, once per call.
        let placed = matte.filter(|m| m.width > 0 && m.height > 0
            && m.pixels.len() as u64 == u64::from(m.width) * u64::from(m.height)
            && m.tint.as_ref().is_none_or(|t| t.len() == m.pixels.len()))
            .map(|m| (m, x + i64::from(m.offset.0), y + i64::from(m.offset.1)));
        self.occluders.clear();
        if let Some((m, mx, my)) = placed {
            self.occluders.extend(m.occluders.iter().map(|&(ox, oy, ow, oh)|
                (mx + i64::from(ox), my + i64::from(oy), mx + i64::from(ox) + i64::from(ow), my + i64::from(oy) + i64::from(oh))));
        }
        if (record || planar) && self.plane_t.len() != width * self.height {
            self.plane_a = vec![0; width * self.height];
            self.plane_t = vec![0; width * self.height];
            self.plane_by = vec![0; width * self.height];
        }
        if record || planar {
            let rows = y0 as usize * width..y1 as usize * width;
            self.plane_rows = Some(match self.plane_rows.take() {
                Some(old) => old.start.min(rows.start)..old.end.max(rows.end),
                None => rows,
            });
        }
        let scaled = size != (src.width, src.height);
        let sample = |at: i64, from: u32, to: u32| ((at as u64 * u64::from(from) + u64::from(from / 2)) / u64::from(to)) as usize;
        if scaled {
            self.columns.clear();
            self.columns.extend((x0..x1).map(|dx| sample(dx - x, src.width, size.0)));
        }
        let mut any = false;
        let mut seen = false;
        let mut recorded = false;
        for dy in y0..y1 {
            let srow = (if scaled { sample(dy - y, src.height, size.1) } else { (dy - y) as usize }) * src.width as usize;
            for dx in x0..x1 {
                let i = dy as usize * width + dx as usize;
                // The owner's pixel, or one the owner composed under an occluder.
                let visual = planar && owner != 0 && self.ownership[i] != owner && self.plane_by[i] == owner;
                if self.ownership[i] != owner && !visual { continue; }
                let col = if scaled { self.columns[(dx - x0) as usize] } else { (dx - x) as usize };
                let c = src.data[srow + col];
                let d = dst.data[i];
                let identity = !planar || self.plane_t[i] == 0;
                let (a, tp) = if identity { ([0; 3], [255; 3]) } else { (channels(self.plane_a[i]), channels(self.plane_t[i])) };
                let inside = placed.filter(|&(m, mx, my)| dx >= mx && dy >= my && dx < mx + i64::from(m.width) && dy < my + i64::from(m.height));
                let Some((matte, mx, my)) = inside else {
                    // The old marker rule, composed under a recorded parent pixel.
                    if identity {
                        if d & 0x00ff_ffff != marker { continue; }
                        dst.data[i] = c;
                        self.ownership[i] = token;
                        any = true;
                        seen = true;
                        continue;
                    }
                    let want = [0, 1, 2].map(|k| a[k] + mul_ref(tp[k], m[k]));
                    let have = channels(d);
                    if (0..3).any(|k| have[k].abs_diff(want[k].min(255)) > MATTE_TOLERANCE) { continue; }
                    let cc = channels(c);
                    dst.data[i] = (d & 0xff00_0000) | pack([0, 1, 2].map(|k| a[k] + mul_ref(tp[k], cc[k])));
                    if visual { self.plane_by[i] = token; } else { self.ownership[i] = token; any = true; }
                    if record {
                        self.plane_a[i] = pack(a);
                        self.plane_t[i] = pack(tp);
                        recorded = true;
                    }
                    seen = true;
                    continue;
                };
                let at = (dy - my) as usize * matte.width as usize + (dx - mx) as usize;
                let word = matte.pixels[at];
                let tt = word >> 24;
                if tt == 0 { continue; }
                let k = channels(word);
                let tm = match &matte.tint { Some(t) => channels(t[at]), None => [tt; 3] };
                let want = [0, 1, 2].map(|j| a[j] + mul_ref(tp[j], (k[j] + mul_ref(tm[j], m[j])).min(255)));
                let have = channels(d);
                if (0..3).any(|j| have[j].abs_diff(want[j].min(255)) > MATTE_TOLERANCE) { continue; }
                let cc = channels(c);
                let shown = [0, 1, 2].map(|j| (k[j] + mul_ref(tm[j], cc[j])).min(255));
                dst.data[i] = (d & 0xff00_0000) | pack([0, 1, 2].map(|j| a[j] + mul_ref(tp[j], shown[j])));
                // Under an occluder the input stays with the owner, but the
                // pixel is composed and its children compose through it.
                let occluded = visual || self.occluders.iter().any(|&(l, t, r, b)| dx >= l && dy >= t && dx < r && dy < b);
                if occluded { if record { self.plane_by[i] = token; } } else { self.ownership[i] = token; any = true; }
                seen = true;
                if record {
                    let t = [0, 1, 2].map(|j| mul_ref(tp[j], tm[j]));
                    self.plane_a[i] = pack([0, 1, 2].map(|j| a[j] + mul_ref(tp[j], k[j])));
                    self.plane_t[i] = if t == [0; 3] { 1 } else { pack(t) };
                    recorded = true;
                }
            }
        }
        if recorded { self.planar[usize::from(token >> 7)] |= 1 << (token & 127); }
        (any, seen)
    }

    }

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u32 { self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407); (self.0 >> 33) as u32 }
        fn below(&mut self, n: u32) -> u32 { self.next() % n }
        fn range(&mut self, lo: i32, hi: i32) -> i32 { lo + self.below((hi - lo) as u32) as i32 }
    }

    fn random_matte(r: &mut Rng, w: u32, h: u32) -> RemoteMatte {
        let (mw, mh) = (1 + r.below(w + 3), 1 + r.below(h + 3));
        // A third uniform, a quarter a dimmer with its own edge pixels (a fractional clip), the rest noise.
        let (uniform, banded) = (r.below(3) == 0, r.below(4) == 0);
        let word = |r: &mut Rng| {
            let tt = match r.below(4) { 0 => 0, 1 => 255, _ => r.below(256) };
            (tt << 24) | (r.next() & 0x00ff_ffff) & if r.below(2) == 0 { 0 } else { 0x00ff_ffff }
        };
        let first = word(r);
        let pixels: Vec<u32> = (0..mw * mh).map(|i| {
            let edge = i % mw == 0 || i % mw == mw - 1 || i / mw == 0 || i / mw == mh - 1;
            if uniform || banded && !edge { first } else { word(r) }
        }).collect();
        let tint = (r.below(3) == 0).then(|| (0..mw * mh).map(|_| r.next() & 0x00ff_ffff).collect::<Vec<u32>>().into());
        let occluders = (0..r.below(4)).map(|_| (r.range(-2, mw as i32), r.range(-2, mh as i32), r.below(mw + 2), r.below(mh + 2))).collect();
        RemoteMatte { id: 1, offset: (r.range(-3, 4), r.range(-3, 4)), width: mw, height: mh, pixels: pixels.into(), tint, occluders, xform: None, through: Default::default() }
    }

    /// An owner raster that mostly follows `K + T * marker` per the matte, with noise.
    fn noisy_owner(r: &mut Rng, w: u32, h: u32, m: Option<&RemoteMatte>, at: (i32, i32), quiet: bool) -> Canvas {
        let mut c = match m { Some(m) => owner(w, h, m, at), None => fill(w, h, MARKER) };
        for p in c.data.iter_mut().filter(|_| !quiet) {
            match r.below(12) {
                0 => *p = r.next() & 0x00ff_ffff,
                1 => *p = p.wrapping_add(r.below(9)).wrapping_sub(4) & 0x00ff_ffff,
                2 => *p = MARKER,
                _ => {}
            }
        }
        c
    }

    fn same(a: &Surface, b: &Surface, da: &Canvas, db: &Canvas, what: &str) {
        assert_eq!(da.data, db.data, "{what}: pixels");
        assert_eq!(a.ownership, b.ownership, "{what}: ownership");
        assert_eq!((&a.plane_a, &a.plane_t, &a.plane_by, a.planar), (&b.plane_a, &b.plane_t, &b.plane_by, b.planar), "{what}: planes");
    }

    #[test]
    fn composition_equals_the_per_pixel_reference() {
        let mut r = Rng(0x5eed_1234);
        let (mut composed, mut nested) = (0, 0);
        for round in 0..600 {
            // A third of the rounds have no noise: whole rows the owner composed exactly as the matte says.
            let quiet = round % 3 == 0;
            let (w, h) = (4 + r.below(36), 2 + r.below(10));
            let parent = (r.below(4) != 0).then(|| random_matte(&mut r, w, h));
            let at = (r.range(-2, 4), r.range(-2, 4));
            let (sw, sh) = (2 + r.below(w + 2), 1 + r.below(h + 2));
            let scaled = r.below(3) == 0;
            let (cw, ch) = if scaled { (1 + r.below(sw + 4), 1 + r.below(sh + 4)) } else { (sw, sh) };
            let grand = (r.below(3) != 0).then(|| random_matte(&mut r, cw, ch));
            // The middle document's own raster, with the grandchild's marker under its layers.
            let middle = noisy_owner(&mut r, cw, ch, grand.as_ref(), (0, 0), quiet);
            let clip = Rect::new(r.range(-1, 4) as f32, r.range(-1, 3) as f32, (w + 2) as f32, (h + 1) as f32);
            let da0 = noisy_owner(&mut r, w, h, parent.as_ref(), at, quiet);
            let copy = |c: &Canvas| { let mut n = Canvas::new(c.width, c.height); n.data.copy_from_slice(&c.data); n };
            let (mut da, mut db) = (copy(&da0), copy(&da0));
            let (mut a, mut b) = (Surface::default(), Surface::default());
            assert!(a.reset(&da) && b.reset(&db));
            let record = r.below(4) != 0;
            let origin = (at.0 as f32, at.1 as f32);
            let ra = a.put_composed(&mut da, &middle, (sw, sh), origin, clip, MARKER, 0, 1, parent.as_ref(), record);
            let rb = b.put_composed_reference(&mut db, &middle, (sw, sh), origin, clip, MARKER, 0, 1, parent.as_ref(), record);
            assert_eq!(ra, rb, "round {round}: parent result");
            same(&a, &b, &da, &db, &format!("round {round}: parent"));
            composed += usize::from(ra.1);
            // Then a grandchild under it, through a matte or the marker rule.
            let leaf = noisy_owner(&mut r, cw, ch, None, (0, 0), quiet);
            let (lo, ls) = ((r.range(-1, 3) as f32 + origin.0, r.range(-1, 3) as f32 + origin.1), (cw, ch));
            let g_record = r.below(2) == 0;
            let ra = a.put_composed(&mut da, &leaf, ls, lo, clip, MARKER, 1, 2, grand.as_ref(), g_record);
            let rb = b.put_composed_reference(&mut db, &leaf, ls, lo, clip, MARKER, 1, 2, grand.as_ref(), g_record);
            assert_eq!(ra, rb, "round {round}: grandchild result");
            same(&a, &b, &da, &db, &format!("round {round}: grandchild"));
            nested += usize::from(ra.1);
            // A reset clears the same state in both.
            assert!(a.reset(&da) && b.reset(&db));
            same(&a, &b, &da, &db, &format!("round {round}: reset"));
        }
        assert!(composed > 100 && nested > 30, "the scenarios exercise composition: {composed} {nested}");
    }

    /// `cargo test --profile ci -p rabbithole --bin rabbithole matte_timing -- --ignored --nocapture`:
    /// a fixture-like composition (a 70% dimmer, no tint, no occluders) against the plain rule, for a
    /// matte that is one word and for one with a different band of 3 pixels all around (a fractional clip).
    #[test]
    #[ignore]
    fn matte_timing_against_the_plain_rule() {
        let (w, h) = (1600u32, 1600u32);
        let flat = RemoteMatte { id: 1, offset: (0, 0), width: w, height: h, pixels: vec![178u32 << 24; (w * h) as usize].into(), tint: None, occluders: Vec::new(), xform: None, through: Default::default() };
        let band: Vec<u32> = (0..w * h).map(|i| { let (x, y) = (i % w, i / w); if x < 3 || y < 3 || x + 3 >= w || y + 3 >= h { (100 + x % 3 * 20) << 24 | 0x0010_1010 } else { 178 << 24 } }).collect();
        let banded = RemoteMatte { pixels: band.into(), ..flat.clone() };
        let child = fill(w, h, 0xffffff);
        let clip = Rect::new(0.0, 0.0, w as f32, h as f32);
        let mut map = Surface::default();
        for (name, matte) in [("one word", &flat), ("banded", &banded)] {
            let mut time = |f: &mut dyn FnMut(&mut Canvas, &mut Surface) -> bool| {
                let mut best = f64::MAX;
                for _ in 0..7 {
                    let mut dst = owner(w, h, matte, (0, 0));
                    assert!(map.reset(&dst));
                    let t = std::time::Instant::now();
                    assert!(f(&mut dst, &mut map));
                    best = best.min(t.elapsed().as_nanos() as f64 / f64::from(w * h));
                }
                best
            };
            let composed = time(&mut |dst, map| map.put_composed(dst, &child, (w, h), (0.0, 0.0), clip, MARKER, 0, 1, Some(matte), false).0);
            let plain = time(&mut |dst, map| { dst.clear(rabbithole_engine::gfx::Color::from_u32(MARKER)); map.put_sized(dst, &child, (w, h), (0.0, 0.0), clip, MARKER, 0, 1) });
            println!("matte timing ({name}): put_composed {composed:.2} ns/px, put_sized {plain:.2} ns/px, ratio {:.2}", composed / plain);
        }
    }

    #[test]
    fn without_a_matte_or_a_recorded_parent_it_is_the_old_rule_bit_for_bit() {
        let mut state = 0x1234_5678u32;
        let mut next = move || { state = state.wrapping_mul(1664525).wrapping_add(1013904223); state };
        for scaled in [false, true] {
            let mut base = fill(9, 5, MARKER);
            for p in base.data.iter_mut() { if next() % 3 == 0 { *p = next() & 0xffffff; } }
            let child = fill(3, 2, 0x445566);
            let size = if scaled { (6, 4) } else { (3, 2) };
            let clip = Rect::new(1.0, 0.0, 7.0, 5.0);
            let copy = |c: &Canvas| { let mut n = Canvas::new(c.width, c.height); n.data.copy_from_slice(&c.data); n };
            let (mut a, mut b) = (copy(&base), copy(&base));
            let (mut ma, mut mb) = (Surface::default(), Surface::default());
            assert!(ma.reset(&a) && mb.reset(&b));
            let got = ma.put_sized(&mut a, &child, size, (2.0, 1.0), clip, MARKER, 0, 1);
            assert_eq!(got, mb.put_composed(&mut b, &child, size, (2.0, 1.0), clip, MARKER, 0, 1, None, true).0);
            assert_eq!(a.data, b.data);
            assert!((0..45).all(|i| ma.hit((i % 9) as f32, (i / 9) as f32) == mb.hit((i % 9) as f32, (i / 9) as f32)));
            assert!(mb.plane_t.is_empty(), "no planes without a matte");
        }
    }

    // ---- warped (rotated, scaled, skewed) children

    fn warped(offset: (i32, i32), (w, h): (u32, u32), word: u32, xform: [f32; 6]) -> RemoteMatte {
        RemoteMatte { xform: Some(xform), ..matte(offset, w, h, vec![word; (w * h) as usize]) }
    }

    fn put_warped(dst: &mut Canvas, map: &mut Surface, child: &Canvas, size: (u32, u32), origin: (f32, f32), clip: Rect, m: &RemoteMatte, owner: u8, token: u8) -> (bool, bool) {
        map.put_warped(dst, child, size, origin, clip, MARKER, owner, token, m)
    }

    #[test]
    fn a_child_turned_a_quarter_is_sampled_through_the_inverse_map() {
        // A 3x2 child shown turned 90 degrees clockwise on a 2x3 patch:
        // child (cx, cy) lands at (2 - cy, cx), so pixel (x, y) shows child (col y, row 1 - x).
        let mut child = Canvas::new(3, 2);
        for (i, p) in child.data.iter_mut().enumerate() { *p = (i as u32 * 40) << 16 | (i as u32 * 9) << 8 | 7; }
        let m = warped((0, 0), (2, 3), 0xff00_0000, [0.0, -1.0, 1.0, 0.0, 0.0, 2.0]);
        let mut dst = owner(2, 3, &m, (0, 0));
        let mut map = Surface::default();
        assert!(map.reset(&dst));
        let got = put_warped(&mut dst, &mut map, &child, (3, 2), (0.0, 0.0), Rect::new(0.0, 0.0, 2.0, 3.0), &m, 0, 1);
        assert_eq!(got, (true, true));
        for y in 0..3 {
            for x in 0..2 {
                assert_eq!(dst.data[y * 2 + x] & 0xff_ffff, child.data[(1 - x) * 3 + y] & 0xff_ffff, "pixel ({x}, {y})");
                assert_eq!(map.hit(x as f32, y as f32), Some(1));
            }
        }
    }

    #[test]
    fn an_upscaled_child_is_blended_bilinearly_and_clamped_at_its_edges() {
        let mut child = fill(2, 1, 0);
        child.data[1] = 0x00c8_c8c8;
        let m = warped((0, 0), (4, 1), 0xff00_0000, [0.5, 0.0, 0.0, 0.5, 0.0, 0.0]);
        let mut dst = owner(4, 1, &m, (0, 0));
        let mut map = Surface::default();
        assert!(map.reset(&dst));
        assert_eq!(put_warped(&mut dst, &mut map, &child, (2, 1), (0.0, 0.0), Rect::new(0.0, 0.0, 4.0, 1.0), &m, 0, 1), (true, true));
        let got: Vec<u32> = dst.data.iter().map(|p| p & 255).collect();
        assert!(got.iter().zip([0u32, 50, 150, 200]).all(|(&g, w)| g.abs_diff(w) <= 1), "{got:?}");
    }

    #[test]
    fn a_warped_child_follows_the_matte_the_tolerance_occluders_and_its_own_bounds() {
        let child = fill(4, 4, 0x00ff_ffff);
        // Half transparent over a grey: K = 0x40, T = 128.
        let mut m = warped((0, 0), (4, 1), 0x8040_4040, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
        m.occluders = vec![(3, 0, 1, 1)];
        let mut dst = owner(4, 1, &m, (0, 0));
        dst.data[1] = 0x00ff_0000; // not the owner's marker mix: left alone
        let mut map = Surface::default();
        assert!(map.reset(&dst));
        assert_eq!(put_warped(&mut dst, &mut map, &child, (4, 4), (0.0, 0.0), Rect::new(0.0, 0.0, 4.0, 1.0), &m, 0, 1), (true, true));
        let shown = 0x40 + mul(128, 255);
        assert_eq!(dst.data[0] & 0xff_ffff, shown * 0x01_0101);
        assert_eq!(dst.data[1], 0x00ff_0000);
        assert_eq!(map.hit(1.0, 0.0), Some(0));
        // The occluder keeps the input with the owner, the pixel is composed.
        assert_eq!(dst.data[3] & 0xff_ffff, shown * 0x01_0101);
        assert_eq!((map.hit(0.0, 0.0), map.hit(3.0, 0.0)), (Some(1), Some(0)));
        // A partly covered pixel accepts a larger deviation than a fully visible one.
        let mut half = warped((0, 0), (2, 1), 0x8040_4040, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
        let mut dst = owner(2, 1, &half, (0, 0));
        dst.data[0] += 8;
        assert!(map.reset(&dst));
        assert_eq!(put_warped(&mut dst, &mut map, &child, (4, 4), (0.0, 0.0), Rect::new(0.0, 0.0, 2.0, 1.0), &half, 0, 1), (true, true));
        assert_eq!(map.hit(0.0, 0.0), Some(1));
        half.pixels = vec![0xff00_0000; 2].into();
        let mut dst = owner(2, 1, &half, (0, 0));
        dst.data[0] += 8;
        assert!(map.reset(&dst));
        put_warped(&mut dst, &mut map, &child, (4, 4), (0.0, 0.0), Rect::new(0.0, 0.0, 2.0, 1.0), &half, 0, 1);
        assert_eq!((map.hit(0.0, 0.0), map.hit(1.0, 0.0)), (Some(0), Some(1)));
        // A map that sends every pixel more than a pixel outside the child composes nothing.
        let far = warped((0, 0), (4, 1), 0xff00_0000, [1.0, 0.0, 0.0, 1.0, 50.0, 0.0]);
        let mut dst = owner(4, 1, &far, (0, 0));
        let before = dst.data.clone();
        assert!(map.reset(&dst));
        assert_eq!(put_warped(&mut dst, &mut map, &child, (4, 4), (0.0, 0.0), Rect::new(0.0, 0.0, 4.0, 1.0), &far, 0, 1), (false, false));
        assert_eq!(dst.data, before);
        // Hostile values and a matte that lies about its size do nothing.
        let mut bad = warped((0, 0), (4, 1), 0xff00_0000, [f32::NAN, 0.0, 0.0, 1.0, 0.0, 0.0]);
        assert_eq!(put_warped(&mut dst, &mut map, &child, (4, 4), (0.0, 0.0), Rect::new(0.0, 0.0, 4.0, 1.0), &bad, 0, 1), (false, false));
        bad.xform = Some([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
        bad.pixels = vec![0xff00_0000; 3].into();
        assert_eq!(put_warped(&mut dst, &mut map, &child, (4, 4), (0.0, 0.0), Rect::new(0.0, 0.0, 4.0, 1.0), &bad, 0, 1), (false, false));
        let wide = RemoteMatte { id: 1, offset: (i32::MIN, i32::MAX), width: u32::MAX, height: u32::MAX, pixels: Vec::<u32>::new().into(), tint: None, occluders: vec![(i32::MAX, i32::MIN, u32::MAX, u32::MAX)], xform: Some([1.0; 6]), through: Default::default() };
        assert_eq!(put_warped(&mut dst, &mut map, &child, (4, 4), (0.0, 0.0), Rect::new(0.0, 0.0, 4.0, 1.0), &wide, 0, 1), (false, false));
        // A child may not claim pixels for the owner's own token.
        assert!(map.reset(&dst));
        assert_eq!(put_warped(&mut dst, &mut map, &child, (4, 4), (0.0, 0.0), Rect::new(0.0, 0.0, 4.0, 1.0), &far, 1, 1), (false, false));
    }

    /// The per-pixel implementation `put_warped` replaced, kept as the reference.
    impl Surface {
        #[allow(clippy::too_many_arguments)]
    fn put_warped_reference(
        &mut self, dst: &mut Canvas, src: &Canvas, size: (u32, u32), origin: (f32, f32), clip: Rect,
        marker: u32, owner: u8, token: u8, matte: &RemoteMatte,
    ) -> (bool, bool) {
        let Some(a) = matte.xform else { return (false, false) };
        if size.0 == 0 || size.1 == 0 || token == 0 || token == owner || self.is_planar(owner)
            || self.width != dst.width as usize || self.height != dst.height as usize
            || src.width == 0 || src.height == 0 || src.data.len() < src.width as usize * src.height as usize
            || ![origin.0, origin.1, clip.x, clip.y, clip.w, clip.h].iter().all(|f| f.is_finite())
            || !a.iter().all(|v| v.is_finite() && v.abs() < 1.0e7)
            || clip.is_empty() || matte.width == 0 || matte.height == 0
            || matte.pixels.len() as u64 != u64::from(matte.width) * u64::from(matte.height)
            || matte.tint.as_ref().is_some_and(|t| t.len() != matte.pixels.len()) {
            return (false, false);
        }
        let (x, y) = (origin.0.round() as i64, origin.1.round() as i64);
        let (mx, my) = (x + i64::from(matte.offset.0), y + i64::from(matte.offset.1));
        // The clip is the bounding box of a shape that cuts through pixels: round outwards.
        let x0 = (clip.x.floor() as i64).max(mx).max(0);
        let y0 = (clip.y.floor() as i64).max(my).max(0);
        let x1 = (clip.right().ceil() as i64).min(mx + i64::from(matte.width)).min(self.width as i64);
        let y1 = (clip.bottom().ceil() as i64).min(my + i64::from(matte.height)).min(self.height as i64);
        if x1 <= x0 || y1 <= y0 { return (false, false); }
        let rows = y0 as usize * self.width..y1 as usize * self.width;
        self.written = Some(match self.written.take() {
            Some(old) => old.start.min(rows.start)..old.end.max(rows.end),
            None => rows,
        });
        let width = self.width;
        let m = channels(marker);
        // Source pixels per target pixel (a child kept at a smaller backing store).
        let (kx, ky) = (src.width as f32 / size.0 as f32, src.height as f32 / size.1 as f32);
        let (sw, sh) = (src.width as i64, src.height as i64);
        let (fw, fh) = (size.0 as f32, size.1 as f32);
        let occluders: Vec<(i64, i64, i64, i64)> = matte.occluders.iter().map(|&(ox, oy, ow, oh)|
            (mx + i64::from(ox), my + i64::from(oy), mx + i64::from(ox) + i64::from(ow), my + i64::from(oy) + i64::from(oh))).collect();
        let (mut any, mut seen) = (false, false);
        let mut occ: Vec<(i64, i64)> = Vec::new();
        // The run-length matte rows, expanded one row at a time.
        let (mut mbuf, mut tbuf) = (vec![0u32; (x1 - x0) as usize], vec![0u32; if matte.tint.is_some() { (x1 - x0) as usize } else { 0 }]);
        for dy in y0..y1 {
            let at = dy as usize * width + x0 as usize;
            let len = (x1 - x0) as usize;
            let pixels = &mut dst.data[at..at + len];
            let tags = &mut self.ownership[at..at + len];
            let mat = (dy - my) as usize * matte.width as usize + (x0 - mx) as usize;
            matte.pixels.copy_to(mat, &mut mbuf);
            let mrow = &mbuf[..];
            let trow = matte.tint.as_ref().map(|t| { t.copy_to(mat, &mut tbuf); &tbuf[..] });
            // The child position of this row's first pixel centre, and its step per pixel.
            let (u, v) = ((x0 - x) as f32 + 0.5, (dy - y) as f32 + 0.5);
            let (mut cx, mut cy) = (a[0] * u + a[2] * v + a[4], a[1] * u + a[3] * v + a[5]);
            occ.clear();
            occ.extend(occluders.iter().filter(|o| dy >= o.1 && dy < o.3).map(|o| (o.0, o.2)));
            for j in 0..len {
                let (px, py) = (cx, cy);
                cx += a[0];
                cy += a[1];
                if tags[j] != owner { continue; }
                let word = mrow[j];
                let tt = word >> 24;
                if tt == 0 { continue; }
                let k = channels(word);
                let tm = match trow { Some(t) => channels(t[j]), None => [tt; 3] };
                let (d, have) = (pixels[j], channels(pixels[j]));
                // The anti-aliased edge of a turned box is not exactly linear in the
                // marker (the owner resamples its placeholder): allow more there.
                let tol = if tt >= 250 && trow.is_none() { MATTE_TOLERANCE } else { WARP_EDGE_TOLERANCE };
                if (0..3).any(|q| have[q].abs_diff((k[q] + mul(tm[q], m[q])).min(255)) > tol) { continue; }
                // Bilinear at the pixel centre; the border pixels extend by one pixel.
                if px < -1.0 || py < -1.0 || px > fw + 1.0 || py > fh + 1.0 { continue; }
                let (sx, sy) = ((px * kx - 0.5).clamp(0.0, (sw - 1) as f32), (py * ky - 0.5).clamp(0.0, (sh - 1) as f32));
                let (ix, iy) = (sx as i64, sy as i64);
                let (fx, fy) = (((sx - ix as f32) * 256.0) as u32, ((sy - iy as f32) * 256.0) as u32);
                let (ix1, iy1) = ((ix + 1).min(sw - 1), (iy + 1).min(sh - 1));
                let row = |r: i64| r as usize * src.width as usize;
                let (p00, p10, p01, p11) = (src.data[row(iy) + ix as usize], src.data[row(iy) + ix1 as usize], src.data[row(iy1) + ix as usize], src.data[row(iy1) + ix1 as usize]);
                let lerp = |s: u32| {
                    let c = |p: u32| (p >> s) & 255;
                    let top = c(p00) * (256 - fx) + c(p10) * fx;
                    let bottom = c(p01) * (256 - fx) + c(p11) * fx;
                    (top * (256 - fy) + bottom * fy + 32768) >> 16
                };
                let cc = [lerp(16), lerp(8), lerp(0)];
                pixels[j] = (d & 0xff00_0000) | pack([0, 1, 2].map(|q| k[q] + mul(tm[q], cc[q])));
                seen = true;
                let abs = x0 + j as i64;
                if !occ.iter().any(|&(l, r)| abs >= l && abs < r) { tags[j] = token; any = true; }
            }
        }
        (any, seen)
    }
    }

    fn invert_affine([a, b, c, d, e, f]: [f32; 6]) -> Option<[f32; 6]> {
        let det = a * d - b * c;
        if !det.is_finite() || det.abs() < 1e-3 { return None; }
        Some([d / det, -b / det, -c / det, a / det, (c * f - d * e) / det, (b * e - a * f) / det])
    }

    /// Tiny deterministic generator for the randomised equivalence test.
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u32 { self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407); (self.0 >> 33) as u32 }
        fn below(&mut self, n: u32) -> u32 { self.next() % n }
        fn unit(&mut self) -> f32 { (self.next() % 1_000_000) as f32 / 1_000_000.0 }
    }

    #[test]
    fn the_fast_warp_is_bit_identical_to_the_reference_over_random_transforms() {
        let mut rng = Lcg(0x5eed_1234);
        let (mut composed, mut skipped) = (0, 0);
        for case in 0..300 {
            let (w, h) = (24 + rng.below(70), 20 + rng.below(60));
            let size = (4 + rng.below(40), 4 + rng.below(40));
            // The raster may be kept smaller or larger than the box it is shown in.
            let src_dims = if rng.below(3) == 0 { (size.0 + rng.below(9), size.1 + rng.below(9)) } else { size };
            let mut child = Canvas::new(src_dims.0, src_dims.1);
            for p in child.data.iter_mut() { *p = rng.next() & 0xff_ffff; }
            let angle = (rng.unit() - 0.5) * 6.4;
            let (sx, sy) = (0.3 + rng.unit() * 2.5, 0.3 + rng.unit() * 2.5);
            let skew = if rng.below(4) == 0 { (rng.unit() - 0.5) * 0.8 } else { 0.0 };
            let (c, s) = (angle.cos(), angle.sin());
            let (e, f) = (rng.unit() * w as f32 - size.0 as f32 * 0.5, rng.unit() * h as f32 - size.1 as f32 * 0.5);
            // Forward map child -> device, inverted (the matte stores the inverse).
            let fwd = [c * sx, s * sx, -s * sy + c * sy * skew, c * sy, e, f];
            let Some(inv) = invert_affine(fwd) else { skipped += 1; continue };
            // Mostly uniform words, sometimes a partly transparent one with a tint or several runs.
            let words: Vec<u32> = (0..(w * h) as usize).map(|i| match (case % 4, (i / 7) % 5) {
                (0, _) => 0xff00_0000,
                (1, _) => 0x8040_4040,
                (2, 0) => 0,
                (2, _) => 0xff10_2030,
                (_, n) => (u32::from(255 - n as u8 * 40) << 24) | (rng.next() & 0x3f3f3f),
            }).collect();
            let mut m = matte((0, 0), w, h, words);
            if case % 5 == 0 {
                m.tint = Some((0..(w * h) as usize).map(|i| 0x0010_1010 * (1 + (i as u32 % 9)) % 0x00ff_ffff).collect::<Vec<u32>>().into());
            }
            m.xform = Some(inv);
            if case % 3 == 0 { m.occluders = vec![(rng.below(w / 2) as i32, rng.below(h / 2) as i32, 1 + rng.below(w / 2), 1 + rng.below(h / 2))]; }
            let owner_at = (rng.below(3) as i32 - 1, rng.below(3) as i32 - 1);
            let mut base = owner(w, h, &m, owner_at);
            // Some pixels are not the owner's marker mix, some are slightly off.
            for _ in 0..(w * h / 9) { let i = rng.below(w * h) as usize; base.data[i] = if rng.below(2) == 0 { rng.next() & 0xff_ffff } else { base.data[i].wrapping_add(rng.below(14)) }; }
            let origin = (owner_at.0 as f32 + rng.unit() * 0.4 - 0.2, owner_at.1 as f32 + rng.unit() * 0.4 - 0.2);
            let clip = Rect::new(rng.below(8) as f32 - 3.0 + rng.unit(), rng.below(8) as f32 - 3.0, w as f32 - rng.below(12) as f32, h as f32 - rng.below(12) as f32);
            let token = 1 + rng.below(3) as u8;
            let (mut a, mut b) = (Canvas::new(w, h), Canvas::new(w, h));
            a.data.copy_from_slice(&base.data);
            b.data.copy_from_slice(&base.data);
            let (mut ma, mut mb) = (Surface::default(), Surface::default());
            assert!(ma.reset(&a) && mb.reset(&b));
            let got = ma.put_warped(&mut a, &child, size, origin, clip, MARKER, 0, token, &m);
            let want = mb.put_warped_reference(&mut b, &child, size, origin, clip, MARKER, 0, token, &m);
            assert_eq!(got, want, "case {case}");
            composed += usize::from(got.1);
            assert_eq!(a.data, b.data, "case {case}: pixels");
            assert_eq!(ma.ownership, mb.ownership, "case {case}: ownership");
            assert_eq!(ma.written, mb.written, "case {case}: written rows");
        }
        assert!(composed > 150 && skipped < 20, "the cases must exercise the composition: {composed} composed, {skipped} skipped");
    }

    /// `cargo test --profile ci -p rabbithole --bin rabbithole warp_timing -- --ignored --nocapture`:
    /// a rotated 600x400 child over a uniform matte, against the plain per-pixel rule.
    #[test]
    #[ignore]
    fn warp_timing_against_the_plain_rule() {
        let (w, h) = (1280u32, 800u32);
        let (cw, ch) = (600u32, 400u32);
        let mut child = Canvas::new(cw, ch);
        for (i, p) in child.data.iter_mut().enumerate() { *p = (i as u32).wrapping_mul(2654435761) & 0xff_ffff; }
        let r = 15f32.to_radians();
        // Child -> viewport: rotate about the child's centre placed at (640, 400); the map is its inverse.
        let (c, s) = (r.cos(), r.sin());
        let xform = [c, -s, s, c, (cw as f32 / 2.0) - c * 640.0 - s * 400.0, (ch as f32 / 2.0) + s * 640.0 - c * 400.0];
        let m = warped((0, 0), (w, h), 0xff00_0000, xform);
        let clip = Rect::new(0.0, 0.0, w as f32, h as f32);
        let mut dst = owner(w, h, &m, (0, 0));
        let mut map = Surface::default();
        let start = dst.data.clone();
        let mut best = f64::MAX;
        for _ in 0..5 {
            dst.data.copy_from_slice(&start);
            assert!(map.reset(&dst));
            let t = std::time::Instant::now();
            put_warped(&mut dst, &mut map, &child, (cw, ch), (0.0, 0.0), clip, &m, 0, 1);
            best = best.min(t.elapsed().as_nanos() as f64);
        }
        let covered = dst.data.iter().zip(&start).filter(|(a, b)| a != b).count();
        println!("warp timing: {:.2} ns per matte pixel ({:.2} ns per composed pixel, {covered} composed)", best / f64::from(w * h), best / covered.max(1) as f64);
        let mut reference = f64::MAX;
        for _ in 0..5 {
            dst.data.copy_from_slice(&start);
            assert!(map.reset(&dst));
            let t = std::time::Instant::now();
            map.put_warped_reference(&mut dst, &child, (cw, ch), (0.0, 0.0), clip, MARKER, 0, 1, &m);
            reference = reference.min(t.elapsed().as_nanos() as f64);
        }
        println!("warp timing reference: {:.2} ns per composed pixel", reference / covered.max(1) as f64);
    }
}
