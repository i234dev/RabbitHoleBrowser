//! Cost of repainting animated pictures on a heavy page (run with --ignored --nocapture).
use rabbithole_engine::gfx::Canvas;
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

struct Counting;
static BYTES: AtomicUsize = AtomicUsize::new(0);
static COUNT: AtomicUsize = AtomicUsize::new(0);
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 { BYTES.fetch_add(l.size(), Relaxed); COUNT.fetch_add(1, Relaxed); System.alloc(l) }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) { System.dealloc(p, l) }
}
#[global_allocator]
static A: Counting = Counting;

fn gif(path: &std::path::Path, seed: u8) {
    use image::codecs::gif::{GifEncoder, Repeat};
    let mut bytes = Vec::new();
    {
        let mut enc = GifEncoder::new(&mut bytes);
        enc.set_repeat(Repeat::Infinite).unwrap();
        for i in 0..6u8 {
            let mut b = image::RgbaImage::new(300, 200);
            for (x, y, p) in b.enumerate_pixels_mut() { *p = image::Rgba([(x as u8).wrapping_add(i * 40), y as u8, seed.wrapping_add(i * 30), 255]); }
            enc.encode_frame(image::Frame::from_parts(b, 0, 0, image::Delay::from_numer_denom_ms(30, 1))).unwrap();
        }
    }
    std::fs::write(path, bytes).unwrap();
}

fn mark() -> (usize, usize) { (BYTES.load(Relaxed), COUNT.load(Relaxed)) }

#[test]
#[ignore]
fn animated_frame_cost() {
    let dir = std::env::temp_dir();
    let mut html = String::from("<!doctype html><body style='margin:0;font:15px sans-serif'><div style='width:800px'>");
    let nimg: usize = std::env::var("ANIM_GIFS").ok().and_then(|v| v.parse().ok()).unwrap_or(3);
    for i in 0..nimg {
        let p = dir.join(format!("rh-animcost-{}-{i}.gif", std::process::id()));
        gif(&p, (i * 50) as u8);
        html += &format!("<img src='file://{}' width=300 height=200 style='display:block;margin:4px'>", p.display());
    }
    let paras: usize = std::env::var("ANIM_PARAS").ok().and_then(|v| v.parse().ok()).unwrap_or(600);
    for i in 0..paras {
        html += &format!("<div style='border-bottom:1px solid #ccc;padding:4px;background:#{:06x}'><a href='#a{i}' style='color:#036'>Headline number {i}</a> <span style='color:#555'>some descriptive words about the story {i} which wrap around the line</span> <b>bold {i}</b> <i>ital</i></div>", 0xf0f0f0 - (i % 7) * 0x010101);
    }
    html += "</div>";
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = engine.load_html(&html, Url::parse("file:///page.html").unwrap(), Viewport { width: 800.0, height: 600.0 });
    let mut canvas = Canvas::new(800, 600);
    let _ = engine.render_damage(&mut page, &mut canvas);
    println!("items={} gifs={nimg} paras={paras}", page.display_list.items.len());

    // clone alone
    let n = 50;
    let (b0, c0) = mark();
    let t = Instant::now();
    for _ in 0..n { std::hint::black_box(page.display_list.clone()); }
    let el = t.elapsed();
    let (b1, c1) = mark();
    println!("CLONE per call: {:?}, {} bytes, {} allocs", el / n, (b1 - b0) / n as usize, (c1 - c0) / n as usize);

    // damage compare alone
    let prev = page.display_list.clone();
    let t = Instant::now();
    for _ in 0..n { std::hint::black_box(rabbithole_layout::display_list_damage(&prev, &page.display_list, (0.0, 0.0))); }
    println!("display_list_damage per call: {:?}", t.elapsed() / n);

    // full frames: tick + render_damage
    let (mut frames, mut tick_t, mut paint_t, mut bytes, mut allocs) = (0u32, Duration::ZERO, Duration::ZERO, 0usize, 0usize);
    let end = Instant::now() + Duration::from_secs(4);
    while Instant::now() < end {
        std::thread::sleep(Duration::from_millis(8));
        let (b0, c0) = mark();
        let t = Instant::now();
        let out = engine.tick(&mut page);
        let _ = out;
        let a = t.elapsed();
        let t = Instant::now();
        let d = engine.render_damage(&mut page, &mut canvas);
        let p = t.elapsed();
        if d.is_empty() { continue; }
        let (b1, c1) = mark();
        frames += 1; tick_t += a; paint_t += p; bytes += b1 - b0; allocs += c1 - c0;
    }
    if frames > 0 {
        println!("FRAMES {frames}: tick {:?}/frame, render_damage {:?}/frame, alloc {} bytes {} allocs/frame", tick_t / frames, paint_t / frames, bytes / frames as usize, allocs / frames as usize);
    }
}
