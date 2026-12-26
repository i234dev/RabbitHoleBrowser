//! Paint evaluation: solid colors and gradients sampled per pixel.

use crate::canvas::{Color, ColorStop, Matrix, Paint, Point};
use std::sync::Arc;

const LUT_SIZE: usize = 1024;

/// A gradient's color table over its offset domain.
pub struct Lut {
    colors: Arc<[Color]>,
    sparse: bool,
    lo: f64,
    /// 1 / (hi - lo); 0 for a degenerate domain.
    inv_span: f64,
}

impl Lut {
    fn new(stops: &[ColorStop], repeat: bool) -> Lut {
        let (lo, hi) = crate::canvas::gradient_domain(stops, repeat);
        let span = hi - lo;
        let inv_span = if span > 1e-9 && span.is_finite() { 1.0 / span } else { 0.0 };
        let (colors, sparse) = Self::table(stops, lo, hi);
        let sparse = !repeat && sparse;
        Lut { colors, sparse, lo: lo as f64, inv_span: inv_span as f64 }
    }

    /// The colors between `lo` and `hi`, and whether they are few. The same
    /// gradient is filled again for every tile and every element that has it:
    /// the last tables made by this thread are kept, by all they are made from.
    fn table(stops: &[ColorStop], lo: f32, hi: f32) -> (Arc<[Color]>, bool) {
        type Tables = std::collections::VecDeque<(Vec<u32>, Arc<[Color]>, bool)>;
        rabbithole_tls::thread_local! {
            static TABLES: std::cell::RefCell<Tables> = const { std::cell::RefCell::new(Tables::new()) };
        }
        const KEPT: usize = 16;
        let mut key = Vec::with_capacity(2 + stops.len() * 2);
        key.extend([lo.to_bits(), hi.to_bits()]);
        for s in stops {
            key.extend([s.offset.to_bits(), u32::from_be_bytes([s.color.r, s.color.g, s.color.b, s.color.a])]);
        }
        if let Some(found) = TABLES.with(|t| t.borrow().iter().find(|(k, ..)| *k == key).map(|(_, c, few)| (c.clone(), *few))) {
            return found;
        }
        let colors: Arc<[Color]> = build_lut_range(stops, lo, hi).into();
        let few = Self::few_shades(&colors);
        TABLES.with(|t| {
            let mut t = t.borrow_mut();
            if t.len() == KEPT {
                t.pop_front();
            }
            t.push_back((key, colors.clone(), few));
        });
        (colors, few)
    }

    /// Check the final 8-bit table, including rounding, sharp stops and
    /// transparent endpoints. Equality of travelled and endpoint distances
    /// means no channel ever reverses direction.
    fn few_shades(colors: &[Color]) -> bool {
        let distance = |a: Color, b: Color| {
            u32::from(a.r.abs_diff(b.r)) + u32::from(a.g.abs_diff(b.g))
                + u32::from(a.b.abs_diff(b.b)) + u32::from(a.a.abs_diff(b.a))
        };
        let mut last = colors[0];
        let (mut steps, mut travelled) = (0, 0);
        for &c in colors {
            if c != last {
                steps += 1;
                if steps > 48 { return false; }
                travelled += distance(c, last);
                last = c;
            }
        }
        travelled == distance(colors[0], last)
    }

    #[inline]
    fn lookup(&self, t: f64, repeat: bool) -> Color {
        let u = if t.is_nan() { 0.0 } else { (t - self.lo) * self.inv_span };
        let u = if repeat { u.rem_euclid(1.0) } else { u.clamp(0.0, 1.0) };
        let i = ((u * (LUT_SIZE - 1) as f64) + 0.5) as usize;
        self.colors[i.min(LUT_SIZE - 1)]
    }
}

/// The inverse of `m` in double precision. A gradient's parameter is a
/// function of the absolute device pixel: evaluating it in f64 from the
/// pixel's own coordinates keeps it the same whichever clip, row start or
/// tile origin the canvas has.
fn invert64(m: &Matrix) -> [f64; 6] {
    let m = (*m).map(|v| v as f64);
    let det = m[0] * m[3] - m[1] * m[2];
    if det.abs() < 1e-12 {
        return [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    }
    let id = 1.0 / det;
    let a = m[3] * id;
    let b = -m[1] * id;
    let c = -m[2] * id;
    let d = m[0] * id;
    let e = -(a * m[4] + c * m[5]);
    let f = -(b * m[4] + d * m[5]);
    [a, b, c, d, e, f]
}

#[inline]
fn apply64(m: &[f64; 6], x: f64, y: f64) -> (f64, f64) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}

/// A paint prepared for a specific drawing call: evaluates the color at a
/// device pixel.
pub enum Shader {
    Solid(Color),
    Linear {
        /// `t = coef.0 * X + coef.1 * Y + coef.2` at the device point (X, Y).
        coef: (f64, f64, f64),
        lut: Lut,
        repeat: bool,
    },
    Radial {
        inv: [f64; 6],
        center: (f64, f64),
        rx: f64,
        ry: f64,
        lut: Lut,
        repeat: bool,
    },
    Conic {
        inv: [f64; 6],
        center: (f64, f64),
        angle: f64,
        lut: Lut,
        repeat: bool,
    },
    /// A paint repeated over tiles (user space); pixels in the gaps
    /// between spaced tiles are transparent.
    Tiled {
        inv: [f64; 6],
        inner: Box<Shader>,
        origin: (f64, f64),
        size: (f64, f64),
        step: (f64, f64),
        repeat_x: bool,
        repeat_y: bool,
    },
    /// A shader built on the whole surface, asked at the pixels of a canvas
    /// that lies `shift` pixels into it (a tile): it evaluates at the
    /// surface's own pixel, so every canvas gets the same colour there.
    Shifted(Box<Shader>, i32, i32),
}

impl Shader {
    /// `paint` under the surface transform `m` for a canvas at `origin` on
    /// that surface.
    pub fn on_surface(paint: &Paint, m: &Matrix, origin: (i32, i32)) -> Shader {
        let inner = Shader::new(paint, m);
        if origin == (0, 0) || inner.is_solid().is_some() {
            inner
        } else {
            Shader::Shifted(Box::new(inner), origin.0, origin.1)
        }
    }

    /// Prepare `paint` for drawing under the transform `m` (user → device).
    pub fn new(paint: &Paint, m: &Matrix) -> Shader {
        match paint {
            Paint::Solid(c) => Shader::Solid(*c),
            Paint::Linear { start, end, stops, repeat } => {
                let dx = end.x as f64 - start.x as f64;
                let dy = end.y as f64 - start.y as f64;
                let len2 = dx * dx + dy * dy;
                let (dirx, diry) = if len2 > 1e-9 { (dx / len2, dy / len2) } else { (0.0, 0.0) };
                let inv = invert64(m);
                let (sx, sy) = (start.x as f64, start.y as f64);
                let coef = (
                    inv[0] * dirx + inv[1] * diry,
                    inv[2] * dirx + inv[3] * diry,
                    (inv[4] - sx) * dirx + (inv[5] - sy) * diry,
                );
                Shader::Linear { coef, lut: Lut::new(stops, *repeat), repeat: *repeat }
            }
            Paint::Radial { center, rx, ry, stops, repeat } => Shader::Radial {
                inv: invert64(m),
                center: (center.x as f64, center.y as f64),
                rx: rx.max(1e-6) as f64,
                ry: ry.max(1e-6) as f64,
                lut: Lut::new(stops, *repeat),
                repeat: *repeat,
            },
            Paint::Conic { center, angle, stops, repeat } => Shader::Conic {
                inv: invert64(m),
                center: (center.x as f64, center.y as f64),
                angle: *angle as f64,
                lut: Lut::new(stops, *repeat),
                repeat: *repeat,
            },
            Paint::Tiled { paint, origin, size, step, repeat_x, repeat_y } => Shader::Tiled {
                inv: invert64(m),
                inner: Box::new(Shader::new(paint, &crate::canvas::IDENTITY)),
                origin: (origin.x as f64, origin.y as f64),
                size: (size.0 as f64, size.1 as f64),
                step: (step.0.max(1e-3) as f64, step.1.max(1e-3) as f64),
                repeat_x: *repeat_x,
                repeat_y: *repeat_y,
            },
        }
    }

    pub fn is_solid(&self) -> Option<Color> {
        match self {
            Shader::Solid(c) => Some(*c),
            Shader::Shifted(inner, ..) => inner.is_solid(),
            _ => None,
        }
    }

    /// Color at device pixel centre (x + 0.5, y + 0.5), a function of that
    /// pixel alone.
    #[inline]
    pub fn color_at(&self, x: i32, y: i32) -> Color {
        let (dx, dy) = (x as f64 + 0.5, y as f64 + 0.5);
        match self {
            Shader::Solid(c) => *c,
            Shader::Shifted(inner, sx, sy) => inner.color_at(x + sx, y + sy),
            Shader::Linear { coef, lut, repeat } => lut.lookup(coef.0 * dx + coef.1 * dy + coef.2, *repeat),
            Shader::Radial { inv, .. } | Shader::Conic { inv, .. } | Shader::Tiled { inv, .. } => {
                let (ux, uy) = apply64(inv, dx, dy);
                self.color_at_user(ux, uy)
            }
        }
    }

    /// Composite one span of a gradient. Keep the shader dispatch, the
    /// transform of the row and (for an axis-aligned ellipse) one squared
    /// distance outside the inner loop. Evaluate each pixel independently,
    /// with the same f64 operations as `color_at`, even across tile edges.
    pub(crate) fn composite_row(&self, x: i32, y: i32, dst: &mut [u32], coverage: &[u8], clip: Option<&[u8]>) {
        use crate::canvas::blend;
        #[inline]
        fn draw(dst: &mut [u32], coverage: &[u8], clip: Option<&[u8]>, sample: impl Fn(usize) -> Color) {
            for (i, (out, &cov)) in dst.iter_mut().zip(coverage).enumerate() {
                if cov == 0 { continue; }
                let color = sample(i);
                if color.a == 0 { continue; }
                let mut a = (u32::from(cov) * u32::from(color.a) + 127) / 255;
                if let Some(c) = clip { a = (a * u32::from(c[i]) + 127) / 255; }
                *out = blend(*out, color, a);
            }
        }
        // A monotone table evaluated over a monotone parameter cannot
        // change colour between two equal endpoints. Reuse those colours
        // for low-contrast or mostly transparent spans. Keep the original
        // mask multiplication, including rounding at both edges.
        #[inline(always)]
        fn gradient(
            dst: &mut [u32], coverage: &[u8], clip: Option<&[u8]>, sparse: bool,
            sample: impl Fn(usize) -> Color, continuous: impl Fn(usize, usize) -> bool,
        ) {
            if !sparse || dst.len() < 32 {
                return draw(dst, coverage, clip, sample);
            }
            blocks(dst, coverage, clip, sample, continuous)
        }

        #[inline(never)]
        fn blocks(
            dst: &mut [u32], coverage: &[u8], clip: Option<&[u8]>,
            sample: impl Fn(usize) -> Color, continuous: impl Fn(usize, usize) -> bool,
        ) {
            const BLOCK: usize = 32;
            for (j, span) in dst.chunks_mut(BLOCK).enumerate() {
                let i = BLOCK * j;
                let end = i + span.len();
                let cov = &coverage[i..end];
                let mask = clip.map(|c| &c[i..end]);
                if continuous(i, end - 1) {
                    let color = sample(i);
                    if color == sample(end - 1) {
                        if color.a == 0 { continue; }
                        if let Some(mask) = mask {
                            for ((p, &a), &m) in span.iter_mut().zip(cov).zip(mask) {
                                let alpha = (u32::from(color.a) * u32::from(a) + 127) / 255;
                                *p = blend(*p, color, (alpha * u32::from(m) + 127) / 255);
                            }
                        } else {
                            for (p, &a) in span.iter_mut().zip(cov) {
                                *p = blend(*p, color, (u32::from(color.a) * u32::from(a) + 127) / 255);
                            }
                        }
                        continue;
                    }
                }
                draw(span, cov, mask, |j| sample(i + j));
            }
        }
        let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
        match self {
            Self::Shifted(inner, sx, sy) => inner.composite_row(x + sx, y + sy, dst, coverage, clip),
            Self::Linear { coef, lut, repeat } => {
                let v = coef.1 * py;
                // (A vertical gradient has one color along a row.)
                gradient(dst, coverage, clip, lut.sparse && !*repeat || coef.0 == 0.0,
                    |i| lut.lookup(coef.0 * (px + i as f64) + v + coef.2, *repeat), |_, _| true);
            }
            Self::Radial { inv, center, rx, ry, lut, repeat } if inv[1] == 0. => {
                let dy = (inv[3] * py + inv[5] - center.1) / ry;
                let v = inv[2] * py;
                let dx = |i| (inv[0] * (px + i as f64) + v + inv[4] - center.0) / rx;
                gradient(dst, coverage, clip, lut.sparse && !*repeat, |i| {
                    let dx = dx(i);
                    lut.lookup((dx * dx + dy * dy).sqrt(), *repeat)
                }, |i, j| dx(i).is_sign_negative() == dx(j).is_sign_negative());
            }
            Self::Tiled { inv, inner, origin, size, step, repeat_x, repeat_y, .. }
                if inv[1] == 0. && matches!(**inner, Self::Linear { .. } | Self::Radial { .. }) =>
            {
                // A background tile is often just slightly narrower than the
                // painted border box. Only wrap coordinates outside its period.
                let wrap = |v: f64, step, repeat| {
                    if repeat && !(0. <= v && v < step) { v.rem_euclid(step) } else { v }
                };
                let y = wrap(inv[3] * py + inv[5] - origin.1, step.1, *repeat_y);
                if y < 0. || y >= size.1 { return; }
                let y = origin.1 + y;
                let v = inv[2] * py;
                let pos = |i| inv[0] * (px + i as f64) + v + inv[4] - origin.0;
                let interior = |i| {
                    let x = pos(i);
                    x >= 0. && x < size.0 && (!repeat_x || x < step.0)
                };
                let tile = |i| {
                    let x = wrap(pos(i), step.0, *repeat_x);
                    if x < 0. || x >= size.0 { None } else { Some(origin.0 + x) }
                };
                // Most CSS backgrounds have just a few border pixels outside
                // the first tile. Split those pixels off once per row.
                let run = || {
                    let mut start = 0;
                    let mut end = dst.len();
                    while start < 16.min(end) && !interior(start) { start += 1; }
                    while end > start.max(dst.len().saturating_sub(16)) && !interior(end - 1) { end -= 1; }
                    (start < end && interior(start) && interior(end - 1)).then_some((start, end))
                };
                match &**inner {
                    Self::Linear { coef, lut, repeat } => {
                        let vy = coef.1 * y;
                        let shade = |x| lut.lookup(coef.0 * x + vy + coef.2, *repeat);
                        let exact = |i| tile(i).map_or(Color::TRANSPARENT, shade);
                        if let Some((a, b)) = (lut.sparse && !*repeat && dst.len() >= 32).then(run).flatten() {
                            draw(&mut dst[..a], &coverage[..a], clip, exact);
                            blocks(&mut dst[a..b], &coverage[a..b], clip.map(|c| &c[a..b]),
                                |i| shade(origin.0 + pos(a + i)), |_, _| true);
                            draw(&mut dst[b..], &coverage[b..], clip.map(|c| &c[b..]), |i| exact(i + b));
                        } else {
                            draw(dst, coverage, clip, exact);
                        }
                    }
                    Self::Radial { center, rx, ry, lut, repeat, .. } => {
                        let dy = (y - center.1) / ry;
                        let shade = |x: f64| {
                            let dx = (x - center.0) / rx;
                            lut.lookup((dx * dx + dy * dy).sqrt(), *repeat)
                        };
                        let exact = |i| tile(i).map_or(Color::TRANSPARENT, shade);
                        if let Some((a, b)) = (lut.sparse && !*repeat && dst.len() >= 32).then(run).flatten() {
                            let x = |i| origin.0 + pos(a + i);
                            draw(&mut dst[..a], &coverage[..a], clip, exact);
                            blocks(&mut dst[a..b], &coverage[a..b], clip.map(|c| &c[a..b]),
                                |i| shade(x(i)), |i, j| (x(i) < center.0) == (x(j) < center.0));
                            draw(&mut dst[b..], &coverage[b..], clip.map(|c| &c[b..]), |i| exact(i + b));
                        } else {
                            draw(dst, coverage, clip, exact);
                        }
                    }
                    _ => unreachable!(),
                }
            }
            _ => draw(dst, coverage, clip, |i| self.color_at(x + i as i32, y)),
        }
    }

    /// Color at a point in the space the paint was built in (no device pixel
    /// centring), for asking what a paint puts at a point.
    pub fn color_at_point(&self, p: Point) -> Color {
        let (x, y) = (p.x as f64, p.y as f64);
        match self {
            Shader::Solid(c) => *c,
            Shader::Shifted(inner, sx, sy) => inner.color_at_point(Point::new(p.x + *sx as f32, p.y + *sy as f32)),
            Shader::Linear { coef, lut, repeat } => lut.lookup(coef.0 * x + coef.1 * y + coef.2, *repeat),
            Shader::Radial { inv, .. } | Shader::Conic { inv, .. } | Shader::Tiled { inv, .. } => {
                let (ux, uy) = apply64(inv, x, y);
                self.color_at_user(ux, uy)
            }
        }
    }

    /// Color at a point in user space (a linear gradient built under the
    /// identity, as the inner paint of a tiled one).
    fn color_at_user(&self, px: f64, py: f64) -> Color {
        match self {
            Shader::Solid(c) => *c,
            Shader::Shifted(inner, ..) => inner.color_at_user(px, py),
            Shader::Linear { coef, lut, repeat } => lut.lookup(coef.0 * px + coef.1 * py + coef.2, *repeat),
            Shader::Radial { center, rx, ry, lut, repeat, .. } => {
                let dx = (px - center.0) / rx;
                let dy = (py - center.1) / ry;
                lut.lookup((dx * dx + dy * dy).sqrt(), *repeat)
            }
            Shader::Conic { center, angle, lut, repeat, .. } => {
                let dx = px - center.0;
                let dy = py - center.1;
                // 0 = up, clockwise (y grows downwards).
                let a = dx.atan2(-dy) - angle;
                let t = (a / std::f64::consts::TAU).rem_euclid(1.0);
                lut.lookup(t, *repeat)
            }
            Shader::Tiled { inner, origin, size, step, repeat_x, repeat_y, .. } => {
                let mut x = px - origin.0;
                let mut y = py - origin.1;
                if *repeat_x {
                    x = x.rem_euclid(step.0);
                }
                if *repeat_y {
                    y = y.rem_euclid(step.1);
                }
                if x < 0.0 || y < 0.0 || x >= size.0 || y >= size.1 {
                    return Color::TRANSPARENT;
                }
                inner.color_at_user(origin.0 + x, origin.1 + y)
            }
        }
    }
}

/// Build a lookup table of colors over t ∈ [0, 1], interpolating stops in
/// premultiplied sRGB (so transparent stops do not darken).
pub fn build_lut(stops: &[ColorStop]) -> Vec<Color> {
    let clamped: Vec<ColorStop> = stops.iter().map(|s| ColorStop { offset: s.offset.clamp(0.0, 1.0), color: s.color }).collect();
    build_lut_range(&clamped, 0.0, 1.0)
}

/// Lookup table over offsets `lo..=hi`.
fn build_lut_range(stops: &[ColorStop], lo: f32, hi: f32) -> Vec<Color> {
    let mut stops: Vec<ColorStop> = stops.to_vec();
    if stops.is_empty() {
        return vec![Color::TRANSPARENT; LUT_SIZE];
    }
    // Enforce monotonic offsets (CSS: a stop earlier than the previous is
    // clamped to it).
    let mut maxo = f32::MIN;
    for s in &mut stops {
        if !s.offset.is_finite() {
            s.offset = if s.offset > 0.0 { hi } else { lo };
        }
        if s.offset < maxo {
            s.offset = maxo;
        }
        maxo = maxo.max(s.offset);
    }
    let mut lut = Vec::with_capacity(LUT_SIZE);
    // Offsets increase with i: walk the stop segments once.
    let mut seg = 0usize;
    for i in 0..LUT_SIZE {
        let t = lo + (hi - lo) * i as f32 / (LUT_SIZE - 1) as f32;
        while seg + 1 < stops.len() && stops[seg + 1].offset < t {
            seg += 1;
        }
        lut.push(sample_stops(&stops[seg.saturating_sub(1)..], t));
    }
    lut
}

fn sample_stops(stops: &[ColorStop], t: f32) -> Color {
    if t <= stops[0].offset {
        return stops[0].color;
    }
    let last = stops[stops.len() - 1];
    if t >= last.offset {
        return last.color;
    }
    for w in stops.windows(2) {
        let (a, b) = (w[0], w[1]);
        if t >= a.offset && t <= b.offset {
            let span = b.offset - a.offset;
            let f = if span <= 1e-6 { 1.0 } else { (t - a.offset) / span };
            return lerp_premul(a.color, b.color, f);
        }
    }
    last.color
}

/// Interpolate two colors in premultiplied space.
pub fn lerp_premul(a: Color, b: Color, f: f32) -> Color {
    let fa = a.a as f32 / 255.0;
    let fb = b.a as f32 / 255.0;
    let alpha = fa + (fb - fa) * f;
    if alpha <= 0.0 {
        return Color::TRANSPARENT;
    }
    let ch = |ca: u8, cb: u8| -> u8 {
        let pa = ca as f32 * fa;
        let pb = cb as f32 * fb;
        let p = pa + (pb - pa) * f;
        (p / alpha).round().clamp(0.0, 255.0) as u8
    };
    Color { r: ch(a.r, b.r), g: ch(a.g, b.g), b: ch(a.b, b.b), a: (alpha * 255.0).round() as u8 }
}
