//! The generations of the tiles in the frames a tab sends.
//!
//! The browser keeps the tiles of the last frame by layer, column and row, and
//! takes a number that goes back for a tile as a sign of a renderer gone
//! wrong: it ends the process. Every raster takes its number from one counter,
//! but what a layer of the tree shows can change hands (the page as tiles or
//! as one canvas cut into tiles, a layer that gets the place of another), and
//! the new owner may have made its tiles earlier than the last one sent.
//! Those get a new number here, and keep it as long as they are sent.

use super::tiles::{TileKey, TiledFrame};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

pub(super) struct Numbers {
    /// The tiles of the last frame: their own number, and the one sent.
    last: HashMap<TileKey, (u64, u64)>,
    counter: Arc<AtomicU64>,
}

impl Numbers {
    pub fn new(counter: Arc<AtomicU64>) -> Numbers {
        Numbers { last: HashMap::new(), counter }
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
                _ => own,
            };
            if sent != own {
                u.gen = sent;
                // (The patches count in the numbers the tile had.)
                u.patch = None;
            }
            next.insert(u.key, (own, sent));
        }
        self.last = next;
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
        let mut n = Numbers::new(Arc::new(AtomicU64::new(20)));
        let mut sent = |gens: &[u64]| {
            let mut f = frame(gens);
            n.settle(&mut f);
            f.updates.iter().map(|u| u.gen).collect::<Vec<_>>()
        };
        assert_eq!(sent(&[1, 2, 3]), [1, 2, 3]);
        assert_eq!(sent(&[11, 12, 3]), [11, 12, 3]);
        // The first owner is back, with the tiles it had.
        assert_eq!(sent(&[1, 2, 3]), [21, 22, 3]);
        assert_eq!(sent(&[1, 2, 3]), [21, 22, 3]);
        // A new raster has a higher number than any of them.
        assert_eq!(sent(&[1, 30, 3]), [21, 30, 3]);
        // A tile the last frame did not have may have any number.
        assert_eq!(sent(&[1]), [21]);
        assert_eq!(sent(&[1, 2]), [21, 2]);
    }
}
