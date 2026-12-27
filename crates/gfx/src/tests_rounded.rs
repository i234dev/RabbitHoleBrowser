//! Rounded boxes painted by their straight rows, clips that need no mask and
//! shadows that are kept give the pixels of the plain way.

use crate::canvas::{Canvas, Color, ColorStop, Paint, Point, Rect};
use crate::image::Image;
use crate::paint::Shader;
use crate::raster::RoundedBox;

struct Random(u32);

impl Random {
    fn upto(&mut self, n: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 % n
    }
    /// Whole, quarter or odd fractions.
    fn length(&mut self, n: u32) -> f32 {
        let whole = self.upto(n) as f32;
        whole + [0.0, 0.0, 0.25, 0.5, 0.37][self.upto(5) as usize]
    }
    fn color(&mut self) -> Color {
        let a = [255, 255, 128, 1, 254][self.upto(5) as usize];
        Color { r: self.upto(256) as u8, g: self.upto(256) as u8, b: self.upto(256) as u8, a }
    }
    fn rect(&mut self) -> Rect {
        Rect::new(self.length(90) - 30.0, self.length(90) - 30.0, self.length(150) + 0.5, self.length(150) + 0.5)
    }
    fn radii(&mut self) -> [(f32, f32); 4] {
        let one = (self.length(40), self.length(40));
        if self.upto(2) == 0 { [one; 4] } else { std::array::from_fn(|_| (self.length(30), if self.upto(4) == 0 { 0.0 } else { self.length(30) })) }
    }
    fn paint(&mut self) -> Paint {
        let stops = vec![ColorStop { offset: 0.0, color: self.color() }, ColorStop { offset: 0.4, color: self.color() }, ColorStop { offset: 1.0, color: self.color() }];
        match self.upto(4) {
            0 => Paint::Linear { start: Point::new(3.0, 5.0), end: Point::new(3.0, 90.0), stops, repeat: self.upto(2) == 0 },
            1 => Paint::Linear { start: Point::new(3.0, 5.0), end: Point::new(80.0, 40.0), stops, repeat: false },
            _ => Paint::Solid(self.color()),
        }
    }
}

fn page() -> Canvas {
    let mut c = Canvas::new(110, 100);
    for (i, p) in c.data.iter_mut().enumerate() {
        *p = (i as u32).wrapping_mul(2_654_435_761) >> 8;
    }
    c
}

#[test]
fn rounded_fills_give_the_pixels_of_a_whole_mask() {
    let mut r = Random(0x1234_5678);
    for round in 0..1500 {
        let (rect, radii, paint, clip) = (r.rect(), r.radii(), r.paint(), r.rect());
        let (mut new, mut old) = (page(), page());
        let kind = r.upto(3);
        for c in [&mut new, &mut old] {
            match kind {
                0 => {}
                1 => c.push_clip(clip),
                _ => c.push_clip_rounded(clip, [(9.0, 7.0); 4]),
            }
        }
        new.fill_rounded_rect_radii(rect, radii, &paint);
        let shape = RoundedBox::new(rect, radii);
        if shape.is_plain() && matches!(paint, Paint::Solid(_)) {
            continue;
        }
        let shader = Shader::on_surface(&paint, &crate::canvas::IDENTITY, (0, 0));
        old.fill_mask(&shape.mask(old.clip_bounds().tuple()), &shader);
        assert!(new.data == old.data, "round {round}: {rect:?} {radii:?} {paint:?} clip {kind} {clip:?}");
    }
}

#[test]
fn a_rounded_clip_around_everything_changes_no_pixel() {
    let mut r = Random(0x0BAD_F00D);
    let rgba: Vec<u8> = (0..40u32 * 30 * 4).map(|i| (i.wrapping_mul(2_654_435_761) >> 7) as u8 | if i % 4 == 3 && i % 3 > 0 { 0xFF } else { 0 }).collect();
    let image = Image::new(40, 30, rgba);
    let mut held = 0;
    for round in 0..1500 {
        // A small rectangular clip (a damaged area, a tile), then the box.
        let tile = Rect::new(r.length(80), r.length(70), r.length(30) + 1.0, r.length(30) + 1.0);
        let (rect, radii) = (Rect::new(r.length(40) - 30.0, r.length(40) - 30.0, r.length(90) + 60.0, r.length(90) + 60.0), r.radii());
        let (mut new, mut old) = (page(), page());
        new.push_clip(tile);
        old.push_clip(tile);
        new.push_clip_rounded(rect, radii);
        let shape = RoundedBox::new(rect, radii);
        if shape.is_plain() {
            old.push_clip(rect);
        } else {
            let mask = shape.mask(old.clip_bounds().tuple());
            old.push_mask_clip(mask);
        }
        held += (new.current_mask().is_none() && !new.clip_bounds().is_empty()) as u32;
        let (fill, paint, at, scaled, op) = (r.color(), r.paint(), r.rect(), r.rect(), if r.upto(2) == 0 { 1.0 } else { 0.6 });
        for c in [&mut new, &mut old] {
            c.fill_rect(at, fill);
            c.draw_image(&image, scaled, op);
            c.draw_image(&image, Rect::new(at.x.floor(), at.y.floor(), 40.0, 30.0), op);
            c.fill_rounded_rect_radii(scaled, [(12.0, 12.0); 4], &paint);
        }
        assert!(new.data == old.data, "round {round}: {rect:?} {radii:?} in {tile:?}");
    }
    assert!(held > 200, "{held}");
}

#[test]
fn shadows_painted_in_parts_are_those_of_the_whole() {
    let mut r = Random(0x5EED_0001);
    for round in 0..250 {
        let (rect, radii, color) = (r.rect(), r.radii(), r.color());
        let (offset, blur, spread, inset) = ((r.length(12) - 6.0, r.length(12) - 6.0), r.length(18), r.length(9) - 4.0, r.upto(2) == 0);
        // (On a thread of its own: the parts must not find its mask.)
        let whole = std::thread::spawn(move || {
            let mut whole = page();
            whole.draw_box_shadow(rect, radii, offset, blur, spread, color, inset);
            whole.data
        });
        let whole = whole.join().unwrap();
        let before = page();
        for _ in 0..4 {
            let (x, y, w, h) = (r.upto(100), r.upto(90), 1 + r.upto(40), 1 + r.upto(40));
            let mut part = page();
            part.push_clip(Rect::new(x as f32, y as f32, w as f32, h as f32));
            part.draw_box_shadow(rect, radii, offset, blur, spread, color, inset);
            for py in 0..100u32 {
                for px in 0..110u32 {
                    let i = (py * 110 + px) as usize;
                    let inside = px >= x && px < x + w && py >= y && py < y + h;
                    let expected = if inside { whole[i] } else { before.data[i] };
                    assert_eq!(part.data[i], expected, "round {round} at {px},{py}: {rect:?} {radii:?} {offset:?} blur {blur} spread {spread} inset {inset}");
                }
            }
        }
    }
}
