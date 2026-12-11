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
    fn flag_parsing() {
        assert!(flag_enabled(Some("1"), None));
        assert!(flag_enabled(None, Some("1\n")));
        assert!(!flag_enabled(Some("0"), None));
        assert!(!flag_enabled(Some("true"), Some("")));
        assert!(!flag_enabled(None, None));
    }
}
