//! `Engine::present` per call on a synthetic feed: 40 posts with images,
//! 8 iframes with simple content that keep changing (like ads) and 2
//! inline SVGs. Each step "scrolls" by 300px and changes one frame's
//! content, then times `present` with and without the painted-area
//! shortcut (`present_area`).
//! `cargo run --release -p rabbithole-engine --example present_bench`
use rabbithole_engine::gfx::Rect;
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport};
use std::time::Instant;

const PIXEL: &str = "data:image/gif;base64,R0lGODlhAQABAIAAAP///wAAACH5BAEAAAAALAAAAAABAAEAAAICRAEAOw==";

fn page_html() -> String {
    let mut h = String::from("<!doctype html><style>body{margin:0;font:14px sans-serif}.post{height:260px;border-bottom:1px solid #ccc}.post img{width:100%;height:150px;background:#ddd}iframe{display:block;border:0;width:100%;height:250px}</style>");
    for i in 0..40 {
        h.push_str(&format!("<div class=post><h3>Post {i}</h3><img src=\"{PIXEL}\"><p>Caption {i}</p></div>"));
        if i % 5 == 2 {
            let inner = format!("<body style='margin:0;background:#eef'><h2>Ad {i}</h2><p id=p>tick 0</p><svg width=300 height=100><circle cx=50 cy=50 r=40 fill=orange /></svg></body>");
            h.push_str(&format!("<iframe id=f{} srcdoc=\"{}\"></iframe>", i / 5, inner.replace('"', "&quot;")));
        }
        if i == 10 || i == 30 {
            h.push_str("<svg width=300 height=120><rect width=300 height=120 fill=teal /><circle cx=60 cy=60 r=40 fill=white /></svg>");
        }
    }
    h
}

fn run(shortcut: bool, dpr: f32) {
    let mut e = Engine::new_bundled_fonts_only();
    e.device_pixel_ratio = dpr;
    e.scripting = true;
    e.loader.load_scripts = true;
    let vp = Viewport { width: 412.0, height: 800.0 };
    let mut page = e.load_html(&page_html(), Url::parse("https://example.test/").unwrap(), vp);
    for _ in 0..20 {
        e.tick(&mut page);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    e.present(&mut page);
    let (mut total, mut worst, steps) = (0.0f64, 0.0f64, 60);
    let rasters0 = page.incr.frame_rasters;
    for step in 0..steps {
        // Every frame changes now and then (animated ads, counters).
        for f in 0..8 {
            e.eval_in_page(&mut page, &format!("var d=document.getElementById('f{f}'); if (d && d.contentDocument) d.contentDocument.getElementById('p').textContent='tick {step}'"));
        }
        e.tick(&mut page);
        let y = step as f32 * 300.0 % 8000.0;
        page.incr.present_area = shortcut.then(|| Rect::new(0.0, y - 800.0, 412.0, 2400.0));
        let t = Instant::now();
        e.present(&mut page);
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        total += ms;
        worst = worst.max(ms);
    }
    println!("dpr {dpr}: {:<22} present: mean {:.2} ms, worst {:.2} ms, frame rasters {}, svg rasters {}", if shortcut { "painted-area shortcut" } else { "everything (before)" }, total / steps as f64, worst, page.incr.frame_rasters - rasters0, page.incr.svg_rasters);
}

fn main() {
    for dpr in [1.0, 2.6] {
        run(false, dpr);
        run(true, dpr);
    }
}
