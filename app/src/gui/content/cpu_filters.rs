//! How much the CPU filters for one picture of the window. Boxes that filter what is shown below
//! them come from the page and from every document in its frames, each with a limit of its own;
//! the thread of the window does all of it, so they have one more together.

use rabbithole_engine::gfx::Rect;
use rabbithole_engine::layout::paint::MAX_LIVE_PIXELS;
use std::cell::Cell;

/// Of the page area's pixels: what a page alone may leave to the CPU
/// ([`super::tiled_layers::BoxFilter`]), and all of the area once more, for what is drawn again
/// under a frame that shows the page.
const AREAS: f64 = 2.5;
/// A small window has room for this at least.
const LEAST: u64 = 1 << 20;

rabbithole_tls::thread_local! {
    /// What is left for the picture being made; `None`: no limit (tests, a page's own thread).
    static LEFT: Cell<Option<u64>> = const { Cell::new(None) };
    static SPENT: Cell<Spent> = const { Cell::new(Spent { pixels: 0, refused: 0 }) };
}

/// Filtered on this thread since the picture began.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Spent {
    pub pixels: u64,
    /// Boxes there was no room for: they show what is below as it is.
    pub refused: u32,
}

/// A picture of the window being made on this thread.
pub(crate) struct Picture(());

/// Most pixels the CPU filters for a picture whose page lies in `area`.
pub(crate) fn most(area: Rect) -> u64 {
    ((area.w as f64 * area.h as f64 * AREAS) as u64).clamp(LEAST, MAX_LIVE_PIXELS)
}

pub(crate) fn picture(area: Rect) -> Picture {
    LEFT.set(Some(most(area)));
    SPENT.set(Spent::default());
    Picture(())
}

impl Drop for Picture {
    fn drop(&mut self) { LEFT.set(None); }
}

/// May a box of `pixels` be filtered? Counts it.
pub(crate) fn take(pixels: u64) -> bool {
    if LEFT.get().is_some_and(|left| left < pixels) {
        let spent = SPENT.get();
        SPENT.set(Spent { refused: spent.refused + 1, ..spent });
        return false;
    }
    count(pixels);
    true
}

/// Count `pixels` that are shown as they were filtered before, so that what comes after them has
/// the same room in every picture.
pub(crate) fn count(pixels: u64) {
    let spent = SPENT.get();
    SPENT.set(Spent { pixels: spent.pixels.saturating_add(pixels), ..spent });
    LEFT.set(LEFT.get().map(|left| left.saturating_sub(pixels)));
}

pub(crate) fn spent() -> Spent { SPENT.get() }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_has_room_for_so_much_and_the_next_for_as_much_again() {
        let area = Rect::new(0.0, 56.0, 1080.0, 2000.0);
        let whole = 1080 * 2000;
        for _ in 0..2 {
            let _picture = picture(area);
            assert!(take(whole) && take(whole) && !take(whole) && take(whole / 2) && !take(1));
            assert_eq!(spent(), Spent { pixels: most(area), refused: 2 });
        }
        assert!(take(u64::MAX), "not a picture");
        assert_eq!((most(Rect::new(0.0, 0.0, 9.0, 9.0)), most(Rect::new(0.0, 0.0, 3840.0, 2160.0))), (LEAST, MAX_LIVE_PIXELS));
    }
}
