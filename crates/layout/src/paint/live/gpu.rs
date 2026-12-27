//! What a compositor that draws with the GPU needs to filter a live box: how far to reduce
//! what is below, the weights of the blur, the changes of color and the box in rectangles.

use super::{quick, LiveBackdrop};
use rabbithole_style::FilterOp;

/// Most weights of a blur over the reduced copy (the middle one and those to one side).
pub const MAX_BLUR_WEIGHTS: usize = 34;
/// Most changes of color before the blur, and after it.
pub const MAX_BLUR_COLORS: usize = 4;
/// Most rectangles the coverage of a box is drawn in.
pub const MAX_COVER_RECTS: usize = 1024;

/// A change of color: the rows of a matrix for red, green and blue, then what is added to each.
/// What comes out is cut to what a color can be.
pub type ColorChange = [f32; 10];

/// The blur of a live box for a GPU.
#[derive(Clone, Debug, PartialEq)]
pub struct LiveBlur {
    /// Device pixels to a pixel of the reduced copy: a power of two.
    pub reduce: u32,
    /// The weight of a pixel of the reduced copy and of those beside it.
    pub weights: Vec<f32>,
    pub before: Vec<ColorChange>,
    pub after: Vec<ColorChange>,
    /// The coverage: x, y, width and height in the box, and how much shows (never 0).
    pub cover: Vec<(u32, u32, u32, u32, u8)>,
}

fn color_change(op: &FilterOp) -> Option<ColorChange> {
    let diagonal = |k: f32, add: f32| [k, 0.0, 0.0, 0.0, k, 0.0, 0.0, 0.0, k, add];
    // Between the color and its luminance (`l`): `s` of the color is left.
    let mixed = |l: [f32; 3], s: f32| [
        l[0] + (1.0 - l[0]) * s, l[1] - l[1] * s, l[2] - l[2] * s,
        l[0] - l[0] * s, l[1] + (1.0 - l[1]) * s, l[2] - l[2] * s,
        l[0] - l[0] * s, l[1] - l[1] * s, l[2] + (1.0 - l[2]) * s, 0.0,
    ];
    Some(match *op {
        FilterOp::Brightness(v) => diagonal(v, 0.0),
        FilterOp::Contrast(v) => diagonal(v, 0.5 - 0.5 * v),
        FilterOp::Invert(v) => diagonal(1.0 - 2.0 * v, v),
        FilterOp::Grayscale(a) => mixed([0.2126, 0.7152, 0.0722], 1.0 - a),
        FilterOp::Saturate(s) => mixed([0.213, 0.715, 0.072], s),
        // (The others are rare on a backdrop.)
        _ => return None,
    })
}

impl LiveBackdrop {
    /// The blur of this box (its thinner shown side `side` device px) for a GPU; `None`: its
    /// filters or its coverage are not ones a GPU is asked for.
    pub fn gpu_blur(&self, side: u32, scale: f32) -> Option<LiveBlur> {
        let (sigma, before, after) = self.one_blur()?;
        let sigma = sigma * scale;
        if !sigma.is_finite() || sigma < 1.5 || before.len().max(after.len()) > MAX_BLUR_COLORS { return None; }
        let (reduce, weights) = quick::plan(sigma, side.max(1) as usize);
        if weights.len() > MAX_BLUR_WEIGHTS { return None; }
        let colors = |ops: &[FilterOp]| ops.iter().map(color_change).collect::<Option<Vec<_>>>();
        Some(LiveBlur { reduce: reduce as u32, weights, before: colors(before)?, after: colors(after)?, cover: self.cover_rects()? })
    }

    /// The coverage as rectangles: equal rows together.
    fn cover_rects(&self) -> Option<Vec<(u32, u32, u32, u32, u8)>> {
        let mut out: Vec<(u32, u32, u32, u32, u8)> = Vec::new();
        // The rectangles that end at the row before, from this one on.
        let mut above = 0;
        let mut row: Vec<(u32, u32, u8)> = Vec::new();
        let (mut runs, mut left) = (self.cover.iter(), (0u32, 0u8));
        let mut y = 0;
        while y < self.h {
            row.clear();
            let mut x = 0;
            // (Whole rows of one run at once.)
            let mut rows = 1;
            while x < self.w {
                if left.0 == 0 { left = *runs.next()?; }
                if x == 0 && left.0 >= self.w {
                    rows = (left.0 / self.w).min(self.h - y);
                    left.0 -= rows * self.w;
                    if left.1 > 0 { row.push((0, self.w, left.1)); }
                    break;
                }
                let n = left.0.min(self.w - x);
                if left.1 > 0 { row.push((x, n, left.1)); }
                (x, left.0) = (x + n, left.0 - n);
            }
            let same = y > 0 && out.len() - above == row.len() && out[above..].iter().zip(&row).all(|(o, r)| (o.0, o.2, o.4) == *r && o.1 + o.3 == y);
            if same {
                out[above..].iter_mut().for_each(|o| o.3 += rows);
            } else {
                above = out.len();
                out.extend(row.iter().map(|&(x, w, c)| (x, y, w, rows, c)));
                if out.len() > MAX_COVER_RECTS { return None; }
            }
            y += rows;
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boxed(w: u32, h: u32, filters: Vec<FilterOp>, cover: Vec<(u32, u8)>) -> LiveBackdrop {
        LiveBackdrop { x: 0, y: 0, w, h, filters, cover }
    }

    #[test]
    fn the_rectangles_are_the_coverage() {
        let (w, h) = (9u32, 12u32);
        for cover in [
            vec![(w * h, 255)],
            vec![(w * h, 0)],
            vec![(2, 0), (5, 255), (2, 0), (2, 0), (5, 255), (2, 0), (w * 7, 255), (4, 90), (5, 255), (w * 2, 0)],
            vec![(4, 7), (w * 3, 255), (5, 7), (w * 8, 31)],
        ] {
            let b = boxed(w, h, vec![FilterOp::Blur(4.0)], cover.clone());
            assert!(b.valid((w, h)), "{cover:?}");
            let (mut want, mut got) = (Vec::new(), vec![0u8; (w * h) as usize]);
            for &(n, c) in &cover { want.extend(std::iter::repeat_n(c, n as usize)); }
            for (x, y, rw, rh, c) in b.cover_rects().unwrap() {
                for i in y..y + rh { for j in x..x + rw {
                    let p = &mut got[(i * w + j) as usize];
                    assert_eq!(*p, 0, "one rectangle to a pixel");
                    *p = c;
                } }
            }
            assert_eq!(got, want, "{cover:?}");
        }
        // Corners in steps: few rectangles, not one to a row.
        assert_eq!(boxed(9, 12, Vec::new(), vec![(9 * 12, 255)]).cover_rects().unwrap().len(), 1);
    }

    #[test]
    fn changes_of_color_are_those_of_the_filters() {
        for op in [FilterOp::Brightness(1.4), FilterOp::Contrast(0.6), FilterOp::Contrast(2.0), FilterOp::Invert(0.8), FilterOp::Grayscale(0.7), FilterOp::Saturate(1.8)] {
            let m = color_change(&op).unwrap();
            for c in [[0.0f32, 0.0, 0.0], [1.0, 1.0, 1.0], [0.9, 0.3, 0.1], [0.2, 0.5, 0.8]] {
                let mut p = crate::filter::Pixels::new(1, 1);
                p.px[0] = [c[0], c[1], c[2], 1.0];
                crate::filter::apply(&mut p, std::slice::from_ref(&op), 1.0);
                for k in 0..3 {
                    let v = (m[k * 3] * c[0] + m[k * 3 + 1] * c[1] + m[k * 3 + 2] * c[2] + m[9]).clamp(0.0, 1.0);
                    assert!((v - p.px[0][k]).abs() < 1e-4, "{op:?} {c:?}: {v} {}", p.px[0][k]);
                }
            }
        }
    }

    #[test]
    fn what_a_gpu_is_not_asked_for() {
        let whole = |f: Vec<FilterOp>| boxed(90, 90, f, vec![(8100, 255)]).gpu_blur(90, 1.0);
        let blur = whole(vec![FilterOp::Saturate(1.8), FilterOp::Blur(20.0)]).unwrap();
        assert!(blur.reduce.is_power_of_two() && blur.reduce > 1 && (blur.before.len(), blur.after.len()) == (1, 0));
        let sum = blur.weights[0] + 2.0 * blur.weights[1..].iter().sum::<f32>();
        assert!((sum - 1.0).abs() < 1e-6, "{sum}");
        for f in [vec![FilterOp::Blur(0.5)], vec![FilterOp::Invert(1.0)], vec![FilterOp::Blur(4.0), FilterOp::Opacity(0.5)], vec![FilterOp::Blur(4.0), FilterOp::Blur(4.0)], vec![FilterOp::HueRotate(1.0), FilterOp::Blur(4.0)]] {
            assert!(whole(f.clone()).is_none(), "{f:?}");
        }
        // The widest blurs still fit.
        for sigma in [1.5, 3.0, 12.0, 100.0, 512.0, 9000.0] { for side in [1, 60, 2000] { assert!(boxed(90, 90, vec![FilterOp::Blur(sigma)], vec![(8100, 255)]).gpu_blur(side, 1.0).is_some(), "{sigma} {side}"); } }
    }
}
