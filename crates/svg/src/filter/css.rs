//! CSS filter functions (Filter Effects 1 §5) on premultiplied RGBA
//! buffers (components in 0..=1), in sRGB.

pub use super::ops::Pixels;
use rabbithole_gfx::Color;
use rabbithole_style::FilterOp;

fn color_matrix(p: &mut Pixels, m: &[f32; 9], offset: f32) {
    for c in p.px.iter_mut() {
        let a = c[3];
        if a <= 0.0 {
            continue;
        }
        let (r, g, b) = (c[0] / a, c[1] / a, c[2] / a);
        let nr = (m[0] * r + m[1] * g + m[2] * b + offset).clamp(0.0, 1.0);
        let ng = (m[3] * r + m[4] * g + m[5] * b + offset).clamp(0.0, 1.0);
        let nb = (m[6] * r + m[7] * g + m[8] * b + offset).clamp(0.0, 1.0);
        c[0] = nr * a;
        c[1] = ng * a;
        c[2] = nb * a;
    }
}

fn per_channel(p: &mut Pixels, f: impl Fn(f32) -> f32) {
    for c in p.px.iter_mut() {
        let a = c[3];
        if a <= 0.0 {
            continue;
        }
        for k in 0..3 {
            c[k] = f(c[k] / a).clamp(0.0, 1.0) * a;
        }
    }
}

/// Box blur of one channel (`radius` px) along rows or columns.
fn box_pass(src: &[f32], dst: &mut [f32], w: usize, h: usize, r: usize, horizontal: bool) {
    if !horizontal {
        return box_pass_columns(src, dst, w, h, r);
    }
    // The running sum is kept in double precision: the single-precision one
    // drifts with where the buffer starts, so two buffers cut differently
    // from one surface (tiles) would differ in the last bit of a pixel.
    let norm = 1.0 / (2 * r + 1) as f64;
    for (src, dst) in src.chunks_exact(w.max(1)).zip(dst.chunks_exact_mut(w.max(1))) {
        let mut acc = 0.0f64;
        // Transparent outside the buffer.
        for i in 0..=r.min(w.saturating_sub(1)) {
            acc += src[i] as f64;
        }
        for i in 0..w {
            dst[i] = (acc * norm) as f32;
            let add = i + r + 1;
            if add < w {
                acc += src[add] as f64;
            }
            if i >= r {
                acc -= src[i - r] as f64;
            }
        }
    }
}

/// [`box_pass`] along columns, all of them at once row by row: each column has
/// its own running sum and sees the same additions in the same order as when
/// it is walked alone (the same pixels), but memory is read along rows.
fn box_pass_columns(src: &[f32], dst: &mut [f32], w: usize, h: usize, r: usize) {
    let norm = 1.0 / (2 * r + 1) as f64;
    let mut acc = vec![0.0f64; w];
    for i in 0..=r.min(h.saturating_sub(1)) {
        for (a, s) in acc.iter_mut().zip(&src[i * w..(i + 1) * w]) {
            *a += *s as f64;
        }
    }
    for i in 0..h {
        for (d, a) in dst[i * w..(i + 1) * w].iter_mut().zip(&acc) {
            *d = (*a * norm) as f32;
        }
        let add = i + r + 1;
        if add < h {
            for (a, s) in acc.iter_mut().zip(&src[add * w..(add + 1) * w]) {
                *a += *s as f64;
            }
        }
        if i >= r {
            for (a, s) in acc.iter_mut().zip(&src[(i - r) * w..(i - r + 1) * w]) {
                *a -= *s as f64;
            }
        }
    }
}

/// The widest blur made, in px: wider than any surface, so any wider one gives the same.
const MAX_SIGMA: f32 = 65536.0;

/// Reduction factor for a wide blur: a gaussian with a large sigma is
/// smooth enough to be computed on a copy reduced `f` times (sigma / f stays
/// at 4 px or more) and enlarged again, which costs about 1 / f² as much.
pub fn blur_reduction(sigma: f32) -> usize {
    let mut f = 1;
    while f < 8 && sigma / (f as f32 * 2.0) >= 4.0 {
        f *= 2;
    }
    f
}

/// The block size `blur` ends up averaging in (its own reduction, and the
/// reduction the reduced copy applies again): a buffer whose origin is a
/// multiple of it gives the same blocks whichever part of a surface it covers.
pub fn blur_block(sigma: f32) -> usize {
    let sigma = sigma.min(MAX_SIGMA);
    let f = blur_reduction(sigma);
    if f > 1 { f * blur_block(sigma / f as f32) } else { 1 }
}

/// The largest block of any blur in `ops` (`scale` maps CSS px to device px).
pub fn blur_alignment(ops: &[FilterOp], scale: f32) -> usize {
    let mut a = 1;
    for op in ops {
        match *op {
            FilterOp::Blur(s) => a = a.max(blur_block(s * scale)),
            FilterOp::DropShadow { blur, .. } => a = a.max(blur_block(blur * scale / 2.0)),
            _ => {}
        }
    }
    a
}

/// Average `f`×`f` blocks (the area outside the buffer counts as transparent).
fn reduce(p: &Pixels, f: usize) -> Pixels {
    let (w, h) = (p.w.div_ceil(f), p.h.div_ceil(f));
    let mut out = Pixels::new(w, h);
    let norm = 1.0 / (f * f) as f32;
    for y in 0..p.h {
        let row = &p.px[y * p.w..(y + 1) * p.w];
        let o = &mut out.px[(y / f) * w..(y / f + 1) * w];
        for (x, c) in row.iter().enumerate() {
            let d = &mut o[x / f];
            for k in 0..4 {
                d[k] += c[k] * norm;
            }
        }
    }
    out
}

/// `small` (rendered at 1 / `f` of the size) enlarged to `w`×`h`.
pub fn enlarged(small: &Pixels, f: usize, w: usize, h: usize) -> Pixels {
    let mut p = Pixels::new(w, h);
    enlarge(small, f, &mut p);
    p
}

/// Bilinear enlargement of `small` (reduced `f` times) into `p`.
fn enlarge(small: &Pixels, f: usize, p: &mut Pixels) {
    enlarge_inset(small, f, p, 0)
}

/// Enlarge only the requested interior, keeping the sampling grid anchored
/// at the origin of the entire padded surface.
fn enlarge_inset(small: &Pixels, f: usize, p: &mut Pixels, inset: usize) {
    enlarge_into(small, f, p, inset, |dest, src| *dest = src);
}

fn enlarge_into(small: &Pixels, f: usize, p: &mut Pixels, inset: usize, put: impl Fn(&mut [f32; 4], [f32; 4])) {
    let inv = 1.0 / f as f32;
    let (sw, sh) = (small.w, small.h);
    let xs: Vec<(usize, usize, f32)> = (0..p.w).map(|x| {
        let sx = (((x + inset) as f32 + 0.5) * inv - 0.5).max(0.0);
        let x0 = (sx as usize).min(sw - 1);
        (x0, (x0 + 1).min(sw - 1), sx - x0 as f32)
    }).collect();
    for y in 0..p.h {
        let sy = (((y + inset) as f32 + 0.5) * inv - 0.5).max(0.0);
        let y0 = (sy as usize).min(sh - 1);
        let (y1, ty) = ((y0 + 1).min(sh - 1), sy - y0 as f32);
        let (r0, r1) = (&small.px[y0 * sw..(y0 + 1) * sw], &small.px[y1 * sw..(y1 + 1) * sw]);
        for (x, &(x0, x1, tx)) in xs.iter().enumerate() {
            let mut c = [0.0f32; 4];
            for k in 0..4 {
                let top = r0[x0][k] + (r0[x1][k] - r0[x0][k]) * tx;
                let bot = r1[x0][k] + (r1[x1][k] - r1[x0][k]) * tx;
                c[k] = top + (bot - top) * ty;
            }
            put(&mut p.px[y * p.w + x], c);
        }
    }
}

/// Gaussian blur (three box blurs) with standard deviation `sigma` px.
pub fn blur(p: &mut Pixels, sigma: f32) {
    if !(sigma > 0.0) || p.w == 0 || p.h == 0 {
        return;
    }
    let sigma = sigma.min(MAX_SIGMA);
    blur_reduced(p, sigma, blur_reduction(sigma));
}

/// [`blur`] computed on a copy reduced `f` times (`f` = 1: at full size).
fn blur_reduced(p: &mut Pixels, sigma: f32, f: usize) {
    if f > 1 {
        let mut small = reduce(p, f);
        blur(&mut small, sigma / f as f32);
        enlarge(&small, f, p);
        return;
    }
    // Box size for three passes (SVG 1.1 feGaussianBlur).
    let d = (sigma * 3.0 * (2.0 * std::f32::consts::PI).sqrt() / 4.0 + 0.5).floor().max(1.0) as usize;
    let r = d / 2;
    let (w, h) = (p.w, p.h);
    // One channel through the three box blurs (channels never mix).
    let channel = |k: usize| -> Vec<f32> {
        let mut ch: Vec<f32> = p.px.iter().map(|c| c[k]).collect();
        let mut tmp: Vec<f32> = vec![0.0; w * h];
        for _ in 0..3 {
            box_pass(&ch, &mut tmp, w, h, r, true);
            box_pass(&tmp, &mut ch, w, h, r, false);
        }
        ch
    };
    // A big surface takes the four channels on threads of their own: the same arithmetic, so the same pixels.
    let planes: Vec<Vec<f32>> = if w * h >= PARALLEL_BLUR_PIXELS {
        std::thread::scope(|scope| {
            let jobs: Vec<_> = (1..4).map(|k| scope.spawn(move || channel(k))).collect();
            let first = channel(0);
            std::iter::once(first).chain(jobs.into_iter().map(|j| j.join().expect("blur channel"))).collect()
        })
    } else {
        (0..4).map(channel).collect()
    };
    for (k, plane) in planes.iter().enumerate() {
        for (c, v) in p.px.iter_mut().zip(plane) {
            c[k] = *v;
        }
    }
}

/// Surfaces of at least this many pixels blur their channels on separate threads.
const PARALLEL_BLUR_PIXELS: usize = 1 << 16;

/// Shift and tint the alpha channel directly onto the grid used for the
/// first blur pass. Clip *before* reduction. Including pixels shifted out
/// of the surface would bleed a shadow back in at the edges.
fn drop_shadow(p: &mut Pixels, ox: i64, oy: i64, sigma: f32, color: Color) {
    let (w, h) = (p.w, p.h);
    if color.a == 0 || ox.unsigned_abs() >= w as u64 || oy.unsigned_abs() >= h as u64 {
        return;
    }
    let f = blur_reduction(sigma);
    let mut shadow = Pixels::new(w.div_ceil(f), h.div_ceil(f));
    let norm = 1.0 / (f * f) as f32;
    let ca = color.a as f32 / 255.0;
    let (cr, cg, cb) = (color.r as f32 / 255.0, color.g as f32 / 255.0, color.b as f32 / 255.0);
    let (sx, sy) = ((-ox).max(0) as usize, (-oy).max(0) as usize);
    let (dx, dy) = (ox.max(0) as usize, oy.max(0) as usize);
    let (width, height) = (w - sx - dx, h - sy - dy);
    for y in 0..height {
        let start = (sy + y) * w + sx;
        let offset = ((dy + y) / f) * shadow.w;
        let row = &mut shadow.px[offset..offset + shadow.w];
        let source = &p.px[start..start + width];
        let tint = |a| {
            let a = a * ca;
            [cr * a, cg * a, cb * a, a]
        };
        if f == 1 {
            for (dst, src) in row[dx..dx + width].iter_mut().zip(source) {
                *dst = tint(src[3]);
            }
        } else {
            // Same order and normalization as reduce(), including the
            // partially filled blocks at the four edges.
            let mut first = 0;
            let mut end = (f - dx % f).min(width);
            for dst in &mut row[dx / f..(dx + width).div_ceil(f)] {
                for src in &source[first..end] {
                    let sample = tint(src[3]);
                    for k in 0..4 {
                        dst[k] += sample[k] * norm;
                    }
                }
                first = end;
                end = (end + f).min(width);
            }
        }
    }
    blur(&mut shadow, sigma / f as f32);
    let behind = |c: &mut [f32; 4], s: [f32; 4]| {
        let inv = 1.0 - c[3];
        for k in 0..4 {
            c[k] += s[k] * inv;
        }
    };
    if f > 1 {
        enlarge_into(&shadow, f, p, 0, behind);
    } else {
        for (c, s) in p.px.iter_mut().zip(shadow.px) {
            behind(c, s);
        }
    }
}

/// How far (device px) a filter chain can spread content.
pub fn spread(ops: &[FilterOp]) -> f32 {
    let mut e = 0.0f32;
    for op in ops {
        match op {
            FilterOp::Blur(s) => e += s * 3.0,
            FilterOp::DropShadow { x, y, blur, .. } => e += x.abs().max(y.abs()) + blur * 1.5,
            _ => {}
        }
    }
    e
}

/// Apply a filter chain in order; `scale` maps CSS px to device px.
pub fn apply(p: &mut Pixels, ops: &[FilterOp], scale: f32) {
    for op in ops {
        match *op {
            FilterOp::Blur(s) => blur(p, s * scale),
            FilterOp::Brightness(v) => per_channel(p, |c| c * v),
            FilterOp::Contrast(v) => per_channel(p, |c| (c - 0.5) * v + 0.5),
            FilterOp::Invert(v) => per_channel(p, |c| c * (1.0 - v) + (1.0 - c) * v),
            FilterOp::Opacity(v) => {
                for c in p.px.iter_mut() {
                    for k in 0..4 {
                        c[k] *= v;
                    }
                }
            }
            FilterOp::Grayscale(a) => {
                let a = 1.0 - a;
                let m = [
                    0.2126 + 0.7874 * a, 0.7152 - 0.7152 * a, 0.0722 - 0.0722 * a,
                    0.2126 - 0.2126 * a, 0.7152 + 0.2848 * a, 0.0722 - 0.0722 * a,
                    0.2126 - 0.2126 * a, 0.7152 - 0.7152 * a, 0.0722 + 0.9278 * a,
                ];
                color_matrix(p, &m, 0.0);
            }
            FilterOp::Sepia(a) => {
                let a = 1.0 - a;
                let m = [
                    0.393 + 0.607 * a, 0.769 - 0.769 * a, 0.189 - 0.189 * a,
                    0.349 - 0.349 * a, 0.686 + 0.314 * a, 0.168 - 0.168 * a,
                    0.272 - 0.272 * a, 0.534 - 0.534 * a, 0.131 + 0.869 * a,
                ];
                color_matrix(p, &m, 0.0);
            }
            FilterOp::Saturate(s) => {
                let m = [
                    0.213 + 0.787 * s, 0.715 - 0.715 * s, 0.072 - 0.072 * s,
                    0.213 - 0.213 * s, 0.715 + 0.285 * s, 0.072 - 0.072 * s,
                    0.213 - 0.213 * s, 0.715 - 0.715 * s, 0.072 + 0.928 * s,
                ];
                color_matrix(p, &m, 0.0);
            }
            FilterOp::HueRotate(t) => {
                let (c, s) = (t.cos(), t.sin());
                let m = [
                    0.213 + c * 0.787 - s * 0.213, 0.715 - c * 0.715 - s * 0.715, 0.072 - c * 0.072 + s * 0.928,
                    0.213 - c * 0.213 + s * 0.143, 0.715 + c * 0.285 + s * 0.140, 0.072 - c * 0.072 - s * 0.283,
                    0.213 - c * 0.213 - s * 0.787, 0.715 - c * 0.715 + s * 0.715, 0.072 + c * 0.928 + s * 0.072,
                ];
                color_matrix(p, &m, 0.0);
            }
            FilterOp::Url(_) => {}
            FilterOp::DropShadow { x, y, blur: b, color, .. } => {
                let (ox, oy) = ((x * scale).round() as i64, (y * scale).round() as i64);
                drop_shadow(p, ox, oy, b * scale / 2.0, color);
            }
        }
    }
}

/// Recover premultiplied RGBA from the same content rendered over black
/// and over white (0x00RRGGBB pixels).
pub fn from_black_white(black: &[u32], white: &[u32], w: usize, h: usize) -> Pixels {
    let ch = |v: u32, s: u32| ((v >> s) & 0xff) as f32 / 255.0;
    let px = black
        .iter()
        .zip(white.iter())
        .map(|(&b, &wh)| {
            let a = 1.0 - ((ch(wh, 16) - ch(b, 16)) + (ch(wh, 8) - ch(b, 8)) + (ch(wh, 0) - ch(b, 0))) / 3.0;
            let a = a.clamp(0.0, 1.0);
            [ch(b, 16).min(a), ch(b, 8).min(a), ch(b, 0).min(a), a]
        })
        .collect();
    Pixels { w, h, px }
}

/// Opaque pixels (0x00RRGGBB) as premultiplied RGBA.
pub fn from_opaque(data: &[u32], w: usize, h: usize) -> Pixels {
    let ch = |v: u32, s: u32| ((v >> s) & 0xff) as f32 / 255.0;
    Pixels { w, h, px: data.iter().map(|&v| [ch(v, 16), ch(v, 8), ch(v, 0), 1.0]).collect() }
}

/// A wide, single blur of an opaque surface with a mirrored margin.
/// Reduce straight from packed pixels: converting the full padded surface
/// to RGBA floats can cost more memory than the whole visible page.
/// Preserve the summation order and partial edge blocks of `reduce`.
pub fn reduced_backdrop(data: &[u32], w: usize, h: usize, inset: usize, sigma: f32) -> Option<Pixels> {
    let (small, f) = reduced_backdrop_small(data, w, h, inset, sigma)?;
    let mut out = Pixels::new(w - 2 * inset, h - 2 * inset);
    enlarge_inset(&small, f, &mut out, inset);
    Some(out)
}

/// [`reduced_backdrop`] composited over `data` itself and packed as opaque straight RGBA bytes
/// (the box's part: `(w - 2 * inset)` x `(h - 2 * inset)`), the same values as converting the
/// float interior pixel by pixel, without holding the enlarged surface.
pub fn reduced_backdrop_over(data: &[u32], w: usize, h: usize, inset: usize, sigma: f32) -> Option<Vec<u8>> {
    let (small, f) = reduced_backdrop_small(data, w, h, inset, sigma)?;
    let (ow, oh) = (w - 2 * inset, h - 2 * inset);
    // (The 8-bit channel as a float in 0..=1, exactly as `v as f32 / 255.0`.)
    let lut: Vec<f32> = (0..256).map(|v| v as f32 / 255.0).collect();
    let inv = 1.0 / f as f32;
    let (sw, sh) = (small.w, small.h);
    let xs: Vec<(usize, usize, f32)> = (0..ow).map(|x| {
        let sx = (((x + inset) as f32 + 0.5) * inv - 0.5).max(0.0);
        let x0 = (sx as usize).min(sw - 1);
        (x0, (x0 + 1).min(sw - 1), sx - x0 as f32)
    }).collect();
    let mut out = vec![255u8; ow * oh * 4];
    in_row_bands(&mut out, ow * 4, ow * oh, |y, dst| {
        let sy = (((y + inset) as f32 + 0.5) * inv - 0.5).max(0.0);
        let y0 = (sy as usize).min(sh - 1);
        let (y1, ty) = ((y0 + 1).min(sh - 1), sy - y0 as f32);
        let (r0, r1) = (&small.px[y0 * sw..(y0 + 1) * sw], &small.px[y1 * sw..(y1 + 1) * sw]);
        let orig = &data[(y + inset) * w + inset..(y + inset) * w + inset + ow];
        for ((px, &(x0, x1, tx)), &o) in dst.chunks_exact_mut(4).zip(&xs).zip(orig) {
            let mut c = [0.0f32; 4];
            for k in 0..4 {
                let top = r0[x0][k] + (r0[x1][k] - r0[x0][k]) * tx;
                let bot = r1[x0][k] + (r1[x1][k] - r1[x0][k]) * tx;
                c[k] = top + (bot - top) * ty;
            }
            let inv_a = 1.0 - c[3];
            let ch = [lut[(o >> 16 & 0xff) as usize], lut[(o >> 8 & 0xff) as usize], lut[(o & 0xff) as usize]];
            for k in 0..3 {
                px[k] = ((c[k] + ch[k] * inv_a).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            }
        }
    });
    Some(out)
}

/// Run `row(y, pixels)` for each row of `len` values of `out`, in horizontal bands on threads of
/// their own when the surface (`pixels`) is big. Rows are independent: the same result either way.
fn in_row_bands<T: Send>(out: &mut [T], len: usize, pixels: usize, row: impl Fn(usize, &mut [T]) + Sync) {
    let rows = out.len() / len.max(1);
    // On a phone (big and little cores, already busy with raster) the bands cost processor time and
    // gained nothing on the screen.
    let threads = if cfg!(not(target_os = "android")) && pixels >= PARALLEL_BLUR_PIXELS { std::thread::available_parallelism().map_or(1, |n| n.get()).min(4) } else { 1 };
    let band = rows.div_ceil(threads).max(1);
    if threads <= 1 || band >= rows {
        for (y, dst) in out.chunks_exact_mut(len.max(1)).enumerate() {
            row(y, dst);
        }
        return;
    }
    let row = &row;
    std::thread::scope(|scope| {
        for (k, chunk) in out.chunks_mut(band * len).enumerate() {
            scope.spawn(move || {
                for (y, dst) in chunk.chunks_exact_mut(len).enumerate() {
                    row(k * band + y, dst);
                }
            });
        }
    });
}

/// The reduced and blurred copy of the padded backdrop, and its reduction.
fn reduced_backdrop_small(data: &[u32], w: usize, h: usize, inset: usize, sigma: f32) -> Option<(Pixels, usize)> {
    let f = blur_reduction(sigma);
    if f == 1 || inset >= w.div_ceil(2) || inset >= h.div_ceil(2) || w.checked_mul(h)? != data.len() {
        return None;
    }
    let mut small = Pixels::new(w.div_ceil(f), h.div_ceil(f));
    let norm = 1.0 / (f * f) as f32;
    let sw = small.w;
    // (A row of the small copy sums its `f` rows of the surface in order.)
    in_row_bands(&mut small.px, sw, w * h, |block, dst| {
        for row in data.chunks_exact(w).skip(block * f).take(f) {
            for (d, segment) in dst.iter_mut().zip(row.chunks(f)) {
                for &v in segment {
                    let ch = |s: u32| ((v >> s) & 0xff) as f32 / 255.0;
                    d[0] += ch(16) * norm;
                    d[1] += ch(8) * norm;
                    d[2] += ch(0) * norm;
                    d[3] += norm;
                }
            }
        }
    });
    blur(&mut small, sigma / f as f32);
    Some((small, f))
}

/// Straight RGBA bytes of premultiplied pixels.
pub fn to_rgba(p: &Pixels) -> Vec<u8> {
    let mut out = Vec::with_capacity(p.px.len() * 4);
    for c in &p.px {
        let a = c[3].clamp(0.0, 1.0);
        let un = |v: f32| if a > 0.0 { (v / a).clamp(0.0, 1.0) } else { 0.0 };
        out.push((un(c[0]) * 255.0 + 0.5) as u8);
        out.push((un(c[1]) * 255.0 + 0.5) as u8);
        out.push((un(c[2]) * 255.0 + 0.5) as u8);
        out.push((a * 255.0 + 0.5) as u8);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shifted_shadow_matches_full_surface_with_partial_blocks() {
        let mut original = Pixels::new(73, 55);
        for (i, c) in original.px.iter_mut().enumerate() {
            let a = (i * 13 % 57) as f32 / 56.0;
            *c = [a * 0.8, a, 0.0, a];
        }
        let color = Color::rgba(205, 18, 123, 177);
        for (x, y) in [(0, 0), (3, -9), (-21, 13), (72, 54), (-73, -55)] {
            let mut mask = Pixels::new(original.w, original.h);
            for (i, c) in original.px.iter().enumerate() {
                let xx = (i % original.w) as i64 + x;
                let yy = (i / original.w) as i64 + y;
                if (0..mask.w as i64).contains(&xx) && (0..mask.h as i64).contains(&yy) {
                    let a = c[3] * (177.0 / 255.0);
                    mask.px[yy as usize * mask.w + xx as usize] = [(205.0 / 255.0) * a, (18.0 / 255.0) * a, (123.0 / 255.0) * a, a];
                }
            }
            for sigma in [0.0, 3.5, 7.99, 8.0, 17.0, 36.0, 68.5] {
                let (mut expected, mut actual, mut shadow) = (original.clone(), original.clone(), mask.clone());
                blur(&mut shadow, sigma);
                for (c, s) in expected.px.iter_mut().zip(shadow.px) {
                    let inv = 1.0 - c[3];
                    for k in 0..4 {
                        c[k] += inv * s[k];
                    }
                }
                drop_shadow(&mut actual, x, y, sigma, color);
                assert!(expected == actual, "offset {x},{y}, sigma {sigma}");
            }
        }
        let mut outside = original.clone();
        drop_shadow(&mut outside, i64::MIN, 0, 16.0, color);
        assert!(outside == original);
    }

    #[test]
    fn reduced_backdrop_over_equals_compositing_the_float_interior() {
        for sigma in [8.0, 10.5, 36.75] {
            for (w, h, inset) in [(59, 33, 5), (209, 94, 33), (75, 171, 37)] {
                let data: Vec<_> = (0..w * h).map(|i| (i as u32).wrapping_mul(0x9e3779b9) & 0x00ffffff).collect();
                let interior = reduced_backdrop(&data, w, h, inset, sigma).unwrap();
                let mut want = Vec::new();
                for y in 0..h - 2 * inset {
                    for x in 0..w - 2 * inset {
                        let c = interior.px[y * interior.w + x];
                        let o = data[(y + inset) * w + x + inset];
                        let ch = |s: u32| ((o >> s) & 0xff) as f32 / 255.0;
                        let inv = 1.0 - c[3];
                        for (k, s) in [16u32, 8, 0].into_iter().enumerate() {
                            want.push(((c[k] + ch(s) * inv).clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
                        }
                        want.push(255);
                    }
                }
                assert!(reduced_backdrop_over(&data, w, h, inset, sigma).unwrap() == want, "sigma {sigma} {w}x{h}+{inset}");
            }
        }
        assert!(reduced_backdrop_over(&[0], 1, 1, 0, 7.99).is_none());
    }

    /// Big surfaces are reduced and enlarged in bands on several threads: the values of one thread.
    #[test]
    fn a_big_backdrop_in_bands_equals_the_full_blur() {
        for (w, h, inset, sigma) in [(1096, 731, 12, 12.0), (403, 517, 33, 36.75)] {
            let data: Vec<_> = (0..w * h).map(|i| (i as u32).wrapping_mul(0x9e3779b9) & 0x00ffffff).collect();
            let mut full = from_opaque(&data, w, h);
            blur(&mut full, sigma);
            let out = reduced_backdrop_over(&data, w, h, inset, sigma).unwrap();
            for y in 0..h - 2 * inset {
                for x in 0..w - 2 * inset {
                    let c = full.px[(y + inset) * w + x + inset];
                    let at = (y * (w - 2 * inset) + x) * 4;
                    for k in 0..3 {
                        let o = ((data[(y + inset) * w + x + inset] >> [16, 8, 0][k]) & 0xff) as f32 / 255.0;
                        assert_eq!(out[at + k], ((c[k] + o * (1.0 - c[3])).clamp(0.0, 1.0) * 255.0 + 0.5) as u8, "{w}x{h} at {x},{y}");
                    }
                }
            }
        }
    }

    /// `cargo test -p rabbithole-svg --release backdrop_cost -- --ignored --nocapture`: a phone's
    /// viewport under a `blur(4px)` overlay at scale 3.
    #[test]
    #[ignore]
    fn backdrop_cost() {
        let (w, h, inset) = (1104usize, 2244usize, 12usize);
        let data: Vec<_> = (0..w * h).map(|i| (i as u32).wrapping_mul(0x9e3779b9) & 0x00ffffff).collect();
        let t = std::time::Instant::now();
        for _ in 0..20 {
            std::hint::black_box(reduced_backdrop_over(&data, w, h, inset, 12.0));
        }
        eprintln!("BACKDROP ms_per_blur={:.2}", t.elapsed().as_secs_f64() * 1000.0 / 20.0);
    }

    #[test]
    fn reduced_backdrop_is_the_exact_interior_of_a_full_blur() {
        assert!(reduced_backdrop(&[0], 1, 1, 0, 7.99).is_none());
        for sigma in [8.0, 9.5, 16.0, 36.0, 65.0] {
            for (w, h, inset) in [(1, 1, 0), (59, 33, 5), (209, 94, 33), (75, 171, 37), (182, 63, 31)] {
                let data: Vec<_> = (0..w * h).map(|i| (i as u32).wrapping_mul(0x9e3779b9) & 0x00ffffff).collect();
                let mut full = from_opaque(&data, w, h);
                blur(&mut full, sigma);
                let out = reduced_backdrop(&data, w, h, inset, sigma).unwrap();
                assert_eq!((out.w, out.h), (w - inset * 2, h - inset * 2));
                for (y, row) in out.px.chunks_exact(out.w).enumerate() {
                    let i = (inset + y) * w + inset;
                    assert_eq!(row, &full.px[i..i + out.w], "sigma {sigma}, {w}x{h}, row {y}");
                }
            }
        }
    }

    #[test]
    fn a_blur_of_any_number_ends() {
        for sigma in [f32::INFINITY, f32::MAX, f32::NAN, -5.0, 1e6] {
            let mut p = Pixels::new(9, 7);
            for c in &mut p.px { *c = [0.5, 0.5, 0.5, 1.0]; }
            blur(&mut p, sigma);
            assert!(p.px.iter().flatten().all(|v| v.is_finite()), "{sigma}");
            assert!(blur_block(sigma) >= 1);
        }
    }

    #[test]
    fn invert_and_grayscale() {
        let mut p = Pixels { w: 1, h: 1, px: vec![[1.0, 0.0, 0.0, 1.0]] };
        apply(&mut p, &[FilterOp::Invert(1.0)], 1.0);
        assert!((p.px[0][0] - 0.0).abs() < 1e-4 && (p.px[0][1] - 1.0).abs() < 1e-4);
        let mut g = Pixels { w: 1, h: 1, px: vec![[0.0, 1.0, 0.0, 1.0]] };
        apply(&mut g, &[FilterOp::Grayscale(1.0)], 1.0);
        assert!((g.px[0][0] - g.px[0][2]).abs() < 1e-4);
    }

    #[test]
    fn black_white_recovers_alpha() {
        // 50% red over black and over white.
        let p = from_black_white(&[0x7f0000], &[0xff7f7f], 1, 1);
        assert!((p.px[0][3] - 0.5).abs() < 0.01);
        assert!((p.px[0][0] - 0.5).abs() < 0.01);
    }
}

#[cfg(test)]
mod blur_tests {
    use super::*;

    /// The blur as it was written first: one channel at a time, columns walked one by one.
    fn reference_blur(p: &mut Pixels, sigma: f32) {
        let d = (sigma * 3.0 * (2.0 * std::f32::consts::PI).sqrt() / 4.0 + 0.5).floor().max(1.0) as usize;
        let r = d / 2;
        let (w, h) = (p.w, p.h);
        let norm = 1.0 / (2 * r + 1) as f64;
        let pass = |src: &[f32], dst: &mut [f32], horizontal: bool| {
            let (n, lines) = if horizontal { (w, h) } else { (h, w) };
            let idx = |line: usize, i: usize| if horizontal { line * w + i } else { i * w + line };
            for line in 0..lines {
                let mut acc = 0.0f64;
                for i in 0..=r.min(n.saturating_sub(1)) { acc += src[idx(line, i)] as f64; }
                for i in 0..n {
                    dst[idx(line, i)] = (acc * norm) as f32;
                    let add = i + r + 1;
                    if add < n { acc += src[idx(line, add)] as f64; }
                    if i >= r { acc -= src[idx(line, i - r)] as f64; }
                }
            }
        };
        let mut ch = vec![0.0f32; w * h];
        let mut tmp = vec![0.0f32; w * h];
        for k in 0..4 {
            for (i, c) in p.px.iter().enumerate() { ch[i] = c[k]; }
            for _ in 0..3 {
                pass(&ch, &mut tmp, true);
                pass(&tmp, &mut ch, false);
            }
            for (i, c) in p.px.iter_mut().enumerate() { c[k] = ch[i]; }
        }
    }

    /// Reading columns row by row, and the channels on threads, give the very same pixels.
    #[test]
    fn small_blur_is_bit_identical_to_the_one_channel_at_a_time_blur() {
        for (w, h, sigma) in [(1, 1, 4.0), (7, 3, 1.0), (60, 45, 4.0), (45, 60, 2.5), (301, 233, 4.0), (640, 480, 7.9), (130, 700, 3.0)] {
            let mut a = Pixels::new(w, h);
            for (i, c) in a.px.iter_mut().enumerate() {
                let v = (i as u32).wrapping_mul(0x9e3779b9);
                *c = [(v & 255) as f32 / 255.0, (v >> 8 & 255) as f32 / 255.0, (v >> 16 & 255) as f32 / 255.0, if i % 7 == 0 { 0.5 } else { 1.0 }];
            }
            let mut b = a.clone();
            assert_eq!(blur_reduction(sigma), 1);
            blur(&mut a, sigma);
            reference_blur(&mut b, sigma);
            assert!(a == b, "{w}x{h} sigma {sigma}");
        }
    }

    /// A wide blur computed on a reduced copy stays close to the exact one
    /// and keeps the total amount of light.
    #[test]
    fn reduced_blur_matches_exact() {
        let (w, h) = (320, 240);
        let mut p = Pixels::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let on = (x / 40 + y / 30) % 2 == 0;
                p.px[y * w + x] = if on { [0.8, 0.4, 0.2, 1.0] } else { [0.0, 0.0, 0.0, 1.0] };
            }
        }
        let sigma = 40.0;
        assert!(blur_reduction(sigma) >= 4);
        let (mut exact, mut fast) = (p.clone(), p.clone());
        blur_reduced(&mut exact, sigma, 1);
        blur(&mut fast, sigma);
        let worst = exact.px.iter().zip(&fast.px).flat_map(|(a, b)| (0..4).map(move |k| (a[k] - b[k]).abs())).fold(0.0f32, f32::max);
        assert!(worst < 0.06, "worst difference {worst}");
        let sum = |q: &Pixels| q.px.iter().map(|c| c[0]).sum::<f32>();
        assert!((sum(&exact) - sum(&fast)).abs() / sum(&exact) < 0.02);
        // Small blurs are not reduced.
        assert_eq!(blur_reduction(6.0), 1);
    }
}
