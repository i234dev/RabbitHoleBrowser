//! The generations of the tiles in the frames a tab sends.
//!
//! The browser keeps the tiles of the last frame by layer, column and row, and
//! takes a number that goes back for a tile as a sign of a renderer gone
//! wrong: it ends the process. Every raster takes its number from one counter,
//! but what a layer of the tree shows can change hands (the page as tiles or
//! as one canvas cut into tiles, a layer that gets the place of another), and
//! the new owner may have made its tiles earlier than the last one sent.
//! Those get a new number here, and keep it as long as they are sent.

use super::tiles::{TileKey, TiledFrame, MAX_TILES};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// Tiles remembered one by one after they went away.
const MAX_GONE: usize = 4 * MAX_TILES;

pub(super) struct Numbers {
    /// The tiles of the last frame: their own number, and the one sent.
    last: HashMap<TileKey, (u64, u64)>,
    /// The number sent last for tiles the last frame did not have: that frame
    /// may have gone out as one canvas, and then the browser still has them.
    gone: HashMap<TileKey, u64>,
    /// No less than any number forgotten by `gone`.
    floor: u64,
    counter: Arc<AtomicU64>,
}

impl Numbers {
    pub fn new(counter: Arc<AtomicU64>) -> Numbers {
        Numbers { last: HashMap::new(), gone: HashMap::new(), floor: 0, counter }
    }

    /// Number the tiles of a frame about to be sent. (One that is not sent
    /// after all must be equal to the last one.)
    pub fn settle(&mut self, frame: &mut TiledFrame) {
        let mut next = HashMap::with_capacity(frame.updates.len());
        for u in &mut frame.updates {
            let own = u.gen;
            let sent = match self.last.get(&u.key) {
                Some(&(o, sent)) if o == own => sent,
                Some(&(_, sent)) if own <= sent => self.counter.fetch_add(1, Ordering::SeqCst) + 1,
                None if own < self.gone.remove(&u.key).unwrap_or(self.floor) => self.counter.fetch_add(1, Ordering::SeqCst) + 1,
                _ => own,
            };
            if sent != own {
                u.gen = sent;
                // (The patches count in the numbers the tile had.)
                u.patch = None;
            }
            next.insert(u.key, (own, sent));
        }
        for (key, (_, sent)) in std::mem::replace(&mut self.last, next) {
            if !self.last.contains_key(&key) {
                self.gone.insert(key, sent);
            }
        }
        if self.gone.len() > MAX_GONE {
            self.floor = self.gone.drain().map(|(_, sent)| sent).fold(self.floor, u64::max);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui::content::tiles::{LayerInfo, LayerTree, TileData, TileLayerKind, TileUpdate};
    use rabbithole_engine::gfx::Color;

    fn frame(gens: &[u64]) -> TiledFrame {
        let base = LayerInfo { id: 0, kind: TileLayerKind::Base, origin_dev: (0, 0), size_dev: (1024, 256), offset_dev: (0, 0), opaque: true, sticky: None, props: None, backdrop: None };
        let tree = LayerTree { layers: vec![base], scale: 1.0, background: Color::WHITE };
        TiledFrame::new(Arc::new(tree), gens.iter().enumerate().map(|(i, &gen)| TileUpdate { key: TileKey { layer: 0, col: i as i32, row: 0 }, gen, data: TileData::Solid(gen as u32), patch: None }).collect())
    }

    #[test]
    fn a_number_never_goes_back_and_a_tile_keeps_the_one_it_got() {
        let mut n = Numbers::new(Arc::new(AtomicU64::new(30)));
        let mut sent = |gens: &[u64]| {
            let mut f = frame(gens);
            n.settle(&mut f);
            f.updates.iter().map(|u| u.gen).collect::<Vec<_>>()
        };
        assert_eq!(sent(&[1, 2, 3]), [1, 2, 3]);
        assert_eq!(sent(&[11, 12, 3]), [11, 12, 3]);
        // The first owner is back, with the tiles it had.
        assert_eq!(sent(&[1, 2, 3]), [31, 32, 3]);
        assert_eq!(sent(&[1, 2, 3]), [31, 32, 3]);
        // A new raster has a higher number than any of them.
        assert_eq!(sent(&[1, 40, 3]), [31, 40, 3]);
    }

    #[test]
    fn a_number_does_not_go_back_after_frames_the_browser_did_not_get_as_tiles() {
        let counter = Arc::new(AtomicU64::new(30));
        let mut n = Numbers::new(counter.clone());
        let mut sent = |gens: &[u64]| {
            let mut f = frame(gens);
            n.settle(&mut f);
            f.updates.iter().map(|u| u.gen).collect::<Vec<_>>()
        };
        // Another layer had the place of the second tile, and the browser has that.
        assert_eq!(sent(&[1, 11, 12]), [1, 11, 12]);
        // This one goes out as a canvas: the browser keeps the tiles above.
        assert_eq!(sent(&[1]), [1]);
        // The first owner comes back with its own; the third tile is the same as ever.
        assert_eq!(sent(&[1, 2, 12]), [1, 31, 12]);
        assert_eq!(sent(&[1, 2, 12]), [1, 31, 12]);
        // The same when too many have come and gone to remember each.
        let many: Vec<u64> = (0..=MAX_GONE as u64).map(|i| 100 + i).collect();
        counter.store(1_000_000, Ordering::SeqCst);
        assert_eq!(sent(&many), many);
        assert!(sent(&[]).is_empty());
        assert_eq!(sent(&[5]), [1_000_001]);
    }
}
