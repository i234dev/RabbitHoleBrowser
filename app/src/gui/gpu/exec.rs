//! Executes a [`ScenePlan`] against a backend: syncs the texture cache,
//! writes the uploads, batches the quads into as few draws as the plan's
//! order allows, and counts what it did. The backend is the GL side (or a
//! recording or software one in tests); nothing here touches GL.

use super::scene::{Blend, CpuReason, IRect, PlanBackdrop, Quad, ScenePlan, Source, Xf};
use super::tile_cache::{CacheError, TileCache};

/// What a draw call reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// The texture array of the cache (tiles, layer cells, sprites, and
    /// colours: `slot` is negative).
    Array,
    /// The window texture (what the CPU painted).
    Window,
    /// What is below box `n` of the plan, blurred: the quad reads its own place.
    Backdrop(u16),
}

/// One rectangle of a batch. `Opaque` solids use `color` as `0x00RRGGBB`,
/// `Over` solids as premultiplied ARGB; textured instances show the texels
/// from `src` of slot `slot`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Instance {
    pub dest: IRect,
    pub src: (i32, i32),
    pub slot: i32,
    pub color: u32,
    /// Group opacity 0..=255 (255: none).
    pub fade: u32,
    /// Resample the cell (animated layers).
    pub xf: Option<Xf>,
}

pub struct Batch<'a> {
    pub target: Target,
    pub blend: Blend,
    pub instances: &'a [Instance],
}

/// What the compositor asks of the GL side.
pub trait SceneBackend {
    /// The texture array must have at least `n` layers (of 256 x 256).
    fn reserve_slots(&mut self, n: u32);
    /// Write `w` x `h` pixels (`stride` pixels between rows) at the top-left
    /// of `slot`.
    fn upload(&mut self, slot: u32, x: u32, y: u32, w: u32, h: u32, pixels: &[u32], stride: usize);
    /// Start a frame on a `target` sized window. `reads`: some of what is drawn will be read
    /// again ([`SceneBackend::backdrop`]); `page`: the draws up to
    /// [`SceneBackend::magnify`] go to a texture of that size instead.
    fn begin(&mut self, target: (u32, u32), reads: bool, page: bool);
    /// Blur what has been drawn below box `n`, for the batches of [`Target::Backdrop`] `n`.
    fn backdrop(&mut self, n: u16, b: &PlanBackdrop);
    /// Show the page drawn since `begin` magnified in the page area; the
    /// draws that follow go to the window.
    fn magnify(&mut self, m: &crate::gui::magnify::Magnify);
    fn draw(&mut self, batch: &Batch);
    fn end(&mut self);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathTaken {
    /// The page area was drawn from textures.
    Gpu,
    /// The CPU composed the page area (the plan only draws the window).
    Cpu(CpuReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameStats {
    pub path: PathTaken,
    pub uploads: u32,
    pub upload_bytes: usize,
    /// Of those, the uploads and bytes that wrote a changed part of a tile.
    pub part_uploads: u32,
    pub part_bytes: usize,
    pub draws: u32,
    /// Changes of the bound texture (the array and the window texture).
    pub binds: u32,
    pub instances: u32,
    pub evicted: u32,
    pub prefetch_skipped: u32,
    pub resident: u32,
}

/// Draw `plan`. `epoch` changes whenever the tab's tiles restart (see
/// [`TileCache::sync`]). `Err`: the page area does not fit the cache; draw
/// nothing, compose it on the CPU and execute [`cpu_plan`] instead.
pub fn execute(cache: &mut TileCache, plan: &ScenePlan, epoch: u64, be: &mut dyn SceneBackend) -> Result<FrameStats, CacheError> {
    let mut stats = FrameStats { path: plan.cpu.map_or(PathTaken::Gpu, PathTaken::Cpu), uploads: 0, upload_bytes: 0, part_uploads: 0, part_bytes: 0, draws: 0, binds: 0, instances: 0, evicted: 0, prefetch_skipped: 0, resident: cache.resident() as u32 };
    if plan.cpu.is_none() {
        let sync = cache.sync(&plan.needed, epoch)?;
        be.reserve_slots(cache.high_water());
        for u in &sync.uploads {
            let (px, stride) = u.pixels();
            be.upload(u.slot, u.x, u.y, u.w, u.h, px, stride);
        }
        stats.uploads = sync.uploads.len() as u32;
        stats.upload_bytes = sync.bytes();
        (stats.part_uploads, stats.part_bytes) = super::tile_cache::part_totals(&sync.uploads);
        stats.evicted = sync.evicted;
        stats.prefetch_skipped = sync.prefetch_skipped;
        stats.resident = cache.resident() as u32;
    }
    be.begin(plan.target, !plan.backdrops.is_empty(), plan.zoom.is_some());
    let mut batch: Vec<Instance> = Vec::new();
    let mut open: Option<(Target, Blend)> = None;
    let mut last_target: Option<Target> = None;
    let mut made = 0;
    let flush = |be: &mut dyn SceneBackend, open: &mut Option<(Target, Blend)>, batch: &mut Vec<Instance>, stats: &mut FrameStats, last: &mut Option<Target>| {
        if let Some((target, blend)) = open.take() {
            if !batch.is_empty() {
                be.draw(&Batch { target, blend, instances: batch });
                stats.draws += 1;
                stats.instances += batch.len() as u32;
                if *last != Some(target) {
                    stats.binds += 1;
                    *last = Some(target);
                }
            }
            batch.clear();
        }
    };
    let mut lists = vec![&plan.quads];
    lists.extend(plan.zoom.iter().map(|z| &z.quads));
    for (i, quads) in lists.into_iter().enumerate() {
        if let Some(z) = plan.zoom.as_ref().filter(|_| i == 1) {
            be.magnify(&z.magnify);
        }
        for q in quads {
            let Some((target, inst)) = instance(cache, q) else { continue };
            if open != Some((target, q.blend)) {
                flush(be, &mut open, &mut batch, &mut stats, &mut last_target);
                // (The boxes come in the order of the plan, each with all its quads together.)
                if let Target::Backdrop(n) = target {
                    if n >= made {
                        be.backdrop(n, &plan.backdrops[n as usize]);
                        made = n + 1;
                    }
                }
                open = Some((target, q.blend));
            }
            batch.push(inst);
        }
        flush(be, &mut open, &mut batch, &mut stats, &mut last_target);
    }
    be.end();
    Ok(stats)
}

fn instance(cache: &TileCache, q: &Quad) -> Option<(Target, Instance)> {
    let fade = (q.opacity.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    match q.source {
        Source::Solid(color) => Some((Target::Array, Instance { dest: q.dest, src: (0, 0), slot: -1, color, fade, xf: None })),
        Source::Window => Some((Target::Window, Instance { dest: q.dest, src: q.src, slot: -1, color: 0, fade: 255, xf: None })),
        Source::Backdrop(n) => Some((Target::Backdrop(n), Instance { dest: q.dest, src: q.src, slot: -1, color: 0, fade, xf: None })),
        Source::Tex(key) => {
            let slot = cache.slot(&key)?;
            Some((Target::Array, Instance { dest: q.dest, src: q.src, slot: slot as i32, color: 0, fade, xf: q.xf }))
        }
    }
}
