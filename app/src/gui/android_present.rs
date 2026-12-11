//! Android: write the composed window into the `ANativeWindow` buffer in one
//! pass. softbuffer's Android backend allocates and zeroes a window-sized
//! `Vec` per frame, then swaps channels byte by byte on present; at phone
//! resolutions that costs more than composing the page. Here the canvas rows
//! are swizzled straight into the locked buffer (`libandroid`, linked by the
//! NDK like `liblog`).

use std::ffi::c_void;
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

/// Copy the `cw x ch` canvas to (`origin`) of the `full`-sized window surface,
/// `bg` elsewhere, and post it. Returns false when the surface cannot be
/// locked or has another format (the caller then uses softbuffer).
pub fn present(window: &Window, canvas: &[u32], cw: usize, ch: usize, full: (usize, usize), origin: (usize, usize), bg: u32) -> bool {
    let Ok(handle) = window.window_handle() else { return false };
    let RawWindowHandle::AndroidNdk(h) = handle.as_raw() else { return false };
    let native = h.a_native_window.as_ptr();
    let mut buf = NativeBuffer { width: 0, height: 0, stride: 0, format: 0, bits: std::ptr::null_mut(), reserved: [0; 6] };
    let st = scrollstats::start();
    // SAFETY: `native` is the live window of this app (the handle borrow
    // outlives the call); `buf` is a valid out structure.
    let locked = unsafe { ANativeWindow_lock(native, &mut buf, std::ptr::null_mut()) };
    scrollstats::end(Stat::UiLockUs, st);
    if locked != 0 {
        return false;
    }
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
    }
    scrollstats::end(Stat::UiCopyUs, st);
    let st = scrollstats::start();
    // SAFETY: the window was locked above.
    unsafe { ANativeWindow_unlockAndPost(native) };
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
