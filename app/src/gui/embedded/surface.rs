//! Browser-only pixel ownership. A child can replace only the parent's
//! marker within the clipped content box. Input uses exactly the pixels
//! copied, so an overlaid foreground or an occluded sibling wins hit tests.

use rabbithole_engine::{RemoteAnchor, gfx::{Canvas, Rect}};

/// Locate the subframe and its clip on the same pixel grid as the
/// owner's raster. A fixed subframe is still confined to the owner.
pub(super) fn placement(rect: Rect, clip: Rect, anchor: RemoteAnchor, parent: (f32, f32), scroll: (f32, f32),
    parent_clip: Rect, scale: f32, baked_at: Option<(f32, f32)>) -> ((f32, f32), Rect)
{
    // A flattened marker keeps its painted offset until the next raster.
    let delta = anchor.offset(baked_at.unwrap_or(scroll));
    let offset = (scroll.0 - delta.0, scroll.1 - delta.1);
    let x = parent.0 + ((rect.x - offset.0) * scale).round();
    let y = parent.1 + ((rect.y - offset.1) * scale).round();
    let visible = Rect::new(x + (clip.x - rect.x) * scale, y + (clip.y - rect.y) * scale, clip.w * scale, clip.h * scale);
    ((x, y), visible.intersect(&parent_clip))
}

#[derive(Default)]
pub(super) struct Surface {
    width: usize,
    height: usize,
    ownership: Vec<u8>,
}

impl Surface {
    pub(super) fn reset(&mut self, canvas: &Canvas) -> bool {
        let Some(len) = (canvas.width as usize).checked_mul(canvas.height as usize) else { return false };
        if len == 0 || len > 16 * 1024 * 1024 || len > canvas.data.len() { return false; }
        self.width = canvas.width as usize;
        self.height = canvas.height as usize;
        self.ownership.clear();
        self.ownership.resize(len, 0);
        true
    }

    pub(super) fn hit(&self, x: f32, y: f32) -> Option<u8> {
        if !(0.0..self.width as f32).contains(&x) || !(0.0..self.height as f32).contains(&y) {
            return None;
        }
        self.ownership.get(y as usize * self.width + x as usize).copied()
    }

    /// Every pixel touched by an overlay must belong to the same layer,
    /// including pixels under the text and the edges of the rectangle.
    pub(super) fn owns(&self, token: u8, rect: Rect) -> bool {
        if token == 0 || ![rect.x, rect.y, rect.w, rect.h].iter().all(|v| v.is_finite())
            || rect.is_empty() || rect.x < 0.0 || rect.y < 0.0
            || rect.right() > self.width as f32 || rect.bottom() > self.height as f32 {
            return false;
        }
        let (x, y) = (rect.x.floor() as usize, rect.y.floor() as usize);
        let (right, bottom) = (rect.right().ceil() as usize, rect.bottom().ceil() as usize);
        x < right && y < bottom && (y..bottom).all(|row| {
            let at = row * self.width;
            self.ownership[at + x..at + right].iter().all(|&owner| owner == token)
        })
    }

    pub(super) fn bytes(&self) -> usize { self.ownership.capacity() }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn put(
        &mut self, dst: &mut Canvas, src: &Canvas, origin: (f32, f32), clip: Rect,
        marker: u32, owner: u8, token: u8,
    ) -> bool {
        if token == 0 || token == owner || self.width != dst.width as usize || self.height != dst.height as usize
            || ![origin.0, origin.1, clip.x, clip.y, clip.w, clip.h].iter().all(|f| f.is_finite())
            || clip.is_empty() || src.width == 0 || src.height == 0 {
            return false;
        }
        let (x, y) = (origin.0.round() as i64, origin.1.round() as i64);
        let x0 = (clip.x.ceil() as i64).max(x).max(0);
        let y0 = (clip.y.ceil() as i64).max(y).max(0);
        let x1 = (clip.right().floor() as i64).min(x.saturating_add(i64::from(src.width))).min(self.width as i64);
        let y1 = (clip.bottom().floor() as i64).min(y.saturating_add(i64::from(src.height))).min(self.height as i64);
        if x1 <= x0 || y1 <= y0 { return false; }
        let mut any = false;
        for dy in y0..y1 {
            let at = dy as usize * self.width + x0 as usize;
            let source = (dy - y) as usize * src.width as usize + (x0 - x) as usize;
            let len = (x1 - x0) as usize;
            let pixels = &mut dst.data[at..at + len];
            let tags = &mut self.ownership[at..at + len];
            let row = &src.data[source..source + len];
            for i in 0..len {
                if tags[i] == owner && pixels[i] & 0x00ff_ffff == marker {
                    pixels[i] = row[i];
                    tags[i] = token;
                    any = true;
                }
            }
        }
        any
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rabbithole_engine::gfx::Color;

    fn fill(width: u32, height: u32, color: u32) -> Canvas {
        let mut canvas = Canvas::new(width, height);
        canvas.clear(Color::from_u32(color));
        canvas
    }

    #[test]
    fn popup_needs_every_pixel_including_fractional_edges() {
        let mut map = Surface::default();
        assert!(map.reset(&fill(8, 8, 0)));
        map.ownership.fill(1);
        map.ownership[3 * 8 + 4] = 2;
        assert!(map.owns(1, Rect::new(0.0, 0.0, 4.0, 8.0)));
        assert!(!map.owns(1, Rect::new(0.0, 0.0, 4.1, 8.0)));
        assert!(!map.owns(1, Rect::new(0.0, 0.0, 8.0, 8.0)));
        assert!(!map.owns(1, Rect::new(0.0, 0.0, f32::NAN, 1.0)));
        assert!(!map.owns(1, Rect::new(-1.0, 0.0, 3.0, 3.0)));
        assert!(!map.owns(0, Rect::new(1.0, 1.0, 3.0, 3.0)));
    }

    #[test]
    fn sticky_placement_moves_its_clip_inside_the_parent_and_releases_at_the_edge() {
        use rabbithole_engine::layout::display_list::StickyAnchor;
        let parent = (10., 14.);
        let bounds = Rect::new(10., 14., 640., 800.);
        let rect = Rect::new(16., 40., 100., 80.);
        let clip = Rect::new(19., 41., 60., 55.);
        let anchor = RemoteAnchor::Sticky(StickyAnchor {
            border: rect, margin: rect, container: Rect::new(0., 0., 600., 700.),
            viewport: (320., 400.), inset: [Some(8.), None, None, Some(4.)],
        });
        for (scroll, point) in [((0., 0.), (42., 94.)), ((20., 45.), (18., 30.)), ((85., 616.), (18., 22.))] {
            let (origin, visible) = placement(rect, clip, anchor, parent, scroll, bounds, 2., None);
            assert_eq!(origin, point);
            assert_eq!(visible, Rect::new(point.0 + 6., point.1 + 2., 120., 110.));
        }
        assert!(placement(rect, clip, anchor, parent, (0., 710.), bounds, 2., None).1.is_empty());
    }

    #[test]
    fn fixed_child_stays_clipped_and_only_receives_input_on_its_own_pixels() {
        let parent = (2.0, 1.0);
        let bounds = Rect::new(2.0, 1.0, 9.0, 8.0);
        let rect = Rect::new(0.0, 3.0, 8.0, 3.0);
        let clip = Rect::new(1.0, 3.0, 7.0, 3.0);
        let mut raster = fill(14, 11, 0xbbaa33);
        raster.data[7 * 14 + 6] = 0xff1155;
        let child = fill(12, 5, 0x778899);
        let mut surface = Surface::default();
        use RemoteAnchor::{Document, Viewport};
        for (anchor, scroll, expected) in [(Viewport, 0.0, 6), (Viewport, 2.0, 6), (Document, 2.0, 3)] {
            let (origin, visible) = placement(rect, clip, anchor, parent, (0.0, scroll), bounds, 1.5, None);
            assert_eq!(origin, (2.0, expected as f32));
            let mut dst = fill(14, 11, 0);
            dst.data.copy_from_slice(&raster.data);
            assert!(surface.reset(&dst));
            assert!(surface.put(&mut dst, &child, origin, visible, 0xbbaa33, 0, 1));
            for y in 0..11 {
                for x in 0..14 {
                    let covered = (4..11).contains(&x) && (expected..(expected + 4).min(9)).contains(&y) && (x, y) != (6, 7);
                    assert_eq!(surface.hit(x as f32, y as f32), Some(u8::from(covered)));
                    let at = y * 14 + x;
                    assert_eq!(dst.data[at], if covered { 0x778899 } else { raster.data[at] });
                }
            }
        }
    }

    #[test]
    fn flattened_anchor_follows_the_shifted_raster_until_repainted() {
        let rect = Rect::new(12.0, 20.0, 80.0, 30.0);
        let bounds = Rect::new(2.0, 5.0, 150.0, 90.0);
        let locate = |at| placement(rect, rect, RemoteAnchor::Viewport, (2., 5.), (9., 64.), bounds, 1., at);
        assert_eq!(locate(Some((4., 40.))), ((9., 1.), Rect::new(9., 5., 80., 26.)));
        assert_eq!(locate(Some((9., 64.))), locate(None));
        assert_eq!(locate(None), ((14., 25.), Rect::new(14., 25., 80., 30.)));
    }

    #[test]
    fn clipped_surface_preserves_foreground_and_excludes_chrome_from_input() {
        let mut dst = fill(9, 7, 0xbbaa33);
        dst.data[3 * 9 + 1] = 0xff1155;
        let src = fill(5, 5, 0x778899);
        let mut map = Surface::default();
        assert!(map.reset(&dst));
        assert!(map.put(&mut dst, &src, (-2.0, 0.0), Rect::new(0.0, 2.0, 7.0, 3.0), 0xbbaa33, 0, 1));
        for y in 0..7 {
            for x in 0..9 {
                let overlay = (x, y) == (1, 3);
                let covered = x < 3 && (2..5).contains(&y) && !overlay;
                assert_eq!(map.hit(x as f32, y as f32), Some(u8::from(covered)));
                assert_eq!(dst.data[y * 9 + x], if overlay { 0xff1155 } else if covered { 0x778899 } else { 0xbbaa33 });
            }
        }
        assert_eq!(map.hit(f32::NAN, 1.0), None);
        assert_eq!(map.hit(-0.2, 1.0), None);
        assert_eq!(map.hit(9.0, 1.0), None);
    }

    #[test]
    fn nested_and_sibling_layers_cannot_escape_their_owner_even_with_equal_markers() {
        let mut dst = fill(4, 4, 99);
        let same = fill(4, 4, 99);
        let red = fill(4, 4, 0xff0000);
        let mut map = Surface::default();
        assert!(map.reset(&dst));
        let full = Rect::new(0.0, 0.0, 4.0, 4.0);
        assert!(map.put(&mut dst, &same, (0.0, 0.0), Rect::new(1.0, 1.0, 2.0, 2.0), 99, 0, 1));
        assert!(map.put(&mut dst, &red, (0.0, 0.0), full, 99, 1, 2));
        assert_eq!(map.ownership.iter().filter(|&&v| v == 2).count(), 4);
        assert!(!map.put(&mut dst, &same, (0.0, 0.0), full, 0xff0000, 0, 3));
        assert!(!map.put(&mut dst, &same, (f32::INFINITY, 0.0), full, 99, 0, 3));
        assert!(!map.put(&mut dst, &same, (f32::MAX, 0.0), full, 99, 0, 3));
        assert!(map.reset(&dst));
        assert_eq!(map.hit(1.0, 1.0), Some(0));
    }
}
