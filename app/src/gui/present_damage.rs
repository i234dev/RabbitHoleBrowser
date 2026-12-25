//! Window damage for presenting only what changed (`RH_TILES=1`, off with
//! `RH_TILES_NO_DAMAGE=1`; Android: opt-in with `debug.rabbithole.tiles` and
//! `debug.rabbithole.ton_damage`).
//!
//! The UI repaints its whole canvas every redraw, so what changed is found
//! by comparing the new canvas with the one presented before it: the
//! damage is the bounding box of the pixels that differ, and the copy to
//! the window (and, on Android, the swizzle) covers only that box. The
//! pixels shown are those of a full present by construction. Anything the
//! tracker cannot vouch for (a new size, a new geometry, no previous
//! canvas) is reported as the whole canvas.

#![allow(dead_code)]

/// A rectangle of canvas pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DRect {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

impl DRect {
    pub fn right(&self) -> usize { self.x + self.w }
    pub fn bottom(&self) -> usize { self.y + self.h }
    pub fn is_empty(&self) -> bool { self.w == 0 || self.h == 0 }

    /// The smallest rectangle holding both (an empty one adds nothing).
    pub fn union(self, other: DRect) -> DRect {
        if self.is_empty() { return other; }
        if other.is_empty() { return self; }
        let (x, y) = (self.x.min(other.x), self.y.min(other.y));
        DRect { x, y, w: self.right().max(other.right()) - x, h: self.bottom().max(other.bottom()) - y }
    }
}

/// `None` is the whole canvas; a rectangle is all that changed.
pub(crate) type Damage = Option<DRect>;

/// The union of two damages (the whole canvas if either is).
pub(crate) fn union(a: Damage, b: Damage) -> Damage {
    Some(a?.union(b?))
}

/// Whether presenting with damage is on. On Android it is opt-in
/// (`debug.rabbithole.ton_damage` = 1): on the A50 a dirty rectangle made
/// `ANativeWindow_lock` cost about 5 ms more per frame than the swizzle it saved.
pub(crate) fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    #[cfg(target_os = "android")]
    let on = || rabbithole_engine::tiles::opt_in("DAMAGE");
    #[cfg(not(target_os = "android"))]
    let on = || rabbithole_engine::tiles::feature("DAMAGE");
    *ON.get_or_init(on)
}

/// The last canvas pixels handed to the window, to compare the next canvas
/// with. Only the regions the presenter samples are kept (in a tiled scene
/// the chrome and the CPU-composed patches, a small part of a phone-sized
/// window); a whole-canvas diff is one region the size of the canvas.
#[derive(Default)]
pub(crate) struct DamageTracker {
    size: (usize, usize),
    key: u64,
    /// A previous canvas is known (`regions` came from it).
    valid: bool,
    /// The pixels of each region sampled last time: its rows, `w` wide.
    regions: Vec<(DRect, Vec<u32>)>,
}

impl DamageTracker {
    /// Forget the previous canvas: the next damage is the whole canvas.
    pub fn reset(&mut self) {
        self.valid = false;
        self.regions = Vec::new();
    }

    /// Bytes of previous pixels the tracker holds.
    pub fn retained_bytes(&self) -> usize {
        self.regions.iter().map(|(_, p)| p.len() * 4).sum()
    }

    /// Compare `cur` (`w` x `h`) with the previous canvas, remember it, and
    /// return what changed. `key` stands for everything besides the pixels
    /// that places them in the window (origin, surface size, background):
    /// when it changes, the answer is the whole canvas.
    pub fn diff(&mut self, cur: &[u32], w: usize, h: usize, key: u64) -> Damage {
        self.diff_regions(cur, w, h, key, std::iter::once(DRect { x: 0, y: 0, w, h }))
    }

    /// [`Self::diff_regions`] when only `rows` can have changed since the last
    /// call: those are compared, the rest is taken as it was. None when the
    /// previous canvas is not known part for part, and all must be compared.
    pub fn diff_rows(&mut self, cur: &[u32], w: usize, h: usize, key: u64,
        regions: impl Iterator<Item = DRect> + Clone, rows: std::ops::Range<usize>) -> Option<DRect>
    {
        let known = |r: &DRect| self.regions.iter().any(|(o, _)| o == r);
        if !self.valid || self.size != (w, h) || self.key != key || w.checked_mul(h) != Some(cur.len())
            || !regions.clone().filter(|r| !r.is_empty()).all(|r| known(&r)) {
            return None;
        }
        let mut damage = DRect { x: 0, y: 0, w: 0, h: 0 };
        for (r, prev) in &mut self.regions {
            let (top, bottom) = (r.y.max(rows.start), r.bottom().min(rows.end));
            if top >= bottom || !regions.clone().any(|o| o == *r) { continue; }
            let part = DRect { x: r.x, y: top, w: r.w, h: bottom - top };
            let held = &mut prev[(top - r.y) * r.w..(bottom - r.y) * r.w];
            if let Some(changed) = diff_rect(held, cur, w, part) {
                for y in changed.y..changed.bottom() {
                    let at = (y - top) * r.w + (changed.x - r.x);
                    held[at..at + changed.w].copy_from_slice(&cur[y * w + changed.x..y * w + changed.right()]);
                }
                damage = damage.union(changed);
            }
        }
        Some(damage)
    }

    /// Compare just the parts of the canvas the presenter reads. In a tiled
    /// scene these are the chrome and the CPU-composed patches (e.g. embeds).
    /// Always refresh a new or moved region: the texture between regions can
    /// hold arbitrary pixels from an earlier upload, even across a dropped frame.
    pub fn diff_regions(&mut self, cur: &[u32], w: usize, h: usize, key: u64,
        regions: impl Iterator<Item = DRect> + Clone) -> Damage
    {
        if w.checked_mul(h) != Some(cur.len()) || w == 0 || h == 0 {
            self.reset();
            return None;
        }
        let fresh = !self.valid || self.size != (w, h) || self.key != key;
        if fresh {
            self.regions = Vec::new();
            self.size = (w, h);
            self.key = key;
            self.valid = true;
        }
        let mut old = std::mem::take(&mut self.regions);
        let mut next: Vec<(DRect, Vec<u32>)> = Vec::new();
        let mut damage = DRect { x: 0, y: 0, w: 0, h: 0 };
        for r in regions {
            if r.x > w || r.w > w - r.x || r.y > h || r.h > h - r.y {
                self.reset();
                return None;
            }
            if r.is_empty() || next.iter().any(|(o, _)| *o == r) { continue; }
            let kept = old.iter().position(|(o, _)| *o == r).map(|p| old.swap_remove(p).1);
            let pixels = match kept {
                Some(mut prev) => {
                    if let Some(changed) = diff_rect(&prev, cur, w, r) {
                        for y in changed.y..changed.bottom() {
                            let at = (y - r.y) * r.w + (changed.x - r.x);
                            prev[at..at + changed.w].copy_from_slice(&cur[y * w + changed.x..y * w + changed.right()]);
                        }
                        damage = damage.union(changed);
                    }
                    prev
                }
                None => {
                    if !fresh { damage = damage.union(r); }
                    let mut prev = Vec::with_capacity(r.w * r.h);
                    for y in r.y..r.bottom() {
                        prev.extend_from_slice(&cur[y * w + r.x..y * w + r.right()]);
                    }
                    prev
                }
            };
            next.push((r, pixels));
        }
        self.regions = next;
        (!fresh).then_some(damage)
    }
}

/// The bounding box of the pixels of `cur` that differ from `prev` (the
/// rows of region `r`, `r.w` wide), if any.
fn diff_rect(prev: &[u32], cur: &[u32], w: usize, r: DRect) -> Option<DRect> {
    let before = |y: usize| &prev[(y - r.y) * r.w..(y - r.y + 1) * r.w];
    let now = |y: usize| &cur[y * w + r.x..y * w + r.right()];
    let same = |y| before(y) == now(y);
    let top = (r.y..r.bottom()).find(|&y| !same(y))?;
    let bottom = (top..r.bottom()).rev().find(|&y| !same(y)).unwrap_or(top);
    let (mut x0, mut x1) = (r.w, 0);
    for y in top..=bottom {
        let (a, b) = (before(y), now(y));
        if let Some(first) = a.iter().zip(b).position(|(p, c)| p != c) {
            let last = a.iter().zip(b).rposition(|(p, c)| p != c).unwrap_or(first);
            x0 = x0.min(first);
            x1 = x1.max(last + 1);
            if x0 == 0 && x1 == r.w { break; }
        }
    }
    Some(DRect { x: r.x + x0, y: top, w: x1 - x0, h: bottom + 1 - top })
}

/// Write `region` (window pixels: left, top, right, bottom) of an Android
/// window buffer of `stride` pixels per row: `convert`ed canvas pixels
/// where the canvas (`cw` x `ch` at `origin`) covers the window, `bg`
/// elsewhere. The window is `full` pixels. With the whole window as the
/// region this is the full present.
#[allow(clippy::too_many_arguments)]
pub(crate) fn compose_region(dst: &mut [u32], stride: usize, full: (usize, usize), region: (usize, usize, usize, usize), canvas: &[u32], cw: usize, ch: usize, origin: (usize, usize), bg: u32, convert: fn(u32) -> u32) {
    let (fw, fh) = full;
    let (l, t, r, b) = (region.0.min(fw), region.1.min(fh), region.2.min(fw), region.3.min(fh));
    if l >= r {
        return;
    }
    // The window columns the canvas covers.
    let cov_l = origin.0.min(fw);
    let cov_r = (origin.0 + cw).min(fw);
    for y in t..b {
        let row = &mut dst[y * stride..y * stride + fw];
        match y.checked_sub(origin.1).filter(|c| *c < ch) {
            Some(cy) => {
                let (a, z) = (l.max(cov_l), r.min(cov_r));
                if a >= z {
                    row[l..r].fill(bg);
                    continue;
                }
                row[l..a].fill(bg);
                for (d, &s) in row[a..z].iter_mut().zip(&canvas[cy * cw + (a - origin.0)..cy * cw + (z - origin.0)]) {
                    *d = convert(s);
                }
                row[z..r].fill(bg);
            }
            None => row[l..r].fill(bg),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn swz(p: u32) -> u32 { (p.swap_bytes() >> 8) | 0xff00_0000 }

    fn lcg(seed: &mut u64) -> u32 {
        *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (*seed >> 33) as u32
    }

    /// Told which rows changed, the tracker reports and remembers what a full
    /// comparison would, and looks at nothing else.
    #[test]
    fn diff_rows_compares_only_those_rows() {
        let (w, h) = (10, 8);
        let bars = [DRect { x: 0, y: 0, w: 10, h: 3 }, DRect { x: 0, y: 6, w: 10, h: 2 }];
        let mut t = DamageTracker::default();
        let mut c = vec![1u32; w * h];
        assert_eq!(t.diff_rows(&c, w, h, 0, bars.iter().copied(), 2..3), None, "nothing to compare with");
        assert_eq!(t.diff_regions(&c, w, h, 0, bars.iter().copied()), None);
        c[2 * w + 4] = 2;
        c[2 * w + 7] = 2;
        assert_eq!(t.diff_rows(&c, w, h, 0, bars.iter().copied(), 2..4), Some(DRect { x: 4, y: 2, w: 4, h: 1 }));
        assert_eq!(t.diff_regions(&c, w, h, 0, bars.iter().copied()), Some(DRect { x: 0, y: 0, w: 0, h: 0 }), "remembered");
        assert_eq!(t.diff_rows(&c, w, h, 1, bars.iter().copied(), 2..3), None, "another place in the window");
        let moved = [DRect { x: 0, y: 1, w: 10, h: 3 }];
        assert_eq!(t.diff_rows(&c, w, h, 0, moved.iter().copied(), 2..3), None, "another region");
    }

    #[test]
    fn diff_finds_the_changed_box_and_remembers_it() {
        let (w, h) = (10, 8);
        let mut t = DamageTracker::default();
        let mut c = vec![1u32; w * h];
        assert_eq!(t.diff(&c, w, h, 0), None, "no previous canvas");
        assert_eq!(t.diff(&c, w, h, 0), Some(DRect { x: 0, y: 0, w: 0, h: 0 }));
        c[2 * w + 3] = 9;
        c[5 * w + 7] = 9;
        assert_eq!(t.diff(&c, w, h, 0), Some(DRect { x: 3, y: 2, w: 5, h: 4 }));
        assert_eq!(t.diff(&c, w, h, 0), Some(DRect { x: 0, y: 0, w: 0, h: 0 }), "remembered");
        assert_eq!(t.diff(&c, w, h, 1), None, "a new key is the whole canvas");
        let big = vec![2u32; 12 * 8];
        assert_eq!(t.diff(&big, 12, 8, 1), None, "a new size too");
    }

    #[test]
    fn sampled_pixels_stay_current_as_patches_move_and_frames_drop() {
        let (w, h) = (32, 24);
        let all = DRect { x: 0, y: 0, w, h };
        let mut tracker = DamageTracker::default();
        let mut texture = vec![0; w * h];
        let mut pending = None;
        let mut seed = 41;
        for i in 0..120 {
            let mut canvas = vec![lcg(&mut seed); w * h]; // poison all unused pixels
            let mut regions = vec![DRect { x: 0, y: 0, w, h: 2 + i / 7 % 2 },
                                   DRect { x: 0, y: h - 2, w, h: 2 }];
            if i % 6 < 4 { regions.push(DRect { x: i / 8 % 4, y: 5, w: 12, h: 8 }); }
            if i % 7 != 0 { regions.push(DRect { x: 20, y: 9, w: 6, h: 10 }); }
            if i % 19 == 0 { regions = vec![all]; } // CPU frame
            for r in &regions {
                for y in r.y..r.bottom() {
                    for x in r.x..r.right() {
                        canvas[y * w + x] = if (x + y + i) % 31 == 0 { i as u32 } else { 42 };
                    }
                }
            }
            let dirty = tracker.diff_regions(&canvas, w, h, 0, regions.iter().copied());
            pending = union(pending, dirty);
            if i % 4 == 2 { continue; }
            let upload = pending.unwrap_or(all);
            for y in upload.y..upload.bottom() {
                let row = y * w + upload.x..y * w + upload.right();
                texture[row.clone()].copy_from_slice(&canvas[row]);
            }
            pending = Some(DRect { x: 0, y: 0, w: 0, h: 0 });
            for r in &regions {
                for y in r.y..r.bottom() {
                    let row = y * w + r.x..y * w + r.right();
                    assert_eq!(texture[row.clone()], canvas[row], "frame {i}, region {r:?}");
                }
            }
        }
    }

    #[test]
    fn invalid_sample_rectangles_forget_the_previous_texture() {
        let mut tracker = DamageTracker::default();
        let canvas = [1; 8];
        tracker.diff(&canvas, 4, 2, 0);
        let bogus = DRect { x: 1, y: 0, w: usize::MAX, h: 1 };
        assert_eq!(tracker.diff_regions(&canvas, 4, 2, 0, std::iter::once(bogus)), None);
        assert_eq!(tracker.diff(&canvas, 4, 2, 0), None);
    }

    /// A tiled scene on a phone-sized window compares only the chrome and
    /// the patches: the tracker holds those rows, not a second window.
    #[test]
    fn a_tiled_window_keeps_only_the_sampled_regions() {
        let (w, h) = (1080, 2340);
        let canvas = vec![7u32; w * h];
        let regions = [DRect { x: 0, y: 0, w, h: 200 }, DRect { x: 0, y: h - 150, w, h: 150 }, DRect { x: 100, y: 900, w: 300, h: 200 }];
        let mut tracker = DamageTracker::default();
        tracker.diff_regions(&canvas, w, h, 0, regions.iter().copied());
        tracker.diff_regions(&canvas, w, h, 0, regions.iter().copied());
        let sampled: usize = regions.iter().map(|r| r.w * r.h * 4).sum();
        assert_eq!(tracker.retained_bytes(), sampled);
        assert!(tracker.retained_bytes() < w * h * 4 / 4, "{} of {}", tracker.retained_bytes(), w * h * 4);
        // A whole-canvas frame keeps the whole canvas, and the tiled one frees it again.
        tracker.diff(&canvas, w, h, 0);
        assert_eq!(tracker.retained_bytes(), w * h * 4);
        tracker.diff_regions(&canvas, w, h, 0, regions.iter().copied());
        assert_eq!(tracker.retained_bytes(), sampled);
    }

    #[test]
    fn overlapping_and_repeated_regions_are_compared_alone() {
        let (w, h) = (16, 8);
        let mut c = vec![1u32; w * h];
        let a = DRect { x: 0, y: 0, w, h: 4 };
        let b = DRect { x: 4, y: 2, w: 8, h: 4 };
        let mut t = DamageTracker::default();
        let regions = [a, b, a];
        assert_eq!(t.diff_regions(&c, w, h, 0, regions.iter().copied()), None);
        assert_eq!(t.diff_regions(&c, w, h, 0, regions.iter().copied()), Some(DRect { x: 0, y: 0, w: 0, h: 0 }));
        c[3 * w + 5] = 2; // inside both
        c[5 * w + 6] = 2; // inside b only
        assert_eq!(t.diff_regions(&c, w, h, 0, regions.iter().copied()), Some(DRect { x: 5, y: 3, w: 2, h: 3 }));
        assert_eq!(t.diff_regions(&c, w, h, 0, regions.iter().copied()), Some(DRect { x: 0, y: 0, w: 0, h: 0 }));
    }

    #[test]
    fn union_ignores_empty_and_whole() {
        let a = DRect { x: 1, y: 1, w: 2, h: 2 };
        let e = DRect { x: 0, y: 0, w: 0, h: 0 };
        assert_eq!(a.union(e), a);
        assert_eq!(e.union(a), a);
        assert_eq!(a.union(DRect { x: 5, y: 0, w: 1, h: 1 }), DRect { x: 1, y: 0, w: 5, h: 3 });
        assert_eq!(union(Some(a), None), None);
    }

    /// A damage-only present, over a window that keeps what it holds, shows
    /// the same pixels as a full present of every frame.
    #[test]
    fn damage_presents_match_full_presents() {
        let mut seed = 7u64;
        // A window of 40 x 30 with the canvas 30 x 20 at (5, 6), as on a phone
        // below a status bar; the stride has padding.
        let (fw, fh, cw, ch, origin, stride) = (40usize, 30usize, 30usize, 20usize, (5usize, 6usize), 44usize);
        let bg = 0x00ab_cdef;
        let mut canvas = vec![0x0011_2233u32; cw * ch];
        let mut tracker = DamageTracker::default();
        let mut shown = vec![0u32; stride * fh];
        let mut full_shown = vec![0u32; stride * fh];
        let mut copied = 0usize;
        for step in 0..200 {
            // Mutate a random box of the canvas (sometimes nothing, sometimes all).
            match step % 7 {
                0 => {}
                6 => for p in canvas.iter_mut() { *p = lcg(&mut seed) & 0xffffff },
                _ => {
                    let (x, y) = (lcg(&mut seed) as usize % cw, lcg(&mut seed) as usize % ch);
                    let (bw, bh) = (1 + lcg(&mut seed) as usize % (cw - x), 1 + lcg(&mut seed) as usize % (ch - y));
                    let v = lcg(&mut seed) & 0xffffff;
                    for yy in y..y + bh { for xx in x..x + bw { canvas[yy * cw + xx] = v; } }
                }
            }
            compose_region(&mut full_shown, stride, (fw, fh), (0, 0, fw, fh), &canvas, cw, ch, origin, bg, swz);
            let damage = tracker.diff(&canvas, cw, ch, 3);
            let region = match damage {
                None => (0, 0, fw, fh),
                Some(d) => (origin.0 + d.x, origin.1 + d.y, origin.0 + d.right(), origin.1 + d.bottom()),
            };
            copied += (region.2 - region.0) * (region.3 - region.1);
            compose_region(&mut shown, stride, (fw, fh), region, &canvas, cw, ch, origin, bg, swz);
            assert_eq!(shown, full_shown, "step {step}");
        }
        assert!(copied < 200 * fw * fh, "damage presents copy less than full ones");
    }
}
