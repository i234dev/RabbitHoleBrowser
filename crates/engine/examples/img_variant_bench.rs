//! Display-variant benchmark on a synthetic page: N large JPEG photos shown
//! at 100% width in a phone-like viewport. Prints image memory (page and
//! shared cache), process RSS and full-repaint times of the viewport.
//! `RH_NO_IMAGE_VARIANTS=1` turns the reduction off (the "before" run).
//!
//! cargo run --release -p rabbithole-engine --example img_variant_bench -- <dir> [count] [dpr] [width] [height] [lazy]
//! With `lazy` the images are `loading=lazy` and the page is scrolled to the
//! end in steps, so they are fetched with the layout known (feed-like page).
use rabbithole_engine::net::Url;
use rabbithole_engine::{gfx::Canvas, Engine, Viewport};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::{Duration, Instant};

const PW: u32 = 2048;
const PH: u32 = 1536;

/// A photo-like picture: smooth colour fields, texture and noise, so the
/// JPEG has a realistic size.
fn photo(seed: u32) -> Vec<u8> {
    let mut rgba = vec![255u8; (PW * PH * 4) as usize];
    let mut rng = seed.wrapping_mul(2654435761).wrapping_add(12345);
    let f = |s: u32| 0.002 + (s % 7) as f32 * 0.0007;
    for y in 0..PH {
        for x in 0..PW {
            rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
            let noise = ((rng >> 24) as f32 - 128.0) * 0.08;
            let (fx, fy) = (x as f32, y as f32);
            let r = 128.0 + 90.0 * ((fx * f(seed) + fy * 0.001).sin()) + noise;
            let g = 128.0 + 90.0 * ((fy * f(seed + 3) - fx * 0.0013).cos()) + noise;
            let b = 128.0 + 60.0 * (((fx + fy) * f(seed + 5)).sin()) + 30.0 * (fx * 0.05).sin() * (fy * 0.04).cos() + noise;
            let i = ((y * PW + x) * 4) as usize;
            rgba[i] = r.clamp(0.0, 255.0) as u8;
            rgba[i + 1] = g.clamp(0.0, 255.0) as u8;
            rgba[i + 2] = b.clamp(0.0, 255.0) as u8;
        }
    }
    rabbithole_engine::gfx::image::encode(PW, PH, &rgba, "image/jpeg", 0.85).expect("jpeg")
}

fn serve(dir: std::path::PathBuf, html: String) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let html = Arc::new(html);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let (dir, html) = (dir.clone(), html.clone());
            std::thread::spawn(move || {
                stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                if reader.read_line(&mut first).is_err() {
                    return;
                }
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                }
                let path = first.split_whitespace().nth(1).unwrap_or("/").to_string();
                let (status, mime, body) = if path == "/" {
                    (200, "text/html", html.as_bytes().to_vec())
                } else if let Some(name) = path.strip_prefix('/').filter(|n| n.starts_with('p') && n.ends_with(".jpg") && !n.contains('/')) {
                    match std::fs::read(dir.join(name)) {
                        Ok(b) => (200, "image/jpeg", b),
                        Err(_) => (404, "text/plain", b"missing".to_vec()),
                    }
                } else {
                    (404, "text/plain", b"not found".to_vec())
                };
                let _ = write!(stream, "HTTP/1.1 {status} OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(&body);
            });
        }
    });
    origin
}

fn rss_mb() -> f64 {
    let out = std::process::Command::new("ps").args(["-o", "rss=", "-p", &std::process::id().to_string()]).output().ok();
    out.and_then(|o| String::from_utf8(o.stdout).ok()).and_then(|s| s.trim().parse::<f64>().ok()).map(|k| k / 1024.0).unwrap_or(0.0)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let dir = std::path::PathBuf::from(args.get(1).expect("directory for the generated photos"));
    let count: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(60);
    let dpr: f32 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(2.625);
    let w: f32 = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(412.0);
    let h: f32 = args.get(5).and_then(|s| s.parse().ok()).unwrap_or(915.0);
    let lazy = args.get(6).is_some_and(|a| a == "lazy");
    std::fs::create_dir_all(&dir).unwrap();
    for i in 0..count {
        let f = dir.join(format!("p{i}.jpg"));
        if !f.exists() {
            std::fs::write(&f, photo(i as u32 + 1)).unwrap();
        }
    }
    let mut html = String::from("<!doctype html><body style=\"margin:0\">");
    for i in 0..count {
        html.push_str(&format!("<img src=\"/p{i}.jpg\" {}style=\"display:block;width:100%;height:{}px\">", if lazy { "loading=lazy " } else { "" }, (w * PH as f32 / PW as f32).round()));
    }
    let origin = serve(dir.clone(), html);
    let variants = std::env::var_os("RH_NO_IMAGE_VARIANTS").is_none();
    let mut engine = Engine::new_bundled_fonts_only();
    engine.loader.fetcher.block_trackers = false;
    engine.set_device_pixel_ratio(dpr);
    engine.scripting = lazy;
    engine.loader.load_scripts = lazy;
    let vp = Viewport { width: w, height: h };
    let rss0 = rss_mb();
    let t0 = Instant::now();
    let loaded = engine.loader.load(&Url::parse(&format!("{origin}/")).unwrap().to_string(), vp).expect("load");
    let mut page = engine.build_page(loaded, vp);
    let t_load = t0.elapsed();
    let t1 = Instant::now();
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut quiet = 0;
    while Instant::now() < deadline && quiet < 20 {
        engine.tick(&mut page);
        if engine.image_variants_in_flight(&page) == 0 {
            quiet += 1;
        } else {
            quiet = 0;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut peak_rss = rss_mb();
    if lazy {
        // Scroll to the end in steps of about a viewport.
        let end = count as f32 * (w * PH as f32 / PW as f32).round() - h;
        let mut y = 0.0;
        while y < end {
            y = (y + h * 0.8).min(end);
            engine.set_page_scroll(&mut page, 0.0, y);
            let d = Instant::now() + Duration::from_secs(30);
            loop {
                engine.tick(&mut page);
                std::thread::sleep(Duration::from_millis(5));
                if (page.images_in_flight() == 0 && engine.image_variants_in_flight(&page) == 0) || Instant::now() > d {
                    break;
                }
            }
            peak_rss = peak_rss.max(rss_mb());
        }
        for _ in 0..100 {
            engine.tick(&mut page);
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    let t_settle = t1.elapsed();
    let mem = page.memory_report();
    let (cache_n, cache_bytes, _, _) = engine.loader.image_cache_stats();
    let (iw, ih) = page.images.values().next().map(|i| (i.width, i.height)).unwrap_or((0, 0));
    let rss = rss_mb();
    // Full repaints of the viewport at different scroll positions.
    let (cw, ch) = ((w * dpr).round() as u32, (h * dpr).round() as u32);
    let mut canvas = Canvas::new(cw, ch);
    let mut times: Vec<f64> = Vec::new();
    for round in 0..3 {
        for k in 0..count.min(20) {
            let y = (k as f32 * 309.0 + round as f32 * 111.0).min(count as f32 * 309.0 - h);
            let t = Instant::now();
            engine.render_scaled(&page, &mut canvas, 0.0, y.max(0.0), dpr);
            times.push(t.elapsed().as_secs_f64() * 1000.0);
        }
    }
    times.sort_by(|a, b| a.total_cmp(b));
    let med = times[times.len() / 2];
    let mean = times.iter().sum::<f64>() / times.len() as f64;
    println!(
        "variants={variants} lazy={lazy} images={count} dpr={dpr} viewport={w}x{h} photo={PW}x{PH} | load+build {:.0} ms, settle {:.0} ms | buffer {iw}x{ih} | page image bytes {:.1} MB, cache {cache_n} entries {:.1} MB | rss {:.0} MB (peak sampled {peak_rss:.0}, start {:.0}) | repaint median {med:.1} ms mean {mean:.1} ms min {:.1} max {:.1} ({} runs)",
        t_load.as_secs_f64() * 1000.0,
        t_settle.as_secs_f64() * 1000.0,
        mem.image_bytes as f64 / 1048576.0,
        cache_bytes as f64 / 1048576.0,
        rss,
        rss0,
        times[0],
        times[times.len() - 1],
        times.len()
    );
}
