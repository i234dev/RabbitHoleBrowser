//! `AnimationState::pace_ms` bounds how often CSS animations advance,
//! counted in style changes rather than judged by timing.
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport};
use std::time::{Duration, Instant};

const HTML: &str = "<!doctype html><style>@keyframes spin{from{width:10px}to{width:200px}}\
    #a{height:10px;background:#00f;animation:spin 10s linear infinite}</style><div id=a></div>";

/// Tick as fast as possible for `window`; count the ticks that changed styles.
fn advances(pace: f64, window: Duration) -> u32 {
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = engine.load_html(HTML, Url::parse("https://example.test/").unwrap(), Viewport { width: 400.0, height: 300.0 });
    page.anim.pace_ms = pace;
    let start = Instant::now();
    let mut n = 0;
    while start.elapsed() < window {
        if engine.tick(&mut page).relayout { n += 1; }
        std::thread::sleep(Duration::from_millis(1));
    }
    n
}

#[test]
fn pace_bounds_the_number_of_animation_steps() {
    let window = Duration::from_millis(600);
    let free = advances(0.0, window);
    let paced = advances(100.0, window);
    // 100 ms of pace allows at most ~6 steps (plus the first) in 600 ms.
    assert!(paced <= 8, "paced steps {paced}");
    assert!(free > paced * 2, "free {free} vs paced {paced}");
}

/// The pace touches CSS animation steps only: an animated image keeps
/// advancing at its own frame delays.
#[test]
fn pace_does_not_slow_animated_images() {
    use image::codecs::gif::{GifEncoder, Repeat};
    let path = std::env::temp_dir().join(format!("rh-animpace-{}.gif", std::process::id()));
    let mut bytes = Vec::new();
    {
        let mut enc = GifEncoder::new(&mut bytes);
        enc.set_repeat(Repeat::Infinite).unwrap();
        for i in 0..6u8 {
            let b = image::RgbaImage::from_pixel(40, 40, image::Rgba([i * 40, 10, 10, 255]));
            enc.encode_frame(image::Frame::from_parts(b, 0, 0, image::Delay::from_numer_denom_ms(30, 1))).unwrap();
        }
    }
    std::fs::write(&path, bytes).unwrap();
    let html = format!("<!doctype html><img src='file://{}' width=40 height=40>", path.display());
    let count = |pace: f64| {
        let mut engine = Engine::new_bundled_fonts_only();
        let mut page = engine.load_html(&html, Url::parse("file:///page.html").unwrap(), Viewport { width: 400.0, height: 300.0 });
        page.anim.pace_ms = pace;
        let mut canvas = rabbithole_engine::gfx::Canvas::new(400, 300);
        let _ = engine.render_damage(&mut page, &mut canvas);
        let start = Instant::now();
        let mut n = 0;
        while start.elapsed() < Duration::from_millis(600) {
            if engine.tick(&mut page).relayout { n += 1; }
            std::thread::sleep(Duration::from_millis(2));
        }
        n
    };
    let free = count(0.0);
    let paced = count(1000.0);
    let _ = std::fs::remove_file(&path);
    assert!(free >= 5, "the image animates ({free} steps)");
    assert!(paced + 2 >= free / 2, "free {free} vs paced {paced}");
}
