//! `filter` groups of content that is painted twice.

use super::*;
use std::cell::{Cell, RefCell};

/// The most a memory of groups holds, in bytes of pixels.
const REMEMBERED_BYTES: usize = 24 << 20;

/// Everything the pixels of a group follow from.
struct Group {
    bounds: Rect,
    filters: Vec<rabbithole_style::FilterOp>,
    svg: Option<std::sync::Arc<crate::filter::UrlFilters>>,
    items: Vec<DisplayItem>,
    place: Place,
}

/// Where a group's buffer is and how items get there.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Place {
    /// The buffer on the canvas (left, top, width, height).
    pub buffer: (i32, i32, usize, usize),
    pub origin: (i32, i32),
    pub transform: Matrix,
    pub offset: (f32, f32),
    pub fixed_origin: (f32, f32),
}

rabbithole_tls::thread_local! {
    static REMEMBERED: RefCell<Option<Vec<(Group, Vec<u8>)>>> = const { RefCell::new(None) };
    static COUNTS: Cell<(u32, u32)> = const { Cell::new((0, 0)) };
}

/// `filter` groups worked out on this thread so far, and those taken from the
/// first of two paintings (diagnostics and tests).
pub fn filters_painted() -> (u32, u32) {
    COUNTS.with(|c| c.get())
}

/// Run `paint`, which paints the same content twice (over white and over
/// black, for its transparency): what a filter gives does not depend on what
/// is below it, so the second time takes it from the first. Nothing is kept
/// afterwards.
pub fn painting_twice<R>(paint: impl FnOnce() -> R) -> R {
    struct Restore(Option<Vec<(Group, Vec<u8>)>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            REMEMBERED.with(|r| *r.borrow_mut() = self.0.take());
        }
    }
    let _restore = Restore(REMEMBERED.with(|r| r.borrow_mut().replace(Vec::new())));
    paint()
}

/// The pixels of an equal group painted before, which are given only once.
pub(super) fn remembered(bounds: Rect, filters: &[rabbithole_style::FilterOp], svg: Option<&std::sync::Arc<crate::filter::UrlFilters>>, items: &[DisplayItem], place: &Place) -> Option<Vec<u8>> {
    REMEMBERED.with(|r| {
        let mut r = r.borrow_mut();
        let list = r.as_mut()?;
        let at = list.iter().position(|(g, _)| {
            g.place == *place && g.bounds == bounds && g.filters == filters && g.items.len() == items.len()
                && match (&g.svg, svg) {
                    (None, None) => true,
                    (Some(a), Some(b)) => std::sync::Arc::ptr_eq(a, b),
                    _ => false,
                }
                && g.items.iter().zip(items).all(|(a, b)| crate::damage::item_eq(a, b))
        })?;
        COUNTS.with(|c| c.set((c.get().0, c.get().1 + 1)));
        Some(list.swap_remove(at).1)
    })
}

/// Keep `rgba` for the next time, if there is one.
pub(super) fn remember(bounds: Rect, filters: &[rabbithole_style::FilterOp], svg: Option<&std::sync::Arc<crate::filter::UrlFilters>>, items: &[DisplayItem], place: &Place, rgba: &[u8]) {
    COUNTS.with(|c| c.set((c.get().0 + 1, c.get().1)));
    REMEMBERED.with(|r| {
        let mut r = r.borrow_mut();
        let Some(list) = r.as_mut() else { return };
        if list.iter().map(|(_, p)| p.len()).sum::<usize>() + rgba.len() > REMEMBERED_BYTES {
            return;
        }
        let group = Group { bounds, filters: filters.to_vec(), svg: svg.cloned(), items: items.to_vec(), place: *place };
        list.push((group, rgba.to_vec()));
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rabbithole_style::FilterOp;
    use DisplayItem as D;

    fn picture(w: u32, h: u32, alpha: u8) -> std::sync::Arc<rabbithole_gfx::Image> {
        let rgba = (0..w * h).flat_map(|i| [(i * 7) as u8, (i * 13 / 3) as u8, (i / 5) as u8, if i % 11 == 0 { 0 } else { alpha }]).collect();
        std::sync::Arc::new(rabbithole_gfx::Image::new(w, h, rgba))
    }

    fn shadows() -> Vec<FilterOp> {
        let of = |y, blur, a| FilterOp::DropShadow { x: 0.0, y, blur, color: Color::rgba(0, 0, 0, a), current: false };
        vec![of(10.0, 8.0, 10), of(4.0, 3.0, 26)]
    }

    /// A dialog: shadows, its opaque box, pictures, text, lines and a layer, some of them over its edges.
    fn dialog(box_radius: f32) -> Vec<D> {
        let r = Rect::new(10.3, 12.7, 150.4, 120.2);
        let radii = [(12.0, 12.0); 4];
        let pic = picture(57, 41, 200);
        vec![
            D::BoxShadow { rect: r, radii, offset: (0.0, 3.0), blur: 9.0, spread: 1.0, color: Color::rgba(0, 0, 0, 60), inset: false },
            D::Rect { rect: r, color: Color::rgb(250, 251, 252), radius: box_radius },
            D::PushClip(r),
            D::ImageTiled { image: pic.clone(), area: r, origin: Point { x: 4.0, y: 9.0 }, tile: (38.5, 27.25), repeat_x: true, repeat_y: true, opacity: 0.8, zoom: 1.0, pixelated: false },
            D::PopClip,
            D::Image { rect: Rect::new(3.6, 80.2, 60.3, 44.9), src: Rect::new(0.0, 0.0, 57.0, 41.0), image: pic, opacity: 1.0, zoom: 1.0, pixelated: false },
            D::PushClipRounded(Rect::new(100.0, 100.0, 80.0, 50.0), radii),
            D::Rect { rect: Rect::new(90.0, 90.0, 90.0, 60.0), color: Color::rgba(200, 30, 60, 128), radius: 0.0 },
            D::PopClip,
            D::PushLayer(Rect::new(0.0, 60.0, 200.0, 30.0)),
            D::Rect { rect: Rect::new(0.5, 60.5, 180.0, 20.0), color: Color::rgb(20, 90, 200), radius: 6.0 },
            D::PopLayer(0.4),
            D::Line { x0: 0.0, y0: 50.5, x1: 190.0, y1: 50.5, width: 1.3, color: Color::rgba(0, 0, 0, 200), style: TextDecorationStyle::Solid },
            D::Border { rect: r, widths: [1.5; 4], colors: [Color::rgba(9, 90, 9, 180); 4], styles: [BorderStyle::Solid; 4], radii },
        ]
    }

    fn list(items: Vec<D>, filters: Vec<FilterOp>) -> DisplayList {
        let mut l = DisplayList::default();
        l.items.push(D::Rect { rect: Rect::new(0.0, 0.0, 200.0, 70.0), color: Color::rgb(120, 200, 90), radius: 0.0 });
        l.items.push(D::Filtered { bounds: Rect::new(-20.0, -20.0, 230.0, 200.0), filters, items, svg: None });
        l
    }

    fn canvas(l: &DisplayList, scale: f32, backdrop: Color, scroll: (f32, f32), origin: (i32, i32)) -> Canvas {
        let mut c = Canvas::new((200.0 * scale) as u32, (170.0 * scale) as u32);
        c.clear(backdrop);
        c.origin = origin;
        if scale != 1.0 || origin != (0, 0) {
            c.push_surface_transform([scale, 0.0, 0.0, scale, 0.0, 0.0]);
        }
        paint(l, &mut c, &FontContext::new(), scroll.0, scroll.1);
        c
    }

    fn counted<R>(f: impl FnOnce() -> R) -> (R, (u32, u32)) {
        COUNTS.with(|c| c.set((0, 0)));
        let r = f();
        (r, filters_painted())
    }

    const BOTH: [Color; 2] = [Color::WHITE, Color::BLACK];

    #[test]
    fn the_second_painting_takes_the_group_from_the_first() {
        let nested = {
            let mut items = dialog(8.0);
            items.push(D::Filtered { bounds: Rect::new(0.0, 30.0, 90.0, 60.0), filters: vec![FilterOp::Blur(4.0)], items: dialog(0.0), svg: None });
            items
        };
        let filters = [shadows(), vec![FilterOp::Blur(2.0)], vec![FilterOp::Brightness(0.7), FilterOp::Opacity(0.6)], vec![FilterOp::Blur(30.0)]];
        for (items, inner) in [(dialog(0.0), 0), (dialog(14.0), 0), (nested, 1)] {
            for filters in &filters {
                let l = list(items.clone(), filters.clone());
                for scale in [1.0, 1.25, 2.0, 2.625, 3.0] {
                    for (scroll, origin) in [((0.0, 0.0), (0, 0)), ((3.4, 21.7), (0, 0)), ((0.0, 0.0), (64, 37))] {
                        let both = || BOTH.map(|b| canvas(&l, scale, b, scroll, origin).data);
                        let (slow, whole) = counted(both);
                        let (fast, counts) = counted(|| painting_twice(both));
                        assert!(slow == fast, "{filters:?} scale {scale} scroll {scroll:?} origin {origin:?}");
                        assert!(slow[0] != slow[1], "the page shows through");
                        // (A group inside another is painted over white and over black, too.)
                        assert_eq!(whole, (2 + 4 * inner, 0), "{filters:?} scale {scale}");
                        assert_eq!(counts, (1 + inner, 1 + inner), "{filters:?} scale {scale}");
                    }
                }
            }
        }
    }

    #[test]
    fn what_is_not_the_same_is_worked_out() {
        let l = list(dialog(8.0), shadows());
        let at = |l: &DisplayList, scale, scroll, origin| canvas(l, scale, Color::BLACK, scroll, origin).data;
        let same = ((0.0, 0.0), (0, 0));
        let after = |f: &dyn Fn() -> Vec<u32>| {
            let alone = f();
            let ((_, second), counts) = counted(|| painting_twice(|| (at(&l, 2.0, same.0, same.1), f())));
            assert!(alone == second);
            counts
        };
        assert_eq!(after(&|| at(&l, 2.0, same.0, same.1)), (1, 1));
        assert_eq!(after(&|| at(&l, 2.0, (0.0, 7.0), same.1)), (2, 0), "scrolled");
        assert_eq!(after(&|| at(&l, 2.0, same.0, (64, 0))), (2, 0), "another tile");
        assert_eq!(after(&|| at(&l, 2.5, same.0, same.1)), (2, 0), "another scale");
        let mut other = dialog(8.0);
        if let D::Line { color, .. } = &mut other[12] { color.r = 1 } else { panic!() }
        assert_eq!(after(&|| at(&list(other.clone(), shadows()), 2.0, same.0, same.1)), (2, 0), "another color");
        assert_eq!(after(&|| at(&list(dialog(8.0), vec![FilterOp::Blur(2.0)]), 2.0, same.0, same.1)), (2, 0), "another filter");
        // (An equal picture that is another one may have changed since.)
        assert_eq!(after(&|| at(&list(dialog(8.0), shadows()), 2.0, same.0, same.1)), (2, 0), "another picture");
    }

    #[test]
    fn nothing_is_remembered_afterwards() {
        let l = list(dialog(8.0), shadows());
        let once = || canvas(&l, 1.0, Color::WHITE, (0.0, 0.0), (0, 0)).data;
        painting_twice(once);
        assert_eq!(counted(once).1, (1, 0));
        assert_eq!(counted(|| painting_twice(once)).1, (1, 0));
        // It is given once: a third painting works it out.
        assert_eq!(counted(|| painting_twice(|| [once(), once(), once()])).1, (2, 1));
        let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| painting_twice(|| { once(); panic!("stop") })));
        assert!(stopped.is_err());
        assert_eq!(counted(once).1, (1, 0));
        assert!(REMEMBERED.with(|r| r.borrow().is_none()));
    }
}
