//! The UI's view of a tab's tiles: which generation of each tile it holds,
//! what changed with each frame, and the window damage that follows.
//!
//! Frames are self-contained (they list the pixels of every tile of their
//! window), so presenting does not read the store. The store exists to say
//! what is new: a tile whose generation differs from the one held is
//! `changed`, and only its rectangle needs to be drawn again. Frames that
//! arrive faster than the window redraws are merged by [`TileDamage`]: the
//! changes of a frame the window never showed are still damage.

use super::tiles::{patch_chain_join, patch_chain_valid, tile_rect, LayerTree, PatchStep, TileData, TileKey, TiledFrame, TILE_BYTES};
use std::collections::HashMap;
use std::sync::Arc;

/// What one frame changed.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Delta {
    /// Tiles with pixels or a colour of a generation the store lacked.
    pub changed: Vec<TileKey>,
    /// Tiles at the generation the store holds (sent again or `Unchanged`).
    pub unchanged: u32,
    /// Tiles the store held that the frame no longer covers.
    pub evicted: u32,
    /// Pixel bytes of the changed tiles.
    pub bytes: usize,
    /// The layer tree is not the one of the frame before (scale, layers).
    pub tree_changed: bool,
}

#[derive(Default)]
pub struct TileStore {
    gens: HashMap<TileKey, u64>,
    /// Per tile, the patches in place that led to the generation held, over
    /// every generation seen since the last full raster (frames the window
    /// never showed included): what a texture of an older generation misses.
    chains: HashMap<TileKey, Arc<[PatchStep]>>,
    tree: Option<Arc<LayerTree>>,
    /// Frames applied, tiles changed and left alone, bytes of changed tiles
    /// over the life of the store (diagnostics).
    pub totals: Totals,
    /// Counts the times the store was forgotten: what a generation means
    /// (the tab's tiles restarted) changes with it.
    pub epoch: u64,
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Totals {
    pub frames: u64,
    pub changed: u64,
    pub unchanged: u64,
    pub bytes: u64,
}

impl TileStore {
    pub fn new() -> TileStore {
        TileStore::default()
    }

    pub fn len(&self) -> usize {
        self.gens.len()
    }

    pub fn forget(&mut self) {
        self.gens.clear();
        self.chains.clear();
        self.tree = None;
        self.epoch += 1;
    }

    /// Take a frame's tiles: what is new is returned, what the frame does
    /// not cover is dropped. The patch info of the frame's tiles is replaced
    /// by the chain over all the frames seen (a frame holds what the sender
    /// knew of the one before it; frames the window skipped must not lose
    /// their part).
    pub fn apply(&mut self, frame: &mut TiledFrame) -> Delta {
        let mut d = Delta { tree_changed: !self.tree.as_ref().is_some_and(|t| same_tree(t, &frame.tree)), ..Delta::default() };
        if d.tree_changed && self.tree.as_ref().is_some_and(|t| t.scale != frame.tree.scale || t.layers.len() != frame.tree.layers.len()) {
            // Another scale or another set of layers: nothing held is good.
            self.gens.clear();
            self.chains.clear();
        }
        for u in &mut frame.updates {
            // What the sender knew of how the pixels came about, if well formed.
            let gen = u.gen;
            let sent = u.patch.take().filter(|p| patch_chain_valid(p, gen));
            match &u.data {
                TileData::Unchanged => d.unchanged += 1,
                data => {
                    if self.gens.get(&u.key) == Some(&u.gen) {
                        d.unchanged += 1;
                    } else {
                        let old = self.gens.insert(u.key, u.gen);
                        match (sent, old, matches!(data, TileData::Pixels(_))) {
                            (Some(new), Some(old_gen), true) => {
                                let chain = patch_chain_join(self.chains.get(&u.key).map_or(&[][..], |c| &c[..]), old_gen, &new);
                                self.chains.insert(u.key, Arc::from(chain));
                            }
                            (Some(new), None, true) => {
                                self.chains.insert(u.key, Arc::from(&new[..]));
                            }
                            _ => {
                                self.chains.remove(&u.key);
                            }
                        }
                        d.changed.push(u.key);
                        if matches!(data, TileData::Pixels(_)) {
                            d.bytes += TILE_BYTES;
                        }
                    }
                }
            }
            u.patch = if matches!(u.data, TileData::Pixels(_)) { self.chains.get(&u.key).cloned() } else { None };
        }
        {
            let keep: std::collections::HashSet<TileKey> = frame.updates.iter().map(|u| u.key).collect();
            let before = self.gens.len();
            self.gens.retain(|k, _| keep.contains(k));
            self.chains.retain(|k, _| keep.contains(k));
            d.evicted = (before - self.gens.len()) as u32;
        }
        self.tree = Some(frame.tree.clone());
        self.totals.frames += 1;
        self.totals.changed += d.changed.len() as u64;
        self.totals.unchanged += d.unchanged as u64;
        self.totals.bytes += d.bytes as u64;
        d
    }
}

fn same_tree(a: &Arc<LayerTree>, b: &Arc<LayerTree>) -> bool {
    Arc::ptr_eq(a, b) || (a.scale == b.scale && a.layers.len() == b.layers.len() && a.background == b.background)
}

/// A page-device rectangle (left, top, right, bottom).
pub type DevRect = (i32, i32, i32, i32);

/// Most changed rectangles kept before the damage is the whole page area.
const MAX_RECTS: usize = 96;

/// Damage since the window last showed the page, from tile changes: the
/// rectangles (page device px) of tiles that changed in frames the window
/// has not drawn, or `full` when anything besides tiles may have changed
/// (a scroll, a zoom, a frame of another kind).
#[derive(Debug, Clone, PartialEq)]
pub struct TileDamage {
    pub rects: Vec<DevRect>,
    pub full: bool,
    /// How the window last showed the page: scroll and scale.
    shown: Option<((f32, f32), f32)>,
}

impl Default for TileDamage {
    fn default() -> TileDamage {
        TileDamage { rects: Vec::new(), full: true, shown: None }
    }
}

impl TileDamage {
    /// Merge the changes of a frame (a frame dropped before the window
    /// drew it still counts).
    pub fn add(&mut self, delta: &Delta) {
        if delta.tree_changed {
            self.full = true;
        }
        for k in &delta.changed {
            let r = tile_rect(*k);
            self.rects.push((r.x as i32, r.y as i32, (r.x + r.w) as i32, (r.y + r.h) as i32));
        }
        if self.rects.len() > MAX_RECTS {
            self.full = true;
        }
        if self.full {
            self.rects.clear();
        }
    }

    /// Page-device rectangles (left, top, right, bottom) the window must draw
    /// again though no tile changed (an animated layer moved or faded).
    pub fn add_rects(&mut self, rects: Vec<DevRect>) {
        self.rects.extend(rects);
        if self.rects.len() > MAX_RECTS {
            self.full = true;
        }
        if self.full {
            self.rects.clear();
        }
    }

    /// A frame without tiles (or no frame): the damage is not known.
    pub fn unknown(&mut self) {
        self.full = true;
        self.rects.clear();
    }

    /// The window is about to show the page at `scroll` and `scale`, with
    /// the page placed by `origin` (device px of the window). The damage in
    /// window pixels as (left, top, right, bottom) rectangles, `None` for
    /// everything. Clears the damage.
    pub fn take_window(&mut self, scroll: (f32, f32), scale: f32, origin: (i32, i32)) -> Option<Vec<DevRect>> {
        let same = self.shown == Some((scroll, scale));
        self.shown = Some((scroll, scale));
        let full = std::mem::replace(&mut self.full, false);
        let rects = std::mem::take(&mut self.rects);
        if full || !same {
            return None;
        }
        // Page device px to window px: the window shows the page shifted by
        // the (rounded) scroll.
        let (sx, sy) = ((scroll.0 * scale).round() as i32, (scroll.1 * scale).round() as i32);
        Some(rects.into_iter().map(|(l, t, r, b)| (l - sx + origin.0, t - sy + origin.1, r - sx + origin.0, b - sy + origin.1)).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui::content::tiles::{LayerInfo, PatchStep, TileBuf, TileLayerKind, TileUpdate};
    use rabbithole_engine::gfx::Color;

    fn frame(tree: &Arc<LayerTree>, gens: &[(i32, i32, u64, bool)]) -> TiledFrame {
        TiledFrame::new(tree.clone(), gens.iter().map(|&(c, r, g, unchanged)| TileUpdate {
            key: TileKey { layer: 0, col: c, row: r },
            gen: g,
            data: if unchanged { TileData::Unchanged } else { TileData::Pixels(TileBuf::owned(Arc::new(vec![g as u32; 65536])).unwrap()) },
            patch: None,
        }).collect())
    }

    fn tree(scale: f32) -> Arc<LayerTree> {
        Arc::new(LayerTree { layers: vec![LayerInfo { id: 0, kind: TileLayerKind::Base, origin_dev: (0, 0), size_dev: (512, 512), offset_dev: (0, 0), opaque: true, sticky: None, props: None, backdrop: None }], scale, background: Color::WHITE })
    }

    #[test]
    fn only_new_generations_are_changes_and_gone_tiles_are_evicted() {
        let t = tree(1.0);
        let mut s = TileStore::new();
        let d = s.apply(&mut frame(&t, &[(0, 0, 1, false), (1, 0, 2, false), (0, 1, 3, false)]));
        assert_eq!((d.changed.len(), d.unchanged, d.evicted), (3, 0, 0));
        assert!(d.tree_changed);
        let d = s.apply(&mut frame(&t, &[(0, 0, 1, false), (1, 0, 5, false), (0, 1, 3, true)]));
        assert_eq!(d.changed, vec![TileKey { layer: 0, col: 1, row: 0 }]);
        assert_eq!((d.unchanged, d.bytes, d.tree_changed), (2, 65536 * 4, false));
        let d = s.apply(&mut frame(&t, &[(0, 0, 1, false), (1, 0, 5, false)]));
        assert_eq!((d.changed.len(), d.evicted), (0, 1));
        assert_eq!(s.len(), 2);
        // Another scale forgets everything.
        let d = s.apply(&mut frame(&tree(2.0), &[(0, 0, 1, false)]));
        assert_eq!(d.changed.len(), 1);
        assert!(d.tree_changed);
    }

    #[test]
    fn damage_of_dropped_frames_is_merged_and_scroll_is_full() {
        let t = tree(1.0);
        let mut s = TileStore::new();
        let mut dmg = TileDamage::default();
        dmg.add(&s.apply(&mut frame(&t, &[(0, 0, 1, false), (1, 0, 1, false)])));
        // First show: unknown, then remembered.
        assert_eq!(dmg.take_window((0.0, 0.0), 1.0, (0, 40)), None);
        // Two frames arrive before the next redraw; the window sees both changes.
        dmg.add(&s.apply(&mut frame(&t, &[(0, 0, 2, false), (1, 0, 1, false)])));
        dmg.add(&s.apply(&mut frame(&t, &[(0, 0, 2, false), (1, 0, 3, false)])));
        assert_eq!(dmg.take_window((0.0, 0.0), 1.0, (0, 40)), Some(vec![(0, 40, 256, 296), (256, 40, 512, 296)]));
        // Nothing arrived: no damage.
        assert_eq!(dmg.take_window((0.0, 0.0), 1.0, (0, 40)), Some(Vec::new()));
        // Scrolled: everything.
        dmg.add(&s.apply(&mut frame(&t, &[(0, 0, 4, false), (1, 0, 3, false)])));
        assert_eq!(dmg.take_window((0.0, 10.0), 1.0, (0, 40)), None);
        // Mapped by the rounded scroll.
        dmg.add(&s.apply(&mut frame(&t, &[(0, 0, 5, false), (1, 0, 3, false)])));
        assert_eq!(dmg.take_window((0.0, 10.0), 1.0, (0, 40)), Some(vec![(0, 30, 256, 286)]));
    }

    /// A frame whose tile (0, 0) is generation `gen`, patched over `base` in `rect` (or rastered anew).
    fn patched(tree: &Arc<LayerTree>, gen: u64, patch: Option<(u64, (u16, u16, u16, u16))>) -> TiledFrame {
        let mut f = frame(tree, &[(0, 0, gen, false), (1, 0, 1, false)]);
        f.updates[0].patch = patch.map(|(base, rect)| Arc::from([PatchStep { base, gen, rect }]));
        f
    }

    fn chain_of(f: &TiledFrame) -> Vec<(u64, u64, (u16, u16, u16, u16))> {
        f.updates[0].patch.as_ref().map_or(Vec::new(), |c| c.iter().map(|s| (s.base, s.gen, s.rect)).collect())
    }

    #[test]
    fn patches_are_chained_across_frames_the_window_skipped() {
        let t = tree(1.0);
        let mut s = TileStore::new();
        let (a, b, c) = ((0, 0, 10, 10), (20, 20, 30, 30), (5, 40, 8, 60));
        let mut f = patched(&t, 5, None);
        s.apply(&mut f);
        assert!(chain_of(&f).is_empty(), "a full raster has no history");
        // 6 = patch(5, A), 7 = patch(6, B): a texture of 5 must redraw A and B.
        let mut f = patched(&t, 6, Some((5, a)));
        s.apply(&mut f);
        assert_eq!(chain_of(&f), vec![(5, 6, a)]);
        let mut f = patched(&t, 7, Some((6, b)));
        s.apply(&mut f);
        assert_eq!(chain_of(&f), vec![(5, 6, a), (6, 7, b)]);
        assert_eq!(crate::gui::content::tiles::patch_since(f.updates[0].patch.as_ref().unwrap(), 5, 7), Some((0, 0, 30, 30)));
        assert_eq!(crate::gui::content::tiles::patch_since(f.updates[0].patch.as_ref().unwrap(), 6, 7), Some(b));
        // The same generation again keeps the history (the sender knows nothing of it).
        let mut f = patched(&t, 7, None);
        s.apply(&mut f);
        assert_eq!(chain_of(&f), vec![(5, 6, a), (6, 7, b)]);
        // A patch over a generation the store never saw restarts the history.
        let mut f = patched(&t, 10, Some((9, c)));
        s.apply(&mut f);
        assert_eq!(chain_of(&f), vec![(9, 10, c)]);
        // A full raster in between drops it.
        let mut f = patched(&t, 11, Some((10, a)));
        s.apply(&mut f);
        assert_eq!(chain_of(&f).len(), 2);
        let mut f = patched(&t, 12, None);
        s.apply(&mut f);
        assert!(chain_of(&f).is_empty());
        let mut f = patched(&t, 13, Some((12, b)));
        s.apply(&mut f);
        assert_eq!(chain_of(&f), vec![(12, 13, b)]);
        // A chain the sender could not have sent is no history; so is a patch on a colour.
        let mut f = patched(&t, 14, Some((13, (0, 0, 999, 10))));
        s.apply(&mut f);
        assert!(chain_of(&f).is_empty());
        let mut f = patched(&t, 15, Some((14, a)));
        f.updates[0].data = TileData::Solid(3);
        s.apply(&mut f);
        assert!(chain_of(&f).is_empty());
        // Forgetting the store forgets the history.
        let mut f = patched(&t, 16, Some((15, a)));
        s.apply(&mut f);
        s.forget();
        let mut f = patched(&t, 16, Some((15, a)));
        s.apply(&mut f);
        assert_eq!(chain_of(&f), vec![(15, 16, a)]);
        let mut f = patched(&t, 17, Some((16, b)));
        s.apply(&mut f);
        // Evicted tiles lose it; a tile that comes back starts over.
        s.apply(&mut frame(&t, &[(1, 0, 1, false)]));
        let mut f = patched(&t, 18, Some((17, a)));
        s.apply(&mut f);
        assert_eq!(chain_of(&f), vec![(17, 18, a)]);
    }

    #[test]
    fn a_chain_sent_whole_joins_from_the_generation_held() {
        let t = tree(1.0);
        let mut s = TileStore::new();
        s.apply(&mut patched(&t, 1, None));
        // The tile was patched twice before it was sent: 1 -> 2 -> 3.
        let mut f = patched(&t, 3, None);
        let (a, b) = ((0, 0, 10, 10), (20, 20, 30, 30));
        f.updates[0].patch = Some(Arc::from([PatchStep { base: 1, gen: 2, rect: a }, PatchStep { base: 2, gen: 3, rect: b }]));
        s.apply(&mut f);
        assert_eq!(chain_of(&f), vec![(1, 2, a), (2, 3, b)]);
    }
}
