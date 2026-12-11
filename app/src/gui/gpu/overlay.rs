//! Alpha of the overlays the UI paints over the page (scrollbar, toasts,
//! stats, popups, find bar, devtools).
//!
//! In GPU mode the page is not in the CPU canvas, so those overlays are
//! painted twice, with the page area first black and then white (see
//! `App::paint`). Source-over onto black gives the premultiplied colour
//! and onto white adds `255 * (1 - alpha)`, so `alpha = 255 - (white -
//! black)`: the same recovery `RasterForeground::from_backdrops` does for
//! layers. Cost: a second pass of the overlay drawing clipped to the page
//! area, plus one read of the page area of both canvases (rows that are
//! still pure black and pure white are skipped quickly).

use super::plan::IRect;

/// Write the alpha byte of the pixels of `black` inside `rect`, from the
/// matching pixels of `white` (both `width` pixels wide, 0x00RRGGBB).
/// Returns whether any pixel has ink (alpha above zero).
pub fn recover_alpha(black: &mut [u32], white: &[u32], width: usize, rect: IRect) -> bool {
    let mut any = false;
    if rect.is_empty() || width == 0 {
        return false;
    }
    let (x0, x1) = (rect.x as usize, (rect.right() as usize).min(width));
    for y in rect.y as usize..rect.bottom() as usize {
        let (Some(a), Some(b)) = (black.get_mut(y * width + x0..y * width + x1), white.get(y * width + x0..y * width + x1)) else { break };
        // Nothing painted over this row: transparent, alpha stays 0.
        if a.iter().all(|&p| p & 0xff_ffff == 0) && b.iter().all(|&p| p & 0xff_ffff == 0xff_ffff) {
            for p in a.iter_mut() {
                *p = 0;
            }
            continue;
        }
        for (p, &w) in a.iter_mut().zip(b) {
            let trans = ((w >> 8) & 255).saturating_sub((*p >> 8) & 255);
            let alpha = 255 - trans;
            any |= alpha != 0;
            *p = (*p & 0xff_ffff) | alpha << 24;
        }
    }
    any
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovers_premultiplied_alpha() {
        // 4x1: untouched, opaque red, 50% black, 50% white.
        let mut black = vec![0x000000, 0xff0000, 0x000000, 0x808080];
        let white = vec![0xffffff, 0xff0000, 0x808080, 0xffffff];
        let any = recover_alpha(&mut black, &white, 4, IRect::new(0, 0, 4, 1));
        assert!(any);
        assert_eq!(black[0] >> 24, 0);
        assert_eq!(black[1] >> 24, 255);
        assert_eq!(black[1] & 0xffffff, 0xff0000);
        assert_eq!(black[2] >> 24, 127);
        assert_eq!(black[3] >> 24, 128);
    }

    #[test]
    fn untouched_area_has_no_ink_and_other_rows_are_left_alone() {
        let mut black = vec![0u32; 6];
        black[5] = 0x123456;
        let white = vec![0xffffffu32; 6];
        // Only the first row is the area.
        assert!(!recover_alpha(&mut black, &white, 3, IRect::new(0, 0, 3, 1)));
        assert_eq!(black[5], 0x123456);
        assert_eq!(&black[..3], &[0, 0, 0]);
    }
}
