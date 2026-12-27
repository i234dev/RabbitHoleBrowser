//! A blur for each picture on the screen: whole numbers, three colors to a word, over a
//! reduced copy.

/// Fixed-point steps of one 8-bit level in the reduced copy.
pub const UNIT: u32 = 16;
/// Three colors in one number, 21 bits each: a level times [`UNIT`] times 256 fits.
const FIELD: u64 = (1 << 21) - 1;
const ONES: u64 = 1 << 42 | 1 << 21 | 1;

/// `v` in each of the three fields.
#[inline(always)]
const fn each(v: u64) -> u64 { v * ONES }

/// Each field moved down by `by` bits, rounded.
#[inline(always)]
fn down(v: u64, by: u32) -> u64 { (v + each(1 << by >> 1)) >> by & each(FIELD >> by) }

#[inline(always)]
fn spread(p: u32) -> u64 {
    (p as u64 & 0xff_0000) << 26 | (p as u64 & 0xff00) << 13 | p as u64 & 0xff
}

/// The fields of a word.
pub fn fields(v: u64) -> [u32; 3] { [(v >> 42) as u32, (v >> 21 & FIELD) as u32, (v & FIELD) as u32] }

/// A word of three fields, each at most the brightest level.
pub fn word(c: [u32; 3]) -> u64 {
    let c = c.map(|v| v.min(255 * UNIT) as u64);
    c[0] << 42 | c[1] << 21 | c[2]
}

/// A blurred picture of a box, kept reduced.
pub struct Blurred {
    px: Vec<u64>,
    w: usize,
    h: usize,
    /// Device pixels to a pixel of `px`, and the mirrored pixels around the box in it.
    f: usize,
    pad: usize,
}

/// How far a blur of `sigma` device px reduces a box whose thinner side is `side` px: it still
/// spans one and a half pixels of a copy half as wide, one and a quarter of smaller ones, and the box sixteen (or the blur is so wide that the
/// edges of the box do not matter).
fn reduction(sigma: f32, side: usize) -> usize {
    let mut f = 1;
    while f < 64 && sigma / (f as f32 * 2.0) >= if f * 32 > side { 6.0 } else if f == 1 { 1.5 } else { 1.25 } {
        f *= 2;
    }
    f
}

/// Shares, of 256, of a pixel and of those 1, 2, … away from it on each side, for a variance of `v`.
fn shares(v: f32) -> Vec<u64> {
    let v = v.max(0.01);
    let r = (2.6 * v.sqrt()).ceil() as usize;
    let g: Vec<f32> = (0..=r).map(|i| (-((i * i) as f32) / (2.0 * v)).exp()).collect();
    let sum = g[0] + 2.0 * g[1..].iter().sum::<f32>();
    let mut k: Vec<u64> = g.iter().map(|g| (g * 256.0 / sum).round() as u64).collect();
    while k.len() > 1 && k.last() == Some(&0) { k.pop(); }
    // (What rounding leaves goes to the middle: together they are all of it.)
    k[0] = 256 - 2 * k[1..].iter().sum::<u64>().min(128);
    k
}

/// The reduction of a blur of `sigma` device px on a box `side` px thin, and its [`shares`]
/// over the reduced copy, of one.
pub fn plan(sigma: f32, side: usize) -> (usize, Vec<f32>) {
    let (sigma, f) = (sigma.min(512.0), reduction(sigma.min(512.0), side));
    let k = shares((sigma / f as f32).powi(2) - if f > 1 { 0.25 } else { 0.0 });
    (f, k.into_iter().map(|k| k as f32 / 256.0).collect())
}

fn mirror(i: isize, n: usize) -> usize {
    // (Repeats: a box thinner than its margin.)
    let m = 2 * n as isize;
    let r = i.rem_euclid(m) as usize;
    if r < n { r } else { 2 * n - 1 - r }
}

/// Add up every `F` pixels of `row`.
#[inline(always)]
fn add_row<const F: usize>(row: &[u32], sums: &mut [u64]) {
    let blocks = row.chunks_exact(F);
    let rest = blocks.remainder();
    let n = row.len() / F;
    for (s, block) in sums[..n].iter_mut().zip(blocks) {
        let block: &[u32; F] = block.try_into().expect("whole block");
        let mut t = 0;
        for &p in block { t += spread(p); }
        *s += t;
    }
    if let Some(s) = sums.get_mut(n) {
        for &p in rest { *s += spread(p); }
    }
}

/// Blur the box (`x0`, `y0`, `w`, `h`) of `data` (rows of `stride` pixels), mirrored at its
/// edges. `tint` may change the reduced copy before (`false`) and after (`true`) it is blurred.
pub fn blur(data: &[u32], stride: usize, (x0, y0, w, h): (usize, usize, usize, usize), sigma: f32, mut tint: impl FnMut(&mut [u64], bool)) -> Blurred {
    // (Any wider one is the mean of the box as well.)
    let sigma = sigma.min(512.0);
    let f = reduction(sigma, w.min(h));
    // Reducing and enlarging spread a little themselves.
    let own = if f > 1 { 0.25 } else { 0.0 };
    let k = shares((sigma / f as f32).powi(2) - own);
    let pad = k.len();
    let (iw, ih) = (w.div_ceil(f), h.div_ceil(f));
    let (sw, sh) = (iw + 2 * pad, ih + 2 * pad);
    let bits = 2 * f.trailing_zeros();
    // The reduced copy, blurred along its rows as they are made.
    let mut inner = vec![0u64; iw * ih];
    let whole = w / f;
    for (by, out) in inner.chunks_exact_mut(iw).enumerate() {
        let rows = by * f..(by * f + f).min(h);
        for y in rows.clone() {
            let row = &data[(y0 + y) * stride + x0..][..w];
            match f {
                1 => add_row::<1>(row, out),
                2 => add_row::<2>(row, out),
                4 => add_row::<4>(row, out),
                8 => add_row::<8>(row, out),
                16 => add_row::<16>(row, out),
                32 => add_row::<32>(row, out),
                _ => add_row::<64>(row, out),
            }
        }
        let full = if rows.len() == f { whole } else { 0 };
        let (a, b) = out.split_at_mut(full);
        for s in a { *s = if bits > 4 { down(*s, bits - 4) } else { *s << (4 - bits) }; }
        for (i, s) in b.iter_mut().enumerate() {
            let n = (rows.len() * f.min(w - (full + i) * f)) as u32;
            *s = word(fields(*s).map(|v| (v * UNIT + n / 2) / n));
        }
    }
    tint(&mut inner, false);
    let mut line = vec![0u64; sw];
    let mut rows = vec![0u64; sw * ih];
    for (from, to) in inner.chunks_exact(iw).zip(rows.chunks_exact_mut(sw)) {
        line[pad..pad + iw].copy_from_slice(from);
        for x in 0..pad {
            line[x] = from[mirror(x as isize - pad as isize, iw)];
            line[pad + iw + x] = from[mirror((iw + x) as isize, iw)];
        }
        // (One pixel around the box is enough to enlarge from.)
        let r = k.len() - 1;
        for (i, o) in to[r..sw - r].iter_mut().enumerate() {
            let at = &line[i..i + 2 * r + 1];
            let mut v = at[r] * k[0];
            for (j, &k) in k.iter().enumerate().skip(1) { v += (at[r - j] + at[r + j]) * k; }
            *o = down(v, 8);
        }
    }
    let mut px = vec![0u64; sw * sh];
    let row = |i: isize| &rows[mirror(i - pad as isize, ih) * sw..][..sw];
    for (y, out) in px.chunks_exact_mut(sw).enumerate().take(sh - pad + 1).skip(pad - 1) {
        let y = y as isize;
        for (o, p) in out.iter_mut().zip(row(y)) { *o = p * k[0]; }
        for (j, &k) in k.iter().enumerate().skip(1) {
            for ((o, a), b) in out.iter_mut().zip(row(y - j as isize)).zip(row(y + j as isize)) { *o += (a + b) * k; }
        }
        for o in out { *o = down(*o, 8); }
    }
    let mut out = Blurred { px, w: sw, h: sh, f, pad };
    tint(&mut out.px, true);
    out
}

/// The brightest 8 bits of each field of a level times 256 times [`UNIT`].
#[inline(always)]
fn level(v: u64) -> u32 { (v >> 38 & 0xff_0000 | v >> 25 & 0xff00 | v >> 12 & 0xff) as u32 }

/// `cells` of `F` pixels, each from one reduced pixel of `line` to the next.
#[inline(always)]
fn enlarge<const F: usize>(line: &[u64], cells: &mut [u32]) {
    let ends = line.iter().zip(&line[1..]);
    let share = |a: u64, b: u64, j: usize| level(a * (256 - (2 * j as u64 + 1) * 128 / F as u64) + b * ((2 * j as u64 + 1) * 128 / F as u64) + each(1 << 11));
    let n = cells.len() / F;
    let (whole, rest) = cells.split_at_mut(n * F);
    for ((&a, &b), cell) in ends.clone().zip(whole.chunks_exact_mut(F)) {
        for (j, o) in cell.iter_mut().enumerate() { *o = share(a, b, j); }
    }
    if let Some((&a, &b)) = ends.clone().nth(n) {
        for (j, o) in rest.iter_mut().enumerate() { *o = share(a, b, j); }
    }
}

impl Blurred {
    /// The colors of row `y` of the box in `out` (its width), between the pixels of the reduced
    /// copy; `line`: room to work.
    pub fn row(&self, y: usize, line: &mut Vec<u64>, out: &mut [u32]) {
        let (f, pad) = (self.f, self.pad);
        // Where the middle of device row `y` lies between two reduced rows, in 256ths.
        let at = (2 * y + 1) * 128 / f + pad * 256 - 128;
        let (y0, t) = (at / 256, (at % 256) as u64);
        let (a, b) = (&self.px[y0 * self.w..][..self.w], &self.px[(y0 + 1).min(self.h - 1) * self.w..][..self.w]);
        line.clear();
        line.extend(a.iter().zip(b).map(|(a, b)| down(a * (256 - t) + b * t, 8)));
        if f == 1 {
            for (o, v) in out.iter_mut().zip(&line[pad..]) { *o = level(v * 256 + each(1 << 11)); }
            return;
        }
        // The box starts half way between two reduced pixels.
        let (head, rest) = out.split_at_mut((f / 2).min(out.len()));
        let (a, b) = (line[pad - 1], line[pad]);
        for (j, o) in head.iter_mut().enumerate() {
            let t = ((2 * (j + f / 2) + 1) * 128 / f) as u64;
            *o = level(a * (256 - t) + b * t + each(1 << 11));
        }
        let line = &line[pad..];
        match f {
            2 => enlarge::<2>(line, rest),
            4 => enlarge::<4>(line, rest),
            8 => enlarge::<8>(line, rest),
            16 => enlarge::<16>(line, rest),
            32 => enlarge::<32>(line, rest),
            _ => enlarge::<64>(line, rest),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A true Gaussian of the box, mirrored at its edges.
    fn exact(data: &[u32], w: usize, h: usize, sigma: f32) -> Vec<[f32; 3]> {
        let r = (sigma * 4.0).ceil() as isize;
        let k: Vec<f32> = (-r..=r).map(|i| (-(i * i) as f32 / (2.0 * sigma * sigma)).exp()).collect();
        let sum: f32 = k.iter().sum();
        let pass = |src: &[[f32; 3]], dx: isize, dy: isize| -> Vec<[f32; 3]> {
            (0..w * h).map(|i| {
                let (x, y) = ((i % w) as isize, (i / w) as isize);
                let mut o = [0.0; 3];
                for (j, k) in k.iter().enumerate() {
                    let d = j as isize - r;
                    let p = src[mirror(y + d * dy, h) * w + mirror(x + d * dx, w)];
                    for c in 0..3 { o[c] += p[c] * k / sum; }
                }
                o
            }).collect()
        };
        let src: Vec<[f32; 3]> = data.iter().map(|p| [(p >> 16 & 255) as f32, (p >> 8 & 255) as f32, (p & 255) as f32]).collect();
        pass(&pass(&src, 1, 0), 0, 1)
    }

    #[test]
    fn close_to_a_gaussian_at_every_width() {
        let (w, h) = (173usize, 91usize);
        // Lines like text and a hard edge.
        let data: Vec<u32> = (0..w * h).map(|i| {
            let (x, y) = (i % w, i / w);
            if x > 120 { 0x204080 } else if y % 19 < 9 && x % 7 < 3 { 0x101010 } else { 0xf0e8ff }
        }).collect();
        for sigma in [1.5f32, 2.0, 2.5, 2.9, 5.0, 3.0, 5.25, 6.0, 8.0, 13.1, 21.0, 40.0] {
            let want = exact(&data, w, h, sigma);
            let got = blur(&data, w, (0, 0, w, h), sigma, |_, _| {});
            let (mut line, mut row) = (Vec::new(), vec![0; w]);
            let (mut worst, mut total) = (0.0f32, 0.0f64);
            for y in 0..h {
                got.row(y, &mut line, &mut row);
                for x in 0..w {
                    let p = row[x];
                    for (c, s) in [16, 8, 0].into_iter().enumerate() {
                        let d = ((p >> s & 255) as f32 - want[y * w + x][c]).abs();
                        worst = worst.max(d);
                        total += d as f64;
                    }
                }
            }
            let mean = total / (3 * w * h) as f64;
            eprintln!("sigma {sigma}: worst {worst:.1} mean {mean:.2} (reduced by {})", got.f);
            assert!(mean < 1.5 && worst < 12.0, "sigma {sigma}: worst {worst} mean {mean}");
        }
    }

    #[test]
    fn a_plain_color_stays_as_it_is() {
        for (w, h) in [(1usize, 1usize), (3, 200), (64, 2)] {
            for sigma in [0.3, 4.0, 30.0, 500.0] {
                let data = vec![0xfe01_80u32; w * h];
                let b = blur(&data, w, (0, 0, w, h), sigma, |_, _| {});
                let (mut line, mut row) = (Vec::new(), vec![0; w]);
                for y in 0..h { b.row(y, &mut line, &mut row); assert!(row.iter().all(|&p| p == 0xfe0180), "{w}x{h} sigma {sigma} row {y}: {:x?}", &row[..w.min(9)]); }
            }
        }
    }

    /// `cargo test --profile ci … a_band_of_a_phone_speed -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn a_band_of_a_phone_speed() {
        let (w, h) = (1080usize, 300usize);
        let data: Vec<u32> = (0..w * h).map(|i| (i * 2654435761) as u32 & 0xffffff).collect();
        for sigma in [5.25f32, 6.0] {
            let (mut made, mut rows, mut sum) = (0.0f64, 0.0f64, 0u64);
            for _ in 0..50 {
                let t = std::time::Instant::now();
                let b = blur(&data, w, (0, 0, w, h), sigma, |_, _| {});
                made += t.elapsed().as_secs_f64();
                let t = std::time::Instant::now();
                let (mut line, mut row) = (Vec::new(), vec![0; w]);
                for y in 0..h { b.row(y, &mut line, &mut row); sum += row[y] as u64; }
                rows += t.elapsed().as_secs_f64();
            }
            eprintln!("sigma {sigma}: blurred in {:.2} ms, enlarged in {:.2} ms ({sum})", made * 20.0, rows * 20.0);
        }
    }
}
