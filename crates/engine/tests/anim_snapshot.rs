//! The frame snapshot a paint holds (tiles work): animated pictures keep
//! the frame they showed when the paint began, however the animation clock
//! advances meanwhile, so no region of one paint can tear.
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport};
use std::time::{Duration, Instant};

fn gif(path: &std::path::Path, seed: u8) {
    use image::codecs::gif::{GifEncoder, Repeat};
    let mut bytes = Vec::new();
    {
        let mut enc = GifEncoder::new(&mut bytes);
        enc.set_repeat(Repeat::Infinite).unwrap();
        for i in 0..4u8 {
            let mut b = image::RgbaImage::new(60, 40);
            for p in b.pixels_mut() {
                *p = image::Rgba([seed.wrapping_add(i * 60), i * 40, 200, 255]);
            }
            enc.encode_frame(image::Frame::from_parts(b, 0, 0, image::Delay::from_numer_denom_ms(30, 1))).unwrap();
        }
    }
    std::fs::write(path, bytes).unwrap();
}

fn page_with(engine: &mut Engine, n: usize) -> (rabbithole_engine::Page, Vec<std::path::PathBuf>) {
    let mut html = String::from("<!doctype html><body style='margin:0'>");
    let mut files = Vec::new();
    for i in 0..n {
        let p = std::env::temp_dir().join(format!("rh-snap-{}-{i}.gif", std::process::id()));
        gif(&p, (i * 40) as u8);
        html += &format!("<img src='file://{}' width=60 height=40 style='display:block'>", p.display());
        files.push(p);
    }
    let page = engine.load_html(&html, Url::parse("file:///page.html").unwrap(), Viewport { width: 800.0, height: 600.0 });
    (page, files)
}

#[test]
fn a_paint_snapshot_holds_the_frame_while_ticks_advance_the_animation() {
    let mut engine = Engine::new_bundled_fonts_only();
    let (mut page, files) = page_with(&mut engine, 2);
    let _ = engine.tick(&mut page);
    rabbithole_engine::tiles::set_test_override(Some(false));
    assert!(engine.paint_snapshot(&page).is_none(), "off unless the tiles work is on");
    rabbithole_engine::tiles::set_test_override(Some(true));
    let imgs: Vec<_> = page.images.values().filter(|i| i.is_animated()).cloned().collect();
    assert_eq!(imgs.len(), 2);
    let snap = engine.paint_snapshot(&page).expect("on");
    assert_eq!(snap.len(), 2);
    let held: Vec<Vec<u8>> = imgs.iter().map(|i| i.pixels().to_vec()).collect();
    let start: Vec<usize> = imgs.iter().map(|i| i.current_frame()).collect();
    let t0 = Instant::now();
    while imgs.iter().zip(&start).all(|(i, s)| i.current_frame() == *s) && t0.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(15));
        let _ = engine.tick(&mut page);
    }
    assert!(imgs.iter().zip(&start).any(|(i, s)| i.current_frame() != *s), "the animation never advanced");
    for (i, h) in imgs.iter().zip(&held) {
        assert!(i.pixels() == h.as_slice(), "a picture changed under the snapshot");
    }
    drop(snap);
    assert!(imgs.iter().zip(&held).any(|(i, h)| i.pixels() != h.as_slice()), "the current frame shows again after the snapshot");
    rabbithole_engine::tiles::set_test_override(None);
    for f in files {
        let _ = std::fs::remove_file(f);
    }
}

/// Cost of taking and dropping a snapshot on a page with 5 animated pictures.
#[test]
#[ignore]
fn snapshot_cost() {
    let mut engine = Engine::new_bundled_fonts_only();
    let (mut page, files) = page_with(&mut engine, 5);
    let _ = engine.tick(&mut page);
    rabbithole_engine::tiles::set_test_override(Some(true));
    let n = 20000;
    let t = Instant::now();
    for _ in 0..n {
        std::hint::black_box(engine.paint_snapshot(&page));
    }
    println!("snapshot_cost: {:?} per paint (5 pictures, {} items)", t.elapsed() / n, page.display_list.items.len());
    rabbithole_engine::tiles::set_test_override(None);
    for f in files {
        let _ = std::fs::remove_file(f);
    }
}
