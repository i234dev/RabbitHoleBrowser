//! Display variants: large images are reduced to the size they are shown
//! at on a background thread, keep their natural size, grow again when
//! shown larger, and scripts that read pixels get the full resolution.

use rabbithole_engine::layout::DisplayItem;
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::{Duration, Instant};

const W: u32 = 1200;
const H: u32 = 900;

/// A white/black one-pixel checkerboard: reduced pixels are grey, real
/// ones are pure.
fn checker_png() -> Vec<u8> {
    let mut buf = image::RgbaImage::new(W, H);
    for y in 0..H {
        for x in 0..W {
            let v = if (x + y) % 2 == 0 { 255 } else { 0 };
            buf.put_pixel(x, y, image::Rgba([v, v, v, 255]));
        }
    }
    let mut bytes = Vec::new();
    buf.write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png).unwrap();
    bytes
}

fn serve(html: String, png: Vec<u8>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let png = Arc::new(png);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let (html, png) = (html.clone(), png.clone());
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
                let path = first.split_whitespace().nth(1).unwrap_or("/").split('?').next().unwrap().to_string();
                let (status, mime, body): (u16, &str, &[u8]) = match path.as_str() {
                    "/" => (200, "text/html", html.as_bytes()),
                    "/big.png" => (200, "image/png", png.as_slice()),
                    _ => (404, "text/plain", b"not found"),
                };
                let _ = write!(stream, "HTTP/1.1 {status} OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(body);
            });
        }
    });
    origin
}

fn open(css: &str, dpr: f32) -> (Engine, Page) {
    let html = format!("<!doctype html><body style=\"margin:0\"><img id=a src=\"/big.png\" style=\"display:block;{css}\"></body>");
    let origin = serve(html, checker_png());
    let mut engine = Engine::new_bundled_fonts_only();
    engine.set_device_pixel_ratio(dpr);
    engine.scripting = true;
    let vp = Viewport { width: 412.0, height: 800.0 };
    let loaded = engine.loader.load(&Url::parse(&format!("{origin}/")).unwrap().to_string(), vp).expect("page loads");
    let page = engine.build_page(loaded, vp);
    (engine, page)
}

fn run_until(engine: &Engine, page: &mut Page, done: impl Fn(&Page) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done(page) {
        assert!(Instant::now() < deadline, "timed out");
        let _ = engine.tick(page);
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn shown(page: &Page) -> (u32, u32, u32, u32) {
    let img = page.images.values().next().expect("one image");
    (img.width, img.height, img.natural_width, img.natural_height)
}

fn settled(engine: &Engine, page: &mut Page) {
    run_until(engine, page, |p| engine.image_variants_in_flight(p) == 0);
}

#[test]
fn large_image_shown_small_is_reduced_in_the_background_and_keeps_its_natural_size() {
    let (engine, mut page) = open("width:200px", 1.0);
    assert_eq!(shown(&page), (W, H, W, H), "starts at full size");
    run_until(&engine, &mut page, |p| shown(p).0 < W);
    settled(&engine, &mut page);
    // 200 device px * 1.25 = 250 -> bucket 256.
    assert_eq!(shown(&page), (256, 192, W, H));
    // Layout did not change: the box is still 200 css px wide, 150 tall.
    let (rect, src) = page
        .display_list
        .items
        .iter()
        .find_map(|i| match i {
            DisplayItem::Image { rect, src, .. } => Some((*rect, *src)),
            _ => None,
        })
        .expect("image item");
    assert_eq!((rect.w, rect.h), (200.0, 150.0));
    assert_eq!((src.x, src.y, src.w, src.h), (0.0, 0.0, 256.0, 192.0), "source rectangle follows the reduced pixels");
    assert_eq!(engine.eval_in_page(&mut page, "document.getElementById('a').naturalWidth + 'x' + document.getElementById('a').naturalHeight"), "'1200x900'");
    // The shared cache dropped the full decode too.
    let (_, bytes, _, _) = engine.loader.image_cache_stats();
    assert!(bytes < (W * H * 4 / 2) as usize, "cache holds {bytes} bytes (variant + encoded file)");
}

#[test]
fn image_shown_nearly_full_size_is_left_alone() {
    let (engine, mut page) = open("width:400px", 2.0);
    for _ in 0..20 {
        engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(5));
    }
    settled(&engine, &mut page);
    assert_eq!(shown(&page), (W, H, W, H));
}

#[test]
fn a_bigger_use_decodes_the_image_again() {
    let (engine, mut page) = open("width:200px", 1.0);
    run_until(&engine, &mut page, |p| shown(p).0 < W);
    settled(&engine, &mut page);
    assert_eq!(shown(&page).0, 256);
    engine.eval_in_page(&mut page, "document.getElementById('a').style.width = '1000px'");
    engine.restyle(&mut page);
    run_until(&engine, &mut page, |p| shown(p).0 == W);
    settled(&engine, &mut page);
    assert_eq!(shown(&page), (W, H, W, H));
    let src = page.display_list.items.iter().find_map(|i| match i {
        DisplayItem::Image { src, .. } => Some(*src),
        _ => None,
    });
    assert_eq!(src.map(|s| (s.w, s.h)), Some((W as f32, H as f32)));
}

#[test]
fn canvas_reads_full_resolution_pixels_of_a_reduced_image() {
    let (engine, mut page) = open("width:200px", 1.0);
    run_until(&engine, &mut page, |p| shown(p).0 < W);
    settled(&engine, &mut page);
    let js = "var c = document.createElement('canvas'); c.width = 1200; c.height = 900; var x = c.getContext('2d'); \
              x.drawImage(document.getElementById('a'), 0, 0); var d = x.getImageData(0, 0, 2, 1).data; d[0] + ',' + d[4]";
    assert_eq!(engine.eval_in_page(&mut page, js), "'255,0'", "pure pixels, not averaged ones");
    // The element keeps its full pixels from then on.
    assert_eq!(shown(&page).0, W);
    for _ in 0..20 {
        engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(5));
    }
    settled(&engine, &mut page);
    assert_eq!(shown(&page).0, W);
}
