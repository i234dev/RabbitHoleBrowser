//! Which textures the GPU holds. One slot is a 256 x 256 layer of a
//! `GL_TEXTURE_2D_ARRAY` (the backend owns the array; the cache only hands out
//! slot numbers), so every tile, layer-band cell and sprite of a frame is one
//! bind. Tiles are told apart by `(generation, memory)` compared when the
//! window draws: frames replaced before they were shown, a tab switch or a
//! context loss need no special case. Solid tiles never get a slot.
//!
//! The budget is a slot count (48 MiB = 192 slots by default). Only what the
//! page area shows has to be resident; tiles near it are uploaded ahead while
//! a small per-frame allowance lasts. Slots are evicted least recently used,
//! never one the frame being drawn uses.

use super::scene::{Needed, TabId, TexKey};
use super::sprites;
use crate::gui::content::tiles::{patch_since, PatchStep};
use crate::gui::content::TileBuf;
use rabbithole_engine::layout::paint::PageLayer;
use std::collections::HashMap;
use std::sync::{Arc, Weak};

/// Bytes of one slot.
pub const SLOT_BYTES: usize = 256 * 256 * 4;

#[derive(Debug, Clone, Copy)]
pub struct CacheConfig {
    pub capacity_slots: usize,
    /// Tiles outside the page area uploaded ahead per frame.
    pub prefetch_per_frame: usize,
}

impl CacheConfig {
    pub const DEFAULT_MIB: usize = 48;

    pub fn with_mib(mib: usize) -> CacheConfig {
        CacheConfig { capacity_slots: (mib << 20) / SLOT_BYTES, prefetch_per_frame: 8 }
    }

    /// Android allocates every slice up front. Start with room for a
    /// phone viewport and its prefetch ring (96 tiles, 24 MiB). Larger
    /// scenes grow the array by steps of 8 MiB (doubled at once, a scene of
    /// a few tiles more held 24 MiB it never filled). It never shrinks while
    /// tiles are shown: a new size sends every tile up again.
    pub fn for_scene(mut self, pinned: usize, current: usize) -> Self {
        const PHONE_SLOTS: usize = 96;
        const STEP: usize = 32;
        let need = pinned.saturating_add(self.prefetch_per_frame).saturating_sub(PHONE_SLOTS).div_ceil(STEP).saturating_mul(STEP).saturating_add(PHONE_SLOTS);
        self.capacity_slots = self.capacity_slots.min(need.max(current));
        self
    }

    /// `"48"`: a budget in MiB (a property or an environment variable);
    /// anything else is the default.
    pub fn parse(text: Option<&str>) -> CacheConfig {
        let mib = text.and_then(|t| t.trim().parse::<usize>().ok()).filter(|m| (1..=1024).contains(m));
        CacheConfig::with_mib(mib.unwrap_or(Self::DEFAULT_MIB))
    }
}

impl Default for CacheConfig {
    fn default() -> Self {
        CacheConfig::with_mib(Self::DEFAULT_MIB)
    }
}

/// Where the pixels of an upload are.
#[derive(Clone)]
pub enum UploadSrc {
    Tile(TileBuf),
    /// The `w` x `h` cell of a layer band at (`x`, `y`).
    Piece { layer: Arc<PageLayer>, band: u32, x: u32, y: u32 },
    Owned(Arc<Vec<u32>>),
}

/// Write `w` x `h` pixels at (`x`, `y`) of `slot` (the top-left corner unless
/// only a changed part of a tile goes up; the source is the whole tile then).
#[derive(Clone)]
pub struct Upload {
    pub slot: u32,
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    pub src: UploadSrc,
}

impl Upload {
    /// Only a part of the texture.
    pub fn is_part(&self) -> bool {
        self.x != 0 || self.y != 0 || (matches!(self.src, UploadSrc::Tile(_)) && (self.w, self.h) != (256, 256))
    }

    /// The pixels from the first one of the rectangle on, and the distance
    /// between rows in pixels.
    pub fn pixels(&self) -> (&[u32], usize) {
        match &self.src {
            UploadSrc::Tile(b) => (b.as_slice().get(self.y as usize * 256 + self.x as usize..).unwrap_or(&[]), 256),
            UploadSrc::Owned(v) => (&v[..], self.w as usize),
            UploadSrc::Piece { layer, band, x, y } => match layer.band_list().get(*band as usize) {
                Some((_, b)) => {
                    let (width, px) = b.parts();
                    (px.get(*y as usize * width + *x as usize..).unwrap_or(&[]), width)
                }
                None => (&[], 1),
            },
        }
    }

    pub fn bytes(&self) -> usize {
        self.w as usize * self.h as usize * 4
    }
}

/// How many of `uploads` are parts of a texture, and their bytes.
pub fn part_totals(uploads: &[Upload]) -> (u32, usize) {
    uploads.iter().filter(|u| u.is_part()).fold((0, 0), |(n, b), u| (n + 1, b + u.bytes()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Version {
    Tile { gen: u64, ptr: usize },
    Fixed,
}

struct Entry {
    slot: u32,
    version: Version,
    last_used: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum CacheError {
    /// The frame's visible textures do not fit next to each other.
    Full { needed: usize, available: usize },
}

#[derive(Default)]
pub struct SyncResult {
    pub uploads: Vec<Upload>,
    pub evicted: u32,
    /// Tiles near the page area not uploaded this time (allowance spent or
    /// no free slot).
    pub prefetch_skipped: u32,
}

impl SyncResult {
    pub fn bytes(&self) -> usize {
        self.uploads.iter().map(Upload::bytes).sum()
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct CacheStats {
    pub uploads: u64,
    pub upload_bytes: u64,
    /// Of those, the uploads (and bytes) of a changed part of a tile.
    pub part_uploads: u64,
    pub part_bytes: u64,
    pub evictions: u64,
    pub full: u64,
}

pub struct TileCache {
    cfg: CacheConfig,
    entries: HashMap<TexKey, Entry>,
    free: Vec<u32>,
    next_slot: u32,
    frame_no: u64,
    layers: HashMap<usize, Weak<PageLayer>>,
    epochs: HashMap<TabId, u64>,
    pub stats: CacheStats,
}

/// One texture a frame wants.
struct Want {
    key: TexKey,
    version: Version,
    visible: bool,
    size: (u32, u32),
    src: UploadSrc,
    /// Index into `Needed::inks` for an animated cell.
    ink: usize,
    /// For a tile: the patches that led to this generation.
    patch: Option<Arc<[PatchStep]>>,
}

impl TileCache {
    pub fn new(cfg: CacheConfig) -> TileCache {
        TileCache { cfg, entries: HashMap::new(), free: Vec::new(), next_slot: 0, frame_no: 0, layers: HashMap::new(), epochs: HashMap::new(), stats: CacheStats::default() }
    }

    pub fn config(&self) -> CacheConfig {
        self.cfg
    }

    /// The slot holding `key`.
    pub fn slot(&self, key: &TexKey) -> Option<u32> {
        self.entries.get(key).map(|e| e.slot)
    }

    /// Slots in use (resident textures).
    pub fn resident(&self) -> usize {
        self.entries.len()
    }

    /// One past the highest slot number handed out: the backend's array must
    /// have this many layers.
    pub fn high_water(&self) -> u32 {
        self.next_slot
    }

    /// Forget every texture of a tab (its tiles were dropped).
    pub fn invalidate_tab(&mut self, tab: TabId) {
        let gone: Vec<TexKey> = self.entries.keys().filter(|k| matches!(k, TexKey::Tile { tab: t, .. } if *t == tab)).copied().collect();
        for k in gone {
            if let Some(e) = self.entries.remove(&k) {
                self.free.push(e.slot);
            }
        }
        self.epochs.remove(&tab);
    }

    /// Forget everything (the GL context was lost or recreated).
    pub fn invalidate_all(&mut self) {
        self.entries.clear();
        self.free.clear();
        self.next_slot = 0;
        self.layers.clear();
        self.epochs.clear();
    }

    /// Drop the textures of layers nobody holds any more.
    fn sweep_layers(&mut self) {
        let dead: Vec<usize> = self.layers.iter().filter(|(_, w)| w.strong_count() == 0).map(|(a, _)| *a).collect();
        if dead.is_empty() {
            return;
        }
        let gone: Vec<TexKey> = self.entries.keys().filter(|k| matches!(k, TexKey::Piece { layer, .. } if dead.contains(layer))).copied().collect();
        for k in gone {
            if let Some(e) = self.entries.remove(&k) {
                self.free.push(e.slot);
            }
        }
        for a in dead {
            self.layers.remove(&a);
        }
    }

    /// Make everything `needed` resident. `epoch` changes when the tab's
    /// tiles restarted from scratch (their generations mean nothing against
    /// the old ones). Returns the uploads to perform, with the slots of
    /// [`TileCache::slot`] valid once they are done. On `Err` nothing was
    /// changed that a later call depends on.
    pub fn sync(&mut self, needed: &Needed, epoch: u64) -> Result<SyncResult, CacheError> {
        self.frame_no += 1;
        let now = self.frame_no;
        self.sweep_layers();
        if self.epochs.get(&needed.tab).is_some_and(|e| *e != epoch) {
            self.invalidate_tab(needed.tab);
        }
        self.epochs.insert(needed.tab, epoch);
        let mut wants: Vec<Want> = Vec::with_capacity(needed.tiles.len() + needed.pieces.len() + needed.sprites.len());
        for t in &needed.tiles {
            let ptr = t.buf.as_slice().as_ptr() as usize;
            wants.push(Want { key: TexKey::Tile { tab: needed.tab, key: t.key }, version: Version::Tile { gen: t.gen, ptr }, visible: t.visible, size: (256, 256), src: UploadSrc::Tile(t.buf.clone()), ink: usize::MAX, patch: t.patch.clone() });
        }
        for p in &needed.pieces {
            let Some(layer) = needed.layers.get(p.layer) else { continue };
            let addr = Arc::as_ptr(layer) as usize;
            let key = TexKey::Piece { layer: addr, band: p.band, col: p.col, row: p.row };
            let src = UploadSrc::Piece { layer: layer.clone(), band: p.band, x: p.col as u32 * 256, y: p.row as u32 * 256 };
            wants.push(Want { key, version: Version::Fixed, visible: true, size: (p.w as u32, p.h as u32), src, ink: usize::MAX, patch: None });
        }
        for s in &needed.sprites {
            let key = TexKey::Sprite(s.key);
            let (w, h) = s.key.size();
            // Rendered only when it must be uploaded (below).
            wants.push(Want { key, version: Version::Fixed, visible: true, size: (w, h), src: UploadSrc::Owned(Arc::new(Vec::new())), ink: usize::MAX, patch: None });
        }
        for c in &needed.cells {
            wants.push(Want { key: c.key, version: Version::Fixed, visible: true, size: (256, 256), src: UploadSrc::Owned(Arc::new(Vec::new())), ink: c.ink, patch: None });
        }
        // What is already there is in use this frame (pinned against eviction).
        let mut stale: Vec<usize> = Vec::new();
        let mut missing: Vec<usize> = Vec::new();
        for (i, w) in wants.iter().enumerate() {
            match self.entries.get_mut(&w.key) {
                Some(e) => {
                    e.last_used = now;
                    if e.version != w.version {
                        stale.push(i);
                    }
                }
                None => missing.push(i),
            }
        }
        let visible_missing = missing.iter().filter(|&&i| wants[i].visible).count();
        let room = |c: &TileCache| c.free.len() + c.cfg.capacity_slots.saturating_sub(c.next_slot as usize) + c.entries.values().filter(|e| e.last_used < now).count();
        let mut available = room(self);
        if visible_missing > available {
            // The tiles around the page area make room for the ones in it.
            for w in wants.iter().filter(|w| !w.visible) {
                if let Some(e) = self.entries.get_mut(&w.key) { e.last_used = now - 1; }
            }
            stale.retain(|&i| wants[i].visible);
            available = room(self);
        }
        if visible_missing > available {
            self.stats.full += 1;
            // The pins are harmless, nothing else was touched.
            return Err(CacheError::Full { needed: visible_missing, available });
        }
        let mut allowance = self.cfg.prefetch_per_frame;
        let mut result = SyncResult::default();
        // Visible first, then the ones ahead.
        missing.sort_by_key(|&i| !wants[i].visible);
        let mut victims: Option<Vec<(u64, TexKey)>> = None;
        let mut jobs: Vec<(usize, u32, Option<(u32, u32, u32, u32)>)> = Vec::new();
        for &i in &stale {
            let e = &self.entries[&wants[i].key];
            // The slot holds the generation the patches start from: only the
            // changed part goes up. (The memory may differ: the generation is
            // what says the texture holds the tile as it was then.)
            let part = match (e.version, wants[i].version, &wants[i].patch) {
                (Version::Tile { gen: held, .. }, Version::Tile { gen, .. }, Some(chain)) => patch_since(chain, held, gen).map(|r| (r.0 as u32, r.1 as u32, (r.2 - r.0) as u32, (r.3 - r.1) as u32)),
                _ => None,
            };
            jobs.push((i, e.slot, part));
        }
        for &i in &missing {
            if !wants[i].visible {
                if allowance == 0 {
                    result.prefetch_skipped += 1;
                    continue;
                }
                allowance -= 1;
            }
            let slot = match self.take_slot(now, &mut victims) {
                Some((slot, evicted)) => {
                    result.evicted += evicted as u32;
                    slot
                }
                None => {
                    // Only a prefetch can get here (visible ones were counted).
                    result.prefetch_skipped += 1;
                    continue;
                }
            };
            jobs.push((i, slot, None));
        }
        jobs.sort_by_key(|&(i, _, _)| !wants[i].visible);
        for (i, slot, part) in jobs {
            let w = &mut wants[i];
            let src = match w.key {
                TexKey::Sprite(k) => UploadSrc::Owned(Arc::new(sprites::render(k))),
                TexKey::Ink { col, row, .. } => match needed.inks.get(w.ink) {
                    Some(ink) => UploadSrc::Owned(Arc::new(ink.cell_pixels(col as i32, row as i32))),
                    None => continue,
                },
                _ => w.src.clone(),
            };
            if let TexKey::Piece { layer, .. } = w.key {
                if let UploadSrc::Piece { layer: l, .. } = &src {
                    self.layers.entry(layer).or_insert_with(|| Arc::downgrade(l));
                }
            }
            self.entries.insert(w.key, Entry { slot, version: w.version, last_used: now });
            let (x, y, uw, uh) = part.unwrap_or((0, 0, w.size.0, w.size.1));
            result.uploads.push(Upload { slot, x, y, w: uw, h: uh, src });
        }
        let (parts, part_bytes) = part_totals(&result.uploads);
        self.stats.part_uploads += parts as u64;
        self.stats.part_bytes += part_bytes as u64;
        self.stats.uploads += result.uploads.len() as u64;
        self.stats.upload_bytes += result.bytes() as u64;
        self.stats.evictions += result.evicted as u64;
        Ok(result)
    }

    /// A slot for a new texture: a free one, a never used one, or the least
    /// recently used texture the frame being drawn does not use.
    fn take_slot(&mut self, now: u64, victims: &mut Option<Vec<(u64, TexKey)>>) -> Option<(u32, bool)> {
        if let Some(s) = self.free.pop() {
            return Some((s, false));
        }
        if (self.next_slot as usize) < self.cfg.capacity_slots {
            self.next_slot += 1;
            return Some((self.next_slot - 1, false));
        }
        let list = victims.get_or_insert_with(|| {
            let mut v: Vec<(u64, TexKey)> = self.entries.iter().filter(|(_, e)| e.last_used < now).map(|(k, e)| (e.last_used, *k)).collect();
            // Oldest last: popped first.
            v.sort_by(|a, b| b.0.cmp(&a.0));
            v
        });
        while let Some((_, key)) = list.pop() {
            if let Some(e) = self.entries.remove(&key) {
                return Some((e.slot, true));
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_array_grows_before_the_prefetch_ring_runs_out_of_slots() {
        let cfg = CacheConfig::default();
        assert_eq!(cfg.for_scene(45, 0).capacity_slots, 96);
        assert_eq!(cfg.for_scene(88, 96).capacity_slots, 96);
        assert_eq!(cfg.for_scene(89, 96).capacity_slots, 128);
        assert_eq!(cfg.for_scene(120, 128).capacity_slots, 128);
        assert_eq!(cfg.for_scene(121, 128).capacity_slots, 160);
        assert_eq!(cfg.for_scene(45, 128).capacity_slots, 128, "not smaller while tiles are shown");
        assert_eq!(cfg.for_scene(400, 96).capacity_slots, 192);
        assert_eq!(cfg.for_scene(45, 1).capacity_slots, 96, "after its storage was let go");
        assert_eq!(cfg.for_scene(45, 192).capacity_slots, 192);
        assert_eq!(CacheConfig::with_mib(12).for_scene(45, 0).capacity_slots, 48);
    }

    #[test]
    fn budget_parsing() {
        assert_eq!(CacheConfig::parse(None).capacity_slots, 192);
        assert_eq!(CacheConfig::parse(Some("16")).capacity_slots, 64);
        assert_eq!(CacheConfig::parse(Some("0")).capacity_slots, 192);
        assert_eq!(CacheConfig::parse(Some("junk")).capacity_slots, 192);
    }
}
