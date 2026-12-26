//! What the window keeps of the tabs behind the one on show.
//!
//! A frame holds the page some screens above and below the visible part, near
//! 20 MB on a phone. A tab out of view needs just the part it showed, until its
//! page paints again on the way back. A moment after a tab was left, its frame
//! is cut to that part and packed: most of a page is rows equal to the one
//! above and runs of one colour, and unpacking is a few block copies. The
//! packed pictures of all tabs stay under [`MAX_PACKED`]; the ones used
//! longest ago go first, and those tabs show their background colour until
//! the page has painted.

use super::content::Pixels;
use super::{tab::Tab, App};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A tab left for this long is packed (going back and forth costs nothing).
const REST_AFTER: Duration = Duration::from_millis(700);
/// Bytes of packed pictures all tabs may hold.
const MAX_PACKED: usize = 48 << 20;

/// Whether tabs behind are packed: on phones. Elsewhere `RH_PACK_TABS=1`.
fn on() -> bool {
    #[cfg(target_os = "android")]
    return true;
    #[cfg(not(target_os = "android"))]
    {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        cfg!(test) || *ON.get_or_init(|| std::env::var("RH_PACK_TABS").is_ok_and(|v| v == "1"))
    }
}

/// A picture without what repeats. `ops`: a header (kind in the two high bits,
/// a pixel count in the others), then the pixels the kind needs.
pub(crate) struct Packed {
    width: u32,
    height: u32,
    ops: Vec<u32>,
}

/// Pixels equal to those of the row above; one pixel many times; pixels as they are.
const ABOVE: u32 = 0;
const RUN: u32 = 1 << 30;
const PLAIN: u32 = 2 << 30;
const COUNT: u32 = (1 << 30) - 1;
/// Shorter repetitions stay plain.
const MIN_RUN: usize = 4;

impl Packed {
    pub fn new(p: &Pixels) -> Packed {
        let (px, w) = (&p.data[..], p.width as usize);
        let mut ops = Vec::with_capacity(px.len() / 16);
        let plain = |ops: &mut Vec<u32>, from: usize, to: usize| {
            if to > from {
                ops.push(PLAIN | (to - from) as u32);
                ops.extend_from_slice(&px[from..to]);
            }
        };
        let (mut i, mut from) = (0, 0);
        while i < px.len() {
            let above = if w > 0 && i >= w { px[i..].iter().zip(&px[i - w..]).take_while(|(a, b)| a == b).count() } else { 0 };
            let run = if above >= MIN_RUN { 0 } else { px[i..].iter().take_while(|&&a| a == px[i]).count() };
            if above >= MIN_RUN || run >= MIN_RUN {
                plain(&mut ops, from, i);
                if above >= MIN_RUN {
                    ops.push(ABOVE | above as u32);
                    i += above;
                } else {
                    ops.extend([RUN | run as u32, px[i]]);
                    i += run;
                }
                from = i;
            } else {
                i += 1;
            }
        }
        plain(&mut ops, from, px.len());
        ops.shrink_to_fit();
        Packed { width: p.width, height: p.height, ops }
    }

    pub fn bytes(&self) -> usize {
        self.ops.len() * 4
    }

    pub fn unpack(&self) -> Pixels {
        let w = self.width as usize;
        let mut px: Vec<u32> = Vec::with_capacity(w * self.height as usize);
        let mut at = 0;
        while let Some(&op) = self.ops.get(at) {
            let mut n = (op & COUNT) as usize;
            at += 1;
            match op & !COUNT {
                PLAIN => {
                    px.extend_from_slice(&self.ops[at..at + n]);
                    at += n;
                }
                RUN => {
                    px.resize(px.len() + n, self.ops[at]);
                    at += 1;
                }
                _ => while n > 0 {
                    // (A run over several rows repeats rows it wrote itself.)
                    let from = px.len() - w;
                    let step = n.min(w);
                    px.extend_from_within(from..from + step);
                    n -= step;
                },
            }
        }
        Pixels { width: self.width, height: self.height, data: px.into() }
    }
}

impl Tab {
    /// The tab is about to show: its picture as it was left.
    pub(crate) fn unpack_picture(&mut self) {
        self.rest_at = None;
        let start = Instant::now();
        self.shown_at = Some(start);
        let Some(packed) = self.packed.take().filter(|_| self.kept) else { return };
        if let Some(f) = &mut self.frame { f.canvas = Arc::new(packed.unpack()); }
        super::memlog::log_line(&format!("tab={} unpacked {} in {:?}", self.id, super::memlog::fmt_mb(packed.bytes()), start.elapsed()));
    }

    /// The page of the tab on show has painted.
    pub(crate) fn note_painted(&mut self) {
        if let Some(at) = self.shown_at.take() {
            super::memlog::log_line(&format!("tab={} painted {:?} after it was shown", self.id, at.elapsed()));
        }
    }
}

impl App {
    /// Tab `idx` went, or a frame came, out of view.
    pub(crate) fn rest_tab(&mut self, idx: usize) {
        if on() && !self.in_background {
            self.tabs[idx].rest_at = Some(Instant::now() + REST_AFTER);
        }
    }

    /// Pack a tab whose time has come (one at a turn, none while the user
    /// scrolls), and when to look again.
    pub(crate) fn pack_resting_tabs(&mut self) -> Option<Instant> {
        // (Out of view nothing of the tabs behind is held.)
        if self.in_background { return None; }
        let now = Instant::now();
        let due = (0..self.tabs.len()).find(|&i| i != self.active && self.tabs[i].rest_at.is_some_and(|at| at <= now));
        if let Some(idx) = due {
            if self.scroll_held.is_some() {
                self.rest_tab(idx);
            } else {
                self.pack_tab(idx);
            }
        }
        let active = self.active;
        self.tabs.iter().enumerate().filter(|(i, _)| *i != active).filter_map(|(_, t)| t.rest_at).min()
    }

    pub(crate) fn pack_tab(&mut self, idx: usize) {
        self.tabs[idx].rest_at = None;
        if self.tabs[idx].outlived { return; }
        // (A frame at another size or zoom is left as it is: the page paints it again.)
        self.keep_picture_of(idx);
        let tab = &mut self.tabs[idx];
        if !tab.kept || tab.packed.is_some() { return; }
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        tab.embeds.drop_rasters();
        if let Some(f) = &mut tab.frame {
            tab.packed = Some(Packed::new(&f.canvas));
            f.canvas = Arc::new(Pixels::none());
            f.tiles = None;
            f.layers.clear();
            f.video.clear();
        }
        tab.tile_store.forget();
        tab.tile_damage.unknown();
        self.limit_packed(MAX_PACKED);
        super::memlog::purge_later();
    }

    pub(crate) fn packed_bytes(&self) -> usize {
        self.tabs.iter().filter_map(|t| t.packed.as_ref()).map(Packed::bytes).sum()
    }

    pub(crate) fn limit_packed(&mut self, most: usize) {
        let mut held = self.packed_bytes();
        while held > most {
            let Some(oldest) = self.tabs.iter_mut().filter(|t| t.packed.is_some()).min_by_key(|t| t.last_used) else { return };
            held -= oldest.packed.as_ref().map_or(0, Packed::bytes);
            oldest.drop_kept();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(w: u32, h: u32, f: impl Fn(u32, u32) -> u32) -> Pixels {
        Pixels { width: w, height: h, data: (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).map(|(x, y)| f(x, y)).collect::<Vec<u32>>().into() }
    }

    #[test]
    fn a_packed_picture_comes_back_pixel_for_pixel() {
        let noise = |x: u32, y: u32| (x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503)).wrapping_mul(2_246_822_519);
        let text = move |x: u32, y: u32| if y % 20 < 12 && x % 7 < 3 { noise(x, y / 20) } else { 0xffff_ffff };
        for (name, p, most) in [
            ("one colour", picture(300, 200, |_, _| 7), 16),
            ("columns", picture(300, 200, noise_row), 300 * 4 + 64),
            ("text", picture(301, 200, text), 301 * 200 * 2),
            ("noise", picture(300, 200, noise), 300 * 200 * 4 + 64),
            ("one column", picture(1, 9, noise), 64),
            ("nothing", Pixels::none(), 0),
        ] {
            let packed = Packed::new(&p);
            assert!(packed.bytes() <= most, "{name}: {} bytes", packed.bytes());
            let back = packed.unpack();
            assert!((back.width, back.height) == (p.width, p.height) && back.data[..] == p.data[..], "{name}");
        }
        fn noise_row(x: u32, _: u32) -> u32 { x.wrapping_mul(2_654_435_761) }
    }
}
