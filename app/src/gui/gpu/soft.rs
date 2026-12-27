//! The plan executed on the CPU: the oracle of the tests, and the way out
//! when the GPU fails after the UI left the page out of the window canvas.

use super::exec::{execute, Batch, SceneBackend, Target};
use super::scene::{Blend, IRect, PlanBackdrop, ScenePlan};
use rabbithole_engine::gfx::{Canvas, Rect};
use rabbithole_engine::layout::paint::LiveBackdrop;
use super::tile_cache::{CacheConfig, TileCache};

/// Premultiplied source-over of one `0x00RRGGBB` pixel, as the rasterizer does it.
pub fn over(dst: &mut u32, src: u32) {
    let a = src >> 24;
    if a == 0 {
        return;
    }
    if a == 255 {
        *dst = src & 0xffffff;
        return;
    }
    let channel = |shift: u32| (((src >> shift) & 255) + (((*dst >> shift) & 255) * (255 - a) + 127) / 255).min(255);
    *dst = (channel(16) << 16) | (channel(8) << 8) | channel(0);
}

pub struct SoftBackend {
    slots: Vec<Vec<u32>>,
    /// What the window texture shows (what the CPU painted).
    window: Vec<u32>,
    pub out: Vec<u32>,
    w: usize,
    h: usize,
    /// Start every frame from this colour (a pixel the plan forgets to draw
    /// stays visible in tests) instead of from the window.
    sentinel: Option<u32>,
    pub uploads: u32,
    /// The last box's picture of what is below it.
    blurred: Vec<u32>,
}

impl SoftBackend {
    pub fn new(window: Vec<u32>, w: usize, h: usize, sentinel: Option<u32>) -> SoftBackend {
        SoftBackend { slots: Vec::new(), out: window.clone(), window, w, h, sentinel, uploads: 0, blurred: Vec::new() }
    }
}

impl SoftBackend {
    /// The pixel of window position (`x`, `y`) of an animated cell, resampled
    /// bilinearly (premultiplied) as `animated::blend_with_props` does, or
    /// `None` when the position belongs to another cell or shows nothing.
    /// `opaque`: a tile without alpha or a border, whose edge pixels go on.
    fn resample(&self, slot: usize, xf: &super::scene::Xf, x: i32, y: i32, opaque: bool) -> Option<u32> {
        let [ia, ib, ic, id, ie, iff] = xf.inv;
        let (gx, gy) = (x as f32 + 0.5 - xf.base.0 as f32, y as f32 + 0.5 - xf.base.1 as f32);
        let (ox, oy) = (xf.origin.0 as f32, xf.origin.1 as f32);
        let (rx, ry) = (ia * gx + ic * gy + ie - ox - 0.5, ib * gx + id * gy + iff - oy - 0.5);
        let (fx0, fy0) = (rx.floor(), ry.floor());
        let (tx, ty) = (rx - fx0, ry - fy0);
        let (ix, iy) = (fx0 as i64, fy0 as i64);
        let (cx, cy) = (xf.cell.0 as i64, xf.cell.1 as i64);
        if !opaque && (ix < cx || ix >= cx + super::scene::CELL as i64 || iy < cy || iy >= cy + super::scene::CELL as i64) {
            return None;
        }
        let cell = &self.slots[slot];
        let texel = |dx: i64, dy: i64| -> [u32; 4] {
            let p = cell[((iy + dy - cy).clamp(0, 255) * 256 + (ix + dx - cx).clamp(0, 255)) as usize];
            [if opaque { 255 } else { p >> 24 }, (p >> 16) & 255, (p >> 8) & 255, p & 255]
        };
        let t = [texel(0, 0), texel(1, 0), texel(0, 1), texel(1, 1)];
        let w = [(1.0 - tx) * (1.0 - ty), tx * (1.0 - ty), (1.0 - tx) * ty, tx * ty];
        let mut v = [0u32; 4];
        for k in 0..4 {
            let sum: f32 = (0..4).map(|j| t[j][k] as f32 * w[j]).sum();
            v[k] = (sum + 0.5) as u32;
        }
        if v[0] == 0 {
            return None;
        }
        Some((v[0].min(255) << 24) | (v[1].min(255) << 16) | (v[2].min(255) << 8) | v[3].min(255))
    }
}

impl SceneBackend for SoftBackend {
    fn reserve_slots(&mut self, n: u32) {
        while self.slots.len() < n as usize {
            self.slots.push(vec![0xdead_beef; 256 * 256]);
        }
    }
    fn upload(&mut self, slot: u32, x: u32, y: u32, w: u32, h: u32, pixels: &[u32], stride: usize) {
        let s = &mut self.slots[slot as usize];
        for row in 0..h as usize {
            let at = (y as usize + row) * 256 + x as usize;
            s[at..at + w as usize].copy_from_slice(&pixels[row * stride..row * stride + w as usize]);
        }
        self.uploads += 1;
    }
    fn backdrop(&mut self, _: u16, b: &PlanBackdrop) {
        let mut all = Canvas::from_pixels(self.w as u32, self.h as u32, self.out.clone());
        let r = |r: &IRect| Rect::new(r.x as f32, r.y as f32, r.w as f32, r.h as f32);
        // (How much of it shows is in the quads.)
        let whole = LiveBackdrop { cover: vec![(b.live.w * b.live.h, 255)], ..(*b.live).clone() };
        whole.paint(&mut all, b.at, r(&b.dest), r(&b.dest), b.scale);
        self.blurred = std::mem::take(&mut all.data);
    }
    fn begin(&mut self, _target: (u32, u32), _: bool, _page: bool) {
        if let Some(c) = self.sentinel {
            self.out.fill(c);
        }
    }
    fn draw(&mut self, b: &Batch) {
        for i in b.instances {
            for dy in 0..i.dest.h {
                for dx in 0..i.dest.w {
                    let (x, y) = ((i.dest.x + dx) as usize, (i.dest.y + dy) as usize);
                    if x >= self.w || y >= self.h {
                        continue;
                    }
                    let px = match (b.target, &i.xf) {
                        (Target::Window, _) => self.window[y * self.w + x],
                        (Target::Backdrop(_), _) => self.blurred[y * self.w + x] | 0xff00_0000,
                        (Target::Array, _) if i.slot < 0 => i.color,
                        (Target::Array, None) => self.slots[i.slot as usize][(i.src.1 + dy) as usize * 256 + (i.src.0 + dx) as usize],
                        (Target::Array, Some(xf)) => match self.resample(i.slot as usize, xf, x as i32, y as i32, b.blend == Blend::Opaque) {
                            Some(p) => p,
                            None => continue,
                        },
                    };
                    let d = &mut self.out[y * self.w + x];
                    match b.blend {
                        Blend::Opaque => *d = px & 0xff_ffff,
                        Blend::Over if i.fade < 255 => crate::gui::content::animated::put(d, px, i.fade),
                        Blend::Over => over(d, px),
                    }
                }
            }
        }
    }
    fn magnify(&mut self, m: &crate::gui::magnify::Magnify) {
        use rabbithole_engine::gfx::Canvas;
        let (w, h) = (self.w as u32, self.h as u32);
        let fill = self.sentinel.map(|c| vec![c; self.out.len()]).unwrap_or_else(|| self.window.clone());
        let page = Canvas::from_pixels(w, h, std::mem::replace(&mut self.out, fill));
        let mut out = Canvas::from_pixels(w, h, std::mem::take(&mut self.out));
        m.draw(&mut out, &page);
        self.out = std::mem::take(&mut out.data);
    }
    fn end(&mut self) {}
}

/// `canvas` (`w` x `h`, the chrome painted) with the page of `plan` drawn
/// into it by the CPU.
pub fn compose(plan: &ScenePlan, canvas: &[u32], w: usize, h: usize) -> Option<Vec<u32>> {
    if canvas.len() != w * h {
        return None;
    }
    let cfg = CacheConfig { capacity_slots: plan.needed.pinned() + plan.needed.tiles.len(), prefetch_per_frame: 0 };
    let mut cache = TileCache::new(cfg);
    let mut be = SoftBackend::new(canvas.to_vec(), w, h, None);
    execute(&mut cache, plan, 0, &mut be).ok()?;
    Some(be.out)
}
