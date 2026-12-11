//! Pure planning helpers of the GPU compositor: tile layout, dirty rows
//! and rectangle arithmetic. Nothing here touches the GPU.

use rabbithole_engine::gfx::Rect;

/// Edge of the tiles the page canvas is cut into (device px).
pub const TILE: u32 = 512;

/// Integer rectangle (device px).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl IRect {
    pub fn new(x: i32, y: i32, w: i32, h: i32) -> IRect {
        IRect { x, y, w, h }
    }

    pub fn right(&self) -> i32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }

    pub fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }

    pub fn intersect(&self, o: &IRect) -> IRect {
        let x = self.x.max(o.x);
        let y = self.y.max(o.y);
        let r = self.right().min(o.right());
        let b = self.bottom().min(o.bottom());
        IRect { x, y, w: (r - x).max(0), h: (b - y).max(0) }
    }

    /// The pixels `blit_clipped` and `Canvas` clips touch for `r`: floor
    /// of the origin, ceiling of the far edge.
    pub fn covering(r: Rect) -> IRect {
        let x = r.x.floor() as i32;
        let y = r.y.floor() as i32;
        IRect { x, y, w: r.right().ceil() as i32 - x, h: r.bottom().ceil() as i32 - y }
    }
}

/// A tile of a larger pixel grid: its origin and size in that grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TileSpec {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// Cut a `width` x `height` grid into tiles of at most `tile` x `tile`
/// (row-major, clipped at the right and bottom edges).
pub fn plan_tiles(width: u32, height: u32, tile: u32) -> Vec<TileSpec> {
    let tile = tile.max(1);
    let mut out = Vec::new();
    let mut y = 0;
    while y < height {
        let h = tile.min(height - y);
        let mut x = 0;
        while x < width {
            out.push(TileSpec { x, y, w: tile.min(width - x), h });
            x += tile;
        }
        y += tile;
    }
    out
}

/// Runs of rows (`first row`, `row count`) that differ between `prev` and
/// `cur` (both `width` wide). Runs separated by fewer than `merge` equal
/// rows are joined: one larger upload is cheaper than two calls.
pub fn dirty_runs(prev: &[u32], cur: &[u32], width: usize, merge: usize) -> Vec<(usize, usize)> {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    if width == 0 {
        return runs;
    }
    for (y, (a, b)) in prev.chunks_exact(width).zip(cur.chunks_exact(width)).enumerate() {
        if a == b {
            continue;
        }
        match runs.last_mut() {
            Some((first, n)) if y < *first + *n + merge => *n = y + 1 - *first,
            _ => runs.push((y, 1)),
        }
    }
    runs
}

/// Like [`dirty_runs`] for the columns `x..x + w` and rows `y0..y0 + h` of
/// two images `stride` pixels wide. Runs are (first row relative to `y0`,
/// row count).
#[allow(clippy::too_many_arguments)]
pub fn dirty_runs_in(prev: &[u32], cur: &[u32], stride: usize, x: usize, w: usize, y0: usize, h: usize, merge: usize) -> Vec<(usize, usize)> {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for row in 0..h {
        let from = (y0 + row) * stride + x;
        if prev[from..from + w] == cur[from..from + w] {
            continue;
        }
        match runs.last_mut() {
            Some((first, n)) if row < *first + *n + merge => *n = row + 1 - *first,
            _ => runs.push((row, 1)),
        }
    }
    runs
}

/// Largest edge of the square slices a canvas is cut into for the
/// texture-array strategy: starts at `tile` and doubles until the slices
/// fit `max_layers` layers (and never exceeds `max_edge`).
pub fn array_edge(width: u32, height: u32, tile: u32, max_layers: u32, max_edge: u32) -> u32 {
    let mut edge = tile.clamp(1, max_edge.max(1));
    while edge < max_edge && plan_tiles(width, height, edge).len() as u32 > max_layers {
        edge = (edge * 2).min(max_edge);
    }
    edge
}

/// How the page canvas reaches the GPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextureStrategy {
    /// 512 x 512 textures, one bind and draw per visible tile.
    Tiles,
    /// One texture per canvas (split only above `GL_MAX_TEXTURE_SIZE`),
    /// updated by row runs.
    Big,
    /// One `GL_TEXTURE_2D_ARRAY`, one layer per tile, updated by row runs.
    Array,
}

/// How pixels are handed to the driver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UploadMode {
    /// `glTexSubImage2D` straight from client memory.
    Direct,
    /// Through a pixel unpack buffer that is orphaned at every upload.
    Pbo,
}

/// Runtime choices of the compositor (`RH_GPU_TEXTURES`, `RH_GPU_ATLAS`,
/// `RH_GPU_UPLOAD`; on Android the `debug.rabbithole.gpu_*` properties).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpuConfig {
    pub textures: TextureStrategy,
    /// Pack small layer bands into shared atlas textures.
    pub atlas: bool,
    pub upload: UploadMode,
}

impl GpuConfig {
    /// Defaults, see "Texture strategies" in `docs/gpu-compositing.md`.
    pub const DEFAULT: GpuConfig = GpuConfig { textures: TextureStrategy::Tiles, atlas: false, upload: UploadMode::Direct };

    /// Environment value first, then the property; unknown values keep
    /// the default.
    pub fn parse(textures: [Option<&str>; 2], atlas: [Option<&str>; 2], upload: [Option<&str>; 2]) -> GpuConfig {
        let pick = |v: [Option<&str>; 2]| v.into_iter().flatten().map(str::trim).find(|s| !s.is_empty()).map(str::to_ascii_lowercase);
        let mut c = GpuConfig::DEFAULT;
        match pick(textures).as_deref() {
            Some("tiles") => c.textures = TextureStrategy::Tiles,
            Some("big") => c.textures = TextureStrategy::Big,
            Some("array") => c.textures = TextureStrategy::Array,
            _ => {}
        }
        match pick(atlas).as_deref() {
            Some("1") => c.atlas = true,
            Some("0") => c.atlas = false,
            _ => {}
        }
        match pick(upload).as_deref() {
            Some("direct") => c.upload = UploadMode::Direct,
            Some("pbo") => c.upload = UploadMode::Pbo,
            _ => {}
        }
        c
    }

    pub fn label(&self) -> String {
        let t = match self.textures {
            TextureStrategy::Tiles => "tiles",
            TextureStrategy::Big => "big",
            TextureStrategy::Array => "array",
        };
        let u = match self.upload {
            UploadMode::Direct => "direct",
            UploadMode::Pbo => "pbo",
        };
        format!("textures={t} atlas={} upload={u}", self.atlas as u8)
    }
}

/// Edge of the shared atlas textures (device px, before the texture limit).
pub const ATLAS_EDGE: u32 = 2048;
/// A layer band goes into the atlas when it is at most this tall and has
/// at most this many pixels; bigger ones keep their own texture.
pub const ATLAS_MAX_BAND_H: u32 = 512;
pub const ATLAS_MAX_BAND_PIXELS: u32 = 1 << 20;

/// Does a `w` x `h` band belong in an atlas of edge `edge`?
pub fn atlas_candidate(w: u32, h: u32, edge: u32) -> bool {
    w > 0 && h > 0 && w <= edge && h <= ATLAS_MAX_BAND_H.min(edge) && w as u64 * h as u64 <= ATLAS_MAX_BAND_PIXELS as u64
}

#[derive(Debug, Clone)]
struct Shelf {
    y: u32,
    h: u32,
    /// Everything right of `cursor` is free.
    cursor: u32,
    live: u32,
    /// Freed gaps left of `cursor` (x, width).
    gaps: Vec<(u32, u32)>,
}

/// Shelf packer with deallocation, for the layer atlas. Rectangles are
/// placed on horizontal shelves; a freed rectangle's gap is reused by
/// later rectangles of the same shelf, and an empty shelf at the top is
/// given back.
#[derive(Debug, Clone)]
pub struct AtlasPacker {
    size: (u32, u32),
    shelves: Vec<Shelf>,
}

impl AtlasPacker {
    pub fn new(width: u32, height: u32) -> AtlasPacker {
        AtlasPacker { size: (width, height), shelves: Vec::new() }
    }

    /// Place a `w` x `h` rectangle; its top-left corner, or `None`.
    pub fn alloc(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        if w == 0 || h == 0 || w > self.size.0 || h > self.size.1 {
            return None;
        }
        // Best fit among the shelves tall enough (and not wastefully so).
        let mut best: Option<(usize, u32, Option<usize>)> = None; // shelf, x, gap index
        for (i, s) in self.shelves.iter().enumerate() {
            if s.h < h || s.h > h * 2 {
                continue;
            }
            let found = match s.gaps.iter().position(|g| g.1 >= w) {
                Some(g) => Some((s.gaps[g].0, Some(g))),
                None if self.size.0 - s.cursor >= w => Some((s.cursor, None)),
                None => None,
            };
            if let Some((x, g)) = found {
                if best.is_none_or(|(b, _, _)| s.h < self.shelves[b].h) {
                    best = Some((i, x, g));
                }
            }
        }
        if let Some((i, x, g)) = best {
            let s = &mut self.shelves[i];
            match g {
                Some(g) => {
                    let (gx, gw) = s.gaps[g];
                    if gw == w {
                        s.gaps.remove(g);
                    } else {
                        s.gaps[g] = (gx + w, gw - w);
                    }
                }
                None => s.cursor += w,
            }
            s.live += 1;
            return Some((x, s.y));
        }
        let y = self.shelves.last().map_or(0, |s| s.y + s.h);
        if y + h > self.size.1 {
            return None;
        }
        self.shelves.push(Shelf { y, h, cursor: w, live: 1, gaps: Vec::new() });
        Some((0, y))
    }

    /// Give back a rectangle returned by [`alloc`](Self::alloc).
    pub fn free(&mut self, x: u32, y: u32, w: u32) {
        let Some(s) = self.shelves.iter_mut().find(|s| s.y == y) else { return };
        s.live = s.live.saturating_sub(1);
        if s.live == 0 {
            s.cursor = 0;
            s.gaps.clear();
        } else {
            s.gaps.push((x, w));
            s.gaps.sort_unstable();
            // Merge neighbours, then fold a trailing gap into the free tail.
            let mut merged: Vec<(u32, u32)> = Vec::new();
            for g in s.gaps.drain(..) {
                match merged.last_mut() {
                    Some(l) if l.0 + l.1 == g.0 => l.1 += g.1,
                    _ => merged.push(g),
                }
            }
            if merged.last().is_some_and(|l| l.0 + l.1 == s.cursor) {
                s.cursor = merged.pop().expect("checked").0;
            }
            s.gaps = merged;
        }
        while self.shelves.last().is_some_and(|s| s.live == 0) {
            self.shelves.pop();
        }
    }

    /// Nothing is placed.
    pub fn is_empty(&self) -> bool {
        self.shelves.is_empty()
    }
}

/// Mean and 95th percentile (nearest rank) of `values`; (0, 0) when empty.
pub fn mean_p95(values: &[f32]) -> (f32, f32) {
    if values.is_empty() {
        return (0.0, 0.0);
    }
    let mut v = values.to_vec();
    v.sort_by(|a, b| a.total_cmp(b));
    let rank = ((v.len() as f32 * 0.95).ceil() as usize).clamp(1, v.len());
    (v.iter().sum::<f32>() / v.len() as f32, v[rank - 1])
}

/// Corners (top-left, top-right, bottom-left, bottom-right) of the layer
/// rectangle `local` after the layer's affine `m` (`[a, b, c, d, e, f]`,
/// `x' = a x + c y + e`, `y' = b x + d y + f`, applied to the layer's own
/// pixel coordinates) and its placement `at` (device px).
pub fn layer_corners(at: (f32, f32), local: Rect, m: [f32; 6]) -> [[f32; 2]; 4] {
    let map = |x: f32, y: f32| [at.0 + m[0] * x + m[2] * y + m[4], at.1 + m[1] * x + m[3] * y + m[5]];
    [map(local.x, local.y), map(local.right(), local.y), map(local.x, local.bottom()), map(local.right(), local.bottom())]
}

/// Bounding box of quad corners.
pub fn bounds_of(c: &[[f32; 2]; 4]) -> Rect {
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for p in c {
        x0 = x0.min(p[0]);
        y0 = y0.min(p[1]);
        x1 = x1.max(p[0]);
        y1 = y1.max(p[1]);
    }
    Rect::new(x0, y0, x1 - x0, y1 - y0)
}

/// Is the affine the identity (or only a whole-pixel translation)?
pub fn is_pixel_exact(m: &[f32; 6]) -> bool {
    m[0] == 1.0 && m[1] == 0.0 && m[2] == 0.0 && m[3] == 1.0 && m[4].fract() == 0.0 && m[5].fract() == 0.0
}

/// Is the GPU compositor requested? `RH_GPU_COMPOSITE=1` (read once by the
/// caller), and on Android the `debug.rabbithole.gpu_composite` property.
pub fn flag_enabled(env: Option<&str>, property: Option<&str>) -> bool {
    let on = |v: Option<&str>| v.map(str::trim) == Some("1");
    on(env) || on(property)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiles_cover_the_grid_exactly() {
        let tiles = plan_tiles(1200, 1500, 512);
        assert_eq!(tiles.len(), 3 * 3);
        assert_eq!(tiles[0], TileSpec { x: 0, y: 0, w: 512, h: 512 });
        assert_eq!(tiles[2], TileSpec { x: 1024, y: 0, w: 176, h: 512 });
        assert_eq!(tiles[8], TileSpec { x: 1024, y: 1024, w: 176, h: 476 });
        let area: u64 = tiles.iter().map(|t| t.w as u64 * t.h as u64).sum();
        assert_eq!(area, 1200 * 1500);
        assert!(plan_tiles(0, 10, 512).is_empty());
        assert_eq!(plan_tiles(512, 512, 512).len(), 1);
        assert_eq!(plan_tiles(513, 1, 512).len(), 2);
    }

    #[test]
    fn dirty_rows_merge_close_runs() {
        let prev = vec![0u32; 4 * 10];
        let mut cur = prev.clone();
        cur[4 * 1] = 1; // row 1
        cur[4 * 3 + 2] = 1; // row 3
        cur[4 * 8] = 1; // row 8
        assert_eq!(dirty_runs(&prev, &cur, 4, 0), vec![(1, 1), (3, 1), (8, 1)]);
        assert_eq!(dirty_runs(&prev, &cur, 4, 2), vec![(1, 3), (8, 1)]);
        assert_eq!(dirty_runs(&prev, &prev, 4, 2), Vec::<(usize, usize)>::new());
        assert_eq!(dirty_runs(&prev, &cur, 0, 2), Vec::<(usize, usize)>::new());
    }

    #[test]
    fn corners_apply_the_layer_matrix_after_the_placement() {
        let local = Rect::new(2.0, 3.0, 10.0, 4.0);
        let id = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
        let c = layer_corners((100.0, 50.0), local, id);
        assert_eq!(c[0], [102.0, 53.0]);
        assert_eq!(c[3], [112.0, 57.0]);
        // A translation of the matrix moves everything.
        let c = layer_corners((100.0, 50.0), local, [1.0, 0.0, 0.0, 1.0, 5.0, -1.0]);
        assert_eq!(c[0], [107.0, 52.0]);
        // 2x scale about the layer origin.
        let c = layer_corners((0.0, 0.0), local, [2.0, 0.0, 0.0, 2.0, 0.0, 0.0]);
        assert_eq!(bounds_of(&c), Rect::new(4.0, 6.0, 20.0, 8.0));
        assert!(is_pixel_exact(&id));
        assert!(!is_pixel_exact(&[1.0, 0.0, 0.0, 1.0, 0.5, 0.0]));
    }

    #[test]
    fn covering_matches_the_software_clip() {
        let r = IRect::covering(Rect::new(0.0, 80.5, 1200.0, 679.0));
        assert_eq!(r, IRect::new(0, 80, 1200, 680));
        assert_eq!(IRect::new(0, 0, 10, 10).intersect(&IRect::new(5, 5, 10, 10)), IRect::new(5, 5, 5, 5));
        assert!(IRect::new(0, 0, 10, 10).intersect(&IRect::new(20, 0, 5, 5)).is_empty());
    }

    #[test]
    fn dirty_runs_in_looks_at_the_columns_and_rows_asked_for() {
        let prev = vec![0u32; 8 * 10];
        let mut cur = prev.clone();
        cur[8 * 2 + 1] = 1; // row 2, column 1 (outside columns 3..7)
        cur[8 * 4 + 5] = 1; // row 4
        cur[8 * 9 + 3] = 1; // row 9 (outside rows 2..8)
        assert_eq!(dirty_runs_in(&prev, &cur, 8, 3, 4, 2, 6, 0), vec![(2, 1)]);
        assert_eq!(dirty_runs_in(&prev, &cur, 8, 0, 8, 2, 6, 0), vec![(0, 1), (2, 1)]);
        assert_eq!(dirty_runs_in(&prev, &cur, 8, 0, 8, 2, 6, 2), vec![(0, 3)]);
        assert!(dirty_runs_in(&prev, &prev, 8, 0, 8, 0, 10, 2).is_empty());
    }

    #[test]
    fn array_edge_grows_until_the_layers_fit() {
        assert_eq!(array_edge(1080, 3400, 512, 256, 8192), 512); // 3 x 7 layers
        assert_eq!(array_edge(1080, 3400, 512, 8, 8192), 1024); // 2 x 4 = 8
        assert_eq!(array_edge(1080, 3400, 512, 1, 4096), 4096);
        assert_eq!(array_edge(10, 10, 512, 1, 256), 256, "never above the texture limit");
    }

    #[test]
    fn mean_and_p95() {
        assert_eq!(mean_p95(&[]), (0.0, 0.0));
        assert_eq!(mean_p95(&[4.0]), (4.0, 4.0));
        let v: Vec<f32> = (1..=100).map(|i| i as f32).collect();
        let (m, p) = mean_p95(&v);
        assert_eq!((m, p), (50.5, 95.0));
        assert_eq!(mean_p95(&[9.0, 1.0, 5.0]), (5.0, 9.0));
    }

    #[test]
    fn config_parsing() {
        let d = GpuConfig::DEFAULT;
        assert_eq!(GpuConfig::parse([None; 2], [None; 2], [None; 2]), d);
        let c = GpuConfig::parse([Some("Big"), Some("array")], [Some(""), Some("1")], [None, Some("pbo")]);
        assert_eq!((c.textures, c.atlas, c.upload), (TextureStrategy::Big, true, UploadMode::Pbo));
        let c = GpuConfig::parse([None, Some("array")], [Some("0"), Some("1")], [Some("nonsense"), None]);
        assert_eq!((c.textures, c.atlas, c.upload), (TextureStrategy::Array, false, UploadMode::Direct));
        assert_eq!(GpuConfig::parse([Some("weird"), None], [None; 2], [None; 2]).textures, d.textures);
        assert!(c.label().contains("textures=array"));
    }

    fn overlap(a: (u32, u32, u32, u32), b: (u32, u32, u32, u32)) -> bool {
        a.0 < b.0 + b.2 && b.0 < a.0 + a.2 && a.1 < b.1 + b.3 && b.1 < a.1 + a.3
    }

    #[test]
    fn atlas_packs_without_overlap_and_reuses_freed_space() {
        let mut p = AtlasPacker::new(100, 100);
        let sizes = [(60, 20), (40, 20), (100, 10), (30, 30), (30, 30), (30, 30), (10, 30)];
        let mut placed = Vec::new();
        for (w, h) in sizes {
            let (x, y) = p.alloc(w, h).expect("fits");
            assert!(x + w <= 100 && y + h <= 100);
            let r = (x, y, w, h);
            assert!(placed.iter().all(|o| !overlap(*o, r)), "{r:?} overlaps {placed:?}");
            placed.push(r);
        }
        // Too big, or no room left.
        assert!(p.alloc(101, 5).is_none());
        assert!(p.alloc(100, 100).is_none());
        // Free a rectangle: the same shape fits where it was.
        let (x, y, w, h) = placed[1];
        p.free(x, y, w);
        let again = p.alloc(w, h).expect("freed space");
        assert_eq!(again, (x, y));
        // Free everything: the atlas is empty and a full-size rectangle fits.
        for r in &placed {
            p.free(r.0, r.1, r.2);
        }
        assert!(p.is_empty());
        assert_eq!(p.alloc(100, 100), Some((0, 0)));
    }

    #[test]
    fn atlas_gaps_merge_and_fold_into_the_tail() {
        let mut p = AtlasPacker::new(100, 50);
        let a = p.alloc(30, 10).unwrap();
        let b = p.alloc(30, 10).unwrap();
        let c = p.alloc(30, 10).unwrap();
        assert_eq!((a.0, b.0, c.0), (0, 30, 60));
        p.free(b.0, b.1, 30);
        p.free(a.0, a.1, 30);
        // The two gaps merged into 60 px at the start of the shelf.
        assert_eq!(p.alloc(60, 10), Some((0, 0)));
        // Freeing the last one folds the tail back: 40 px free on the right.
        p.free(c.0, c.1, 30);
        assert_eq!(p.alloc(40, 10), Some((60, 0)));
    }

    #[test]
    fn atlas_candidates_are_small_bands() {
        assert!(atlas_candidate(1080, 120, 2048));
        assert!(atlas_candidate(2048, 100, 2048));
        assert!(!atlas_candidate(1080, 1920, 2048), "full-screen layers keep their own texture");
        assert!(!atlas_candidate(2049, 10, 2048));
        assert!(!atlas_candidate(0, 10, 2048));
        assert!(atlas_candidate(1500, 500, 2048));
        assert!(atlas_candidate(2048, 512, 4096));
        assert!(!atlas_candidate(2049, 512, 4096), "over the pixel budget");
    }

    #[test]
    fn flag_parsing() {
        assert!(flag_enabled(Some("1"), None));
        assert!(flag_enabled(None, Some("1\n")));
        assert!(!flag_enabled(Some("0"), None));
        assert!(!flag_enabled(Some("true"), Some("")));
        assert!(!flag_enabled(None, None));
    }
}
