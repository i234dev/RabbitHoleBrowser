//! `RasterFonts` against the `FontContext` it was prepared from.

use crate::{Canvas, Color, Family, FontContext, RasterFonts, TextRaster};

const TEXTS: [&str; 9] = [
    "Hello, world",
    "office ffi fl affluent",
    "a\tb\tc",
    "\u{202E}abc\u{202C} \u{5d0}\u{5d1}\u{5d2} (x)",
    "\u{627}\u{644}\u{639}\u{631}\u{628}\u{64a}\u{629} 123",
    "\u{4e2d}\u{6587} fallback \u{1F600} smile",
    "e\u{301} a\u{308} AV To Ty",
    "Small Caps and ligatures: Office",
    "",
];

fn prepared(fc: &FontContext, fonts: &[crate::FontId]) -> RasterFonts {
    let mut b = fc.raster_fonts_builder();
    for &f in fonts {
        for t in TEXTS {
            for ls in [0.0f32, 0.5, -1.0] {
                b.add_text(f, t, ls);
                for (run, _) in crate::text_runs(t, true) {
                    b.add_text(f, &run, ls);
                }
            }
        }
    }
    b.finish()
}

fn draw(fonts: &dyn TextRaster, ids: &[crate::FontId], scale: f32) -> Canvas {
    let mut c = Canvas::new(700, 700);
    c.clear(Color::WHITE);
    c.push_transform([scale, 0.0, 0.0, scale, 0.0, 0.0]);
    let mut y = 14.0;
    for &f in ids {
        for t in TEXTS {
            for (ls, sc, ob) in [(0.0f32, false, false), (0.5, false, false), (-1.0, true, true)] {
                c.draw_text_ext(fonts, f, 13.0, t, 4.0 + y * 0.31, y, Color::rgb(20, 30, 60), ls, sc, ob);
                y += 11.0;
            }
            c.draw_text_shadow(fonts, f, 13.0, t, 90.0, y, 0.0, Color::rgba(200, 0, 0, 200), 3.0);
            y += 9.0;
        }
    }
    c.pop_transform();
    c
}

#[test]
fn raster_fonts_draw_like_the_context() {
    let fc = FontContext::new();
    let ids = [fc.select(Family::Sans, 400, false), fc.select(Family::Serif, 700, true)];
    let rf = prepared(&fc, &ids);
    for scale in [1.0f32, 1.5, 2.625, 3.0] {
        let a = draw(&fc, &ids, scale);
        let b = draw(&rf, &ids, scale);
        assert!(a.data == b.data, "scale {scale}: pixels differ");
        assert!(a.data.iter().any(|&p| p != 0xffffff));
    }
    assert_eq!(rf.misses(), 0);
}

#[test]
fn unprepared_text_is_counted_and_still_drawn() {
    let fc = FontContext::new();
    let f = fc.select(Family::Sans, 400, false);
    let rf = fc.raster_fonts_builder().finish();
    assert_eq!(rf.misses(), 0);
    let g = rf.shape(f, 16.0, "abc", 0.0);
    assert_eq!(g.len(), 3);
    assert_eq!(rf.misses(), 1);
    assert!(g.windows(2).all(|w| w[1].x > w[0].x));
}

#[test]
fn bitmaps_held_by_a_job_survive_trim_memory() {
    let fc = FontContext::new();
    let f = fc.select(Family::Sans, 400, false);
    let rf = prepared(&fc, &[f]);
    let g = rf.shape(f, 16.0, "Hello", 0.0)[1].glyph;
    let held = rf.rasterize_subpixel(f, g, 16.0, 2);
    let copy = held.coverage.clone();
    fc.trim_memory();
    assert_eq!(held.coverage, copy);
    // A job still rasterizing after the trim fills the store again.
    let again = rf.rasterize_subpixel(f, g, 16.0, 2);
    assert_eq!(again.coverage, copy);
    assert!(!std::sync::Arc::ptr_eq(&held, &again));
}

#[test]
fn raster_fonts_rasterize_from_many_threads() {
    let fc = FontContext::new();
    let f = fc.select(Family::Sans, 400, false);
    let rf = prepared(&fc, &[f]);
    let reference: Vec<Vec<u8>> = (0..60u16).map(|g| fc.rasterize_subpixel(f, g, 15.0, (g % 4) as u8).coverage.clone()).collect();
    fc.trim_memory();
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                for _ in 0..3 {
                    for g in 0..60u16 {
                        assert_eq!(rf.rasterize_subpixel(f, g, 15.0, (g % 4) as u8).coverage, reference[g as usize]);
                    }
                }
            });
        }
    });
}

#[test]
fn raster_fonts_are_send_and_sync() {
    fn check<T: Send + Sync>() {}
    check::<RasterFonts>();
}

#[test]
fn glyphs_align_when_the_layer_starts_half_a_pixel_below_the_baseline() {
    let fc = FontContext::new();
    let font = fc.select(Family::Sans, 400, false);
    let render = |height, y, oblique| {
        let mut c = Canvas::new(100, height);
        c.clear(Color::WHITE);
        c.draw_text_ext(&fc, font, 32.0, "gyp", 10.0, y, Color::BLACK, 0.0, false, oblique);
        c
    };
    for oblique in [false, true] {
        let full = render(48, 31.5, oblique);
        let clipped = render(16, -0.5, oblique);
        let expected = &full.data[32 * 100..];
        assert!(expected.iter().any(|&p| p != full.data[0]));
        assert!(expected == clipped.data, "different descenders with oblique={oblique}");
        let scrolled = render(48, 31.5 - 1.0 / 16384.0, oblique);
        assert!(full.data == scrolled.data, "fractional scale moved glyphs with oblique={oblique}");
        assert!(full.data != render(48, 31.48, oblique).data);
    }
}

#[test]
fn widths_and_plain_runs_are_those_of_the_shaped_glyphs() {
    let fc = FontContext::new();
    for f in [fc.select(Family::Sans, 400, false), fc.select(Family::Serif, 700, true), fc.select(Family::Mono, 400, false)] {
        for t in TEXTS.iter().copied().chain(["plain words, To AV (x) ~", " ", "a\u{7f}b", "x\ny"]) {
            for size in [11.0f32, 13.3, 16.0, 40.7] {
                let end = fc.shape(f, size, t, 0.0).last().map_or(0.0, |g| g.x + g.advance);
                assert_eq!(fc.measure(f, size, t).to_bits(), end.to_bits(), "{t:?} at {size}");
            }
            // (An explicit direction looks at every character.)
            if t.bytes().all(|b| (0x20..0x7F).contains(&b)) && !t.is_empty() {
                let plain: Vec<_> = fc.shape(f, 13.3, t, 0.0).iter().map(|g| (g.font, g.glyph, g.x.to_bits(), g.byte_index)).collect();
                let slow: Vec<_> = fc.shape(f, 13.3, &format!("\u{202D}{t}"), 0.0).iter().map(|g| (g.font, g.glyph, g.x.to_bits(), g.byte_index - 3)).collect();
                assert_eq!(plain, slow, "{t:?}");
            }
        }
    }
}
