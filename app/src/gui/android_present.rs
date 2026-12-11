//! Android: write the composed window into the `ANativeWindow` buffer in one
//! pass. softbuffer's Android backend allocates and zeroes a window-sized
//! `Vec` per frame, then swaps channels byte by byte on present; at phone
//! resolutions that costs more than composing the page. Here the canvas rows
//! are swizzled straight into the locked buffer (`libandroid`, linked by the
//! NDK like `liblog`).

use std::ffi::c_void;
use std::sync::{OnceLock, atomic::{AtomicU32, Ordering}};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::Window;
use super::scrollstats::{self, C as Stat};

/// `ANativeWindow_Buffer`.
#[repr(C)]
struct NativeBuffer {
    width: i32,
    height: i32,
    /// Pixels per row.
    stride: i32,
    format: i32,
    bits: *mut c_void,
    reserved: [u32; 6],
}

#[link(name = "android")]
extern "C" {
    fn ANativeWindow_setBuffersGeometry(window: *mut c_void, width: i32, height: i32, format: i32) -> i32;
    fn ANativeWindow_lock(window: *mut c_void, out: *mut NativeBuffer, bounds: *mut c_void) -> i32;
    fn ANativeWindow_unlockAndPost(window: *mut c_void) -> i32;
}

const FORMAT_RGBA_8888: i32 = 1;
const FORMAT_RGBX_8888: i32 = 2;

/// `0x00RRGGBB` canvas pixel to the buffer's R, G, B, X byte order.
#[inline]
fn swizzle(p: u32) -> u32 {
    (p.swap_bytes() >> 8) | 0xff00_0000
}

/// Sample ten device pixels in a diagnostic run, after the copy and before
/// releasing the locked buffer. The property is read once per app process.
fn probe_position() -> Option<(usize, usize)> {
    static POSITION: OnceLock<Option<(usize, usize)>> = OnceLock::new();
    static FRAMES: AtomicU32 = AtomicU32::new(0);
    let pos = (*POSITION.get_or_init(|| {
        let value = super::gpu::android_property("debug.rabbithole.pixelstage")?;
        let (x, y) = value.split_once(',')?;
        Some((x.parse().ok()?, y.parse().ok()?))
    }))?;
    (FRAMES.fetch_add(1, Ordering::Relaxed) % 8 == 0).then_some(pos)
}

// FNV-1a over consecutive RGB bytes, independent of the two buffers'
// padding and opposite in-memory channel ordering.
fn hash_rgb(mut hash: u64, rgb: [u8; 3]) -> u64 {
    for byte in rgb {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3);
    }
    hash
}

/// Copy the `cw x ch` canvas to (`origin`) of the `full`-sized window surface,
/// `bg` elsewhere, and post it. Returns false when the surface cannot be
/// locked or has another format (the caller then uses softbuffer).
pub fn present(window: &Window, canvas: &[u32], cw: usize, ch: usize, full: (usize, usize), origin: (usize, usize), bg: u32) -> bool {
    let Ok(handle) = window.window_handle() else { return false };
    let RawWindowHandle::AndroidNdk(h) = handle.as_raw() else { return false };
    let native = h.a_native_window.as_ptr();
    // In the S8 format comparison both trials make the same geometry call
    // with the current dimensions. Only the requested RGBX/RGBA format varies.
    static PROBE_FORMAT: OnceLock<Option<i32>> = OnceLock::new();
    if let Some(format) = *PROBE_FORMAT.get_or_init(|| {
        match super::gpu::android_property("debug.rabbithole.pixelfmt").as_deref() {
            Some("rgbx") => Some(FORMAT_RGBX_8888),
            Some("rgba") => Some(FORMAT_RGBA_8888),
            _ => None,
        }
    }) {
        // SAFETY: the live window was just resized to these dimensions. The
        // caller checked that both fit in i32; the probe writes opaque pixels.
        let result = unsafe { ANativeWindow_setBuffersGeometry(native, full.0 as i32, full.1 as i32, format) };
        if result != 0 {
            log::warn!("pixel-stage geometry format={format} error={result}");
            return false;
        }
    }
    let mut buf = NativeBuffer { width: 0, height: 0, stride: 0, format: 0, bits: std::ptr::null_mut(), reserved: [0; 6] };
    let st = scrollstats::start();
    // SAFETY: `native` is the live window of this app (the handle borrow
    // outlives the call); `buf` is a valid out structure.
    let locked = unsafe { ANativeWindow_lock(native, &mut buf, std::ptr::null_mut()) };
    scrollstats::end(Stat::UiLockUs, st);
    if locked != 0 {
        return false;
    }
    let probe = probe_position();
    let mut sampled = false;
    let st = scrollstats::start();
    let ok = buf.bits as usize % 4 == 0
        && matches!(buf.format, FORMAT_RGBA_8888 | FORMAT_RGBX_8888)
        && buf.width as usize >= full.0
        && buf.height as usize >= full.1
        && buf.stride >= buf.width;
    if ok {
        let (fw, fh) = full;
        let bgs = swizzle(bg);
        let stride = buf.stride as usize;
        for y in 0..fh {
            // SAFETY: the locked buffer has `height` rows of `stride` 4-byte
            // pixels at `bits`, and `y < fh <= height`, `fw <= width <= stride`.
            let row = unsafe { std::slice::from_raw_parts_mut((buf.bits as *mut u32).add(y * stride), fw) };
            match y.checked_sub(origin.1).filter(|r| *r < ch) {
                Some(r) if origin.0 < fw => {
                    let n = cw.min(fw - origin.0);
                    row[..origin.0].fill(bgs);
                    for (d, &s) in row[origin.0..origin.0 + n].iter_mut().zip(&canvas[r * cw..r * cw + n]) {
                        *d = swizzle(s);
                    }
                    row[origin.0 + n..].fill(bgs);
                }
                _ => row.fill(bgs),
            }
        }
        if let Some((x, y)) = probe {
            if let (Some(cx), Some(cy)) = (x.checked_sub(origin.0), y.checked_sub(origin.1)) {
                if cy < ch && y < fh && x <= fw.saturating_sub(10) && fw >= 10 && cw >= 10 && cx <= cw - 10 {
                    let source = &canvas[cy * cw + cx..cy * cw + cx + 10];
                    let canvas_rgb = source.iter().map(|p| format!("{:06x}", p & 0x00ff_ffff)).collect::<Vec<_>>().join(",");
                    let native_rgb = (0..10).map(|dx| {
                        // SAFETY: this row and these columns were initialized
                        // above and the native buffer is still locked. Read
                        // actual mapped bytes independently of the copy loop.
                        let word = unsafe { (buf.bits as *const u32).add(y * stride + x + dx).read_volatile() };
                        let [r, g, b, _] = word.to_le_bytes();
                        format!("{r:02x}{g:02x}{b:02x}")
                    }).collect::<Vec<_>>().join(",");
                    log::info!("pixel-stage native x={x} y={y} canvas={canvas_rgb} native={native_rgb} format={} stride={} buffer={}x{} full={}x{} origin={},{} canvas_local={cx},{cy} canvas_size={cw}x{ch}",
                        buf.format, stride, buf.width, buf.height, fw, fh, origin.0, origin.1);
                    // The static control's visible video rectangle in the
                    // physical 1080 x 2220 surface. A checksum covers the
                    // whole plane in addition to the readable strip.
                    if origin.0 == 0 && origin.1 <= 522 && fw == 1080 && fh == 2220
                        && cw == 1080 && 1128 - origin.1 <= ch
                    {
                        let mut canvas_hash = 0xcbf29ce484222325;
                        let mut native_hash = canvas_hash;
                        let mut canvas_uncovered = canvas_hash;
                        let mut native_uncovered = canvas_hash;
                        for ry in 522..1128 {
                            let cr = (ry - origin.1) * cw;
                            for rx in 0..1080 {
                                let [_, r, g, b] = canvas[cr + rx].to_be_bytes();
                                let source = [r, g, b];
                                canvas_hash = hash_rgb(canvas_hash, source);
                                // SAFETY: the same successfully written, locked
                                // rows and validated stride as for the strip.
                                let mapped = unsafe { (buf.bits as *const u32).add(ry * stride + rx).read_volatile() };
                                let [r, g, b, _] = mapped.to_le_bytes();
                                native_hash = hash_rgb(native_hash, [r, g, b]);
                                // The S8 edge-panel handle overlays these last
                                // 15 columns on the lower 236 rows in screencap.
                                if rx < 1065 || ry < 892 {
                                    canvas_uncovered = hash_rgb(canvas_uncovered, source);
                                    native_uncovered = hash_rgb(native_uncovered, [r, g, b]);
                                }
                            }
                        }
                        log::info!("pixel-stage region x=0 y=522 width=1080 height=606 canvas_fnv={canvas_hash:016x} native_fnv={native_hash:016x} canvas_uncovered={canvas_uncovered:016x} native_uncovered={native_uncovered:016x}");
                    }
                    sampled = true;
                }
            }
        }
    }
    scrollstats::end(Stat::UiCopyUs, st);
    let st = scrollstats::start();
    // SAFETY: the window was locked above.
    let post = unsafe { ANativeWindow_unlockAndPost(native) };
    if sampled { log::info!("pixel-stage posted code={post}"); }
    scrollstats::end(Stat::UiPostUs, st);
    ok
}

#[cfg(test)]
mod tests {
    use super::swizzle;

    #[test]
    fn swizzle_orders_bytes_as_rgbx() {
        // 0x00RRGGBB in, bytes R G B 0xff in memory out.
        assert_eq!(swizzle(0x0011_2233).to_le_bytes(), [0x11, 0x22, 0x33, 0xff]);
    }
}
