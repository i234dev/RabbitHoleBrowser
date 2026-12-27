//! Display variants: large images are reduced to the size they are shown
//! at on a background thread, keep their natural size, grow again when
//! shown larger, and scripts that read pixels get the full resolution.

use rabbithole_engine::layout::DisplayItem;
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{mpsc, Arc, Mutex};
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

fn serve(html: String, png: Vec<u8>, gate: Option<mpsc::Receiver<()>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let png = Arc::new(png);
    let gate = gate.map(|g| Arc::new(Mutex::new(g)));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let (html, png, gate) = (html.clone(), png.clone(), gate.clone());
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
                if path == "/big.png" {
                    if let Some(gate) = gate {
                        gate.lock().unwrap().recv_timeout(Duration::from_secs(10)).unwrap();
                    }
                }
                let (status, mime, body): (u16, &str, &[u8]) = match path.as_str() {
                    "/" => (200, "text/html", html.as_bytes()),
                    "/big.png" => (200, "image/png", png.as_slice()),
                    "/gone.png" => (404, "image/png", png.as_slice()),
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
    let origin = serve(html, checker_png(), None);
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

fn detach(engine: &Engine, page: &mut Page) -> usize {
    let node = *page.images.keys().next().unwrap();
    engine.eval_in_page(page, "var kept = document.getElementById('a'); kept.remove();");
    engine.restyle(page);
    assert!(!page.doc.is_connected(node));
    assert!(!page.images.contains_key(&node), "detached element retained its pixels");
    assert_eq!(engine.eval_in_page(page, "[kept.complete,kept.naturalWidth,kept.naturalHeight,kept.currentSrc.endsWith('/big.png')].join()"), "'true,1200,900,true'");
    node
}

#[test]
fn reattaching_a_removed_image_recovers_layout_and_pixels_after_cache_eviction() {
    let (engine, mut page) = open("", 1.0);
    settled(&engine, &mut page);
    let old = Arc::downgrade(page.images.values().next().unwrap());
    let node = detach(&engine, &mut page);
    assert!(engine.loader.trim_image_cache(true) >= (W * H * 4) as usize);
    assert!(old.upgrade().is_none());
    let m = page.memory_report();
    assert_eq!(m.image_bytes, m.detached_image_bytes);
    assert_eq!(m.detached_image_bytes, checker_png().len());
    let js = "var loads = 0; kept.onload = () => loads++; document.body.appendChild(kept); [kept.offsetWidth, kept.offsetHeight].join()";
    assert_eq!(engine.eval_in_page(&mut page, js), "'1200,900'");
    engine.restyle(&mut page);
    engine.tick(&mut page);
    assert_eq!(engine.eval_in_page(&mut page, "loads"), "0");
    assert_eq!(page.images_in_flight(), 0);
    assert_eq!(engine.loader.image_cache_stats().0, 0, "recovery must not make another request");
    let img = &page.images[&node];
    assert_eq!((img.width, img.height), (W, H));
    assert_eq!((img.pixels()[0], img.pixels()[4]), (255, 0));
    assert!(page.display_list.items.iter().any(|d| matches!(d, DisplayItem::Image { image, .. } if Arc::ptr_eq(image, img))));
}

#[test]
fn removed_variant_keeps_its_script_pixels_and_can_change_source() {
    let (engine, mut page) = open("width:200px", 1.0);
    run_until(&engine, &mut page, |p| shown(p).0 < W);
    settled(&engine, &mut page);
    let node = detach(&engine, &mut page);
    engine.loader.trim_image_cache(true);
    let js = "var c = document.createElement('canvas'), x = c.getContext('2d'); x.drawImage(kept,0,0); var d = x.getImageData(0,0,2,1).data; [d[0], d[4]].join()";
    assert_eq!(engine.eval_in_page(&mut page, js), "'255,0'");
    assert_eq!(page.images[&node].width, W);
    engine.eval_in_page(&mut page, "kept.removeAttribute('src');");
    engine.restyle(&mut page);
    assert_eq!(engine.eval_in_page(&mut page, "kept.naturalWidth"), "0");
}

#[test]
fn reattachment_uses_live_pixels_but_never_revives_a_removed_source() {
    let (engine, mut page) = open("", 1.0);
    settled(&engine, &mut page);
    let img = page.images.values().next().unwrap().clone();
    let node = detach(&engine, &mut page);
    engine.eval_in_page(&mut page, "document.body.appendChild(kept)");
    engine.restyle(&mut page);
    assert!(Arc::ptr_eq(&page.images[&node], &img));
    detach(&engine, &mut page);
    engine.eval_in_page(&mut page, "kept.removeAttribute('src')");
    engine.restyle(&mut page);
    assert_eq!(engine.eval_in_page(&mut page, "kept.naturalWidth"), "0");
    engine.eval_in_page(&mut page, "document.body.appendChild(kept)");
    engine.restyle(&mut page);
    assert!(!page.images.contains_key(&node));
}

#[test]
fn removal_during_a_request_preserves_events_and_density_without_pinning_pixels() {
    let (release, gate) = mpsc::channel();
    let origin = serve(String::new(), checker_png(), Some(gate));
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = engine.load_html("<!doctype html><body>", Url::parse(&format!("{origin}/")).unwrap(), Viewport { width: 800.0, height: 600.0 });
    engine.eval_in_page(&mut page, "var loads = 0, img = new Image(); img.onload = () => loads++; img.srcset = 'big.png 2x'; document.body.appendChild(img)");
    engine.restyle(&mut page);
    assert!(page.images_in_flight() > 0);
    engine.eval_in_page(&mut page, "img.remove()");
    engine.restyle(&mut page);
    release.send(()).unwrap();
    run_until(&engine, &mut page, |p| p.images_in_flight() == 0);
    engine.tick(&mut page);
    assert_eq!(engine.eval_in_page(&mut page, "[loads,img.complete,img.naturalWidth,img.naturalHeight].join()"), "'1,true,600,450'");
    assert!(page.images.is_empty());
    engine.loader.trim_image_cache(true);
    assert_eq!(engine.eval_in_page(&mut page, "document.body.appendChild(img); img.offsetWidth"), "600");
    assert_eq!(shown(&page), (W, H, 600, 450));
}

#[test]
fn shared_images_restore_one_copy_after_eviction() {
    let (engine, mut page) = open("", 1.0);
    engine.eval_in_page(&mut page, "var a1 = document.getElementById('a'), a2 = a1.cloneNode(); document.body.appendChild(a2);");
    engine.restyle(&mut page);
    assert_eq!(page.images.len(), 2);
    engine.eval_in_page(&mut page, "a1.remove(); a2.remove();");
    engine.restyle(&mut page);
    assert!(page.images.is_empty());
    engine.loader.trim_image_cache(true);
    assert_eq!(page.memory_report().detached_image_bytes, checker_png().len());
    engine.eval_in_page(&mut page, "document.body.appendChild(a1); document.body.appendChild(a2);");
    engine.restyle(&mut page);
    assert_eq!(page.images.len(), 2);
    assert_eq!(page.memory_report().detached_image_bytes, 0);
    assert_eq!(page.memory_report().images, 1);
}

#[test]
fn progressive_loading_keeps_far_images_but_releases_removed_pixels() {
    // Match the browser's content worker. Scrolling must not trigger a new fetch.
    let origin = serve("<!doctype html><body style='margin:0'><div style='height:30000px'></div><img id=a src='/big.png'>".into(), checker_png(), None);
    let mut engine = Engine::new_bundled_fonts_only();
    engine.loader.defer_offscreen_images = false;
    engine.loader.prefetch_images = false;
    engine.loader.defer_scripts = true;
    engine.scripting = true;
    let mut page = engine.load(&format!("{origin}/"), Viewport { width: 412.0, height: 800.0 }).unwrap();
    let a = page.doc.element_by_id("a").unwrap();
    run_until(&engine, &mut page, |p| p.images.contains_key(&a));
    settled(&engine, &mut page);
    assert_eq!(shown(&page), (W, H, W, H));
    let old = Arc::downgrade(&page.images[&a].rgba);
    assert_eq!(detach(&engine, &mut page), a);
    engine.loader.trim_image_cache(true);
    assert!(old.upgrade().is_none());
    assert_eq!(page.memory_report().detached_image_bytes, checker_png().len());
    engine.eval_in_page(&mut page, "document.body.appendChild(kept)");
    engine.restyle(&mut page);
    assert_eq!(shown(&page), (W, H, W, H));
    assert_eq!(engine.loader.image_cache_stats().0, 0);
}

fn densities(html: &str) -> (Engine, Page) {
    let origin = serve(format!("<!doctype html><body>{html}"), checker_png(), None);
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.set_device_pixel_ratio(2.0);
    let vp = Viewport { width: 800.0, height: 900.0 };
    let page = engine.load(&format!("{origin}/"), vp).expect("load density control");
    (engine, page)
}

#[test]
fn density_views_share_pixels_and_the_cache_counts_only_reclaimable_storage() {
    let (engine, mut page) = densities("<img id=a srcset='/big.png 2x'><img id=b srcset='/big.png 3x'>");
    let a = page.doc.element_by_id("a").unwrap();
    let b = page.doc.element_by_id("b").unwrap();
    assert_eq!(page.image_info(a).natural_width, W / 2);
    assert_eq!(page.image_info(b).natural_width, W / 3);
    assert!(!Arc::ptr_eq(&page.images[&a], &page.images[&b]));
    assert!(Arc::ptr_eq(&page.images[&a].rgba, &page.images[&b].rgba));
    let bytes = (W * H * 4) as usize + checker_png().len();
    let report = page.memory_report();
    assert_eq!(report.images, 2);
    assert_eq!(report.image_bytes, bytes);
    assert_eq!(engine.loader.image_cache_stats(), (1, bytes, 1, 0));
    let detail = engine.loader.cache_detail();
    assert_eq!((detail.image_bytes, detail.image_unreferenced_bytes), (bytes, 0));
    assert_eq!(engine.loader.trim_image_cache(true), 0);
    assert_eq!(engine.loader.image_cache_stats().0, 0);
    assert_eq!(page.images[&a].pixels(), page.images[&b].pixels());
}

#[test]
fn density_views_share_the_css_decode_across_removal_and_restoration() {
    let (engine, mut page) = densities("<div style='background-image:url(/big.png);height:30px'></div><img id=a srcset='/big.png 2x'>");
    let a = page.doc.element_by_id("a").unwrap();
    let bg = page.background_images.values().next().unwrap().clone();
    assert_eq!(bg.natural_width, W);
    assert_eq!(page.image_info(a).natural_width, W / 2);
    assert!(Arc::ptr_eq(&page.images[&a].rgba, &bg.rgba));
    let census = page.memory_census();
    assert_eq!(census.memory.image_bytes, (W * H * 4) as usize + checker_png().len());
    assert_eq!(census.background_image_bytes, 0);
    engine.eval_in_page(&mut page, "var kept = document.getElementById('a'); kept.remove();");
    engine.restyle(&mut page);
    assert!(!page.images.contains_key(&a));
    assert_eq!(page.memory_report().detached_image_bytes, 0);
    engine.eval_in_page(&mut page, "document.body.appendChild(kept);");
    engine.restyle(&mut page);
    assert!(Arc::ptr_eq(&page.images[&a].rgba, &bg.rgba));
    assert_eq!((page.image_info(a).natural_width, bg.natural_width), (W / 2, W));
}

#[test]
fn reattaching_a_lone_density_view_reuses_the_cached_full_size_decode() {
    let (engine, mut page) = densities("<img id=a srcset='/big.png 2x'>");
    let a = page.doc.element_by_id("a").unwrap();
    let original = Arc::downgrade(&page.images[&a]);
    let pixels = Arc::downgrade(&page.images[&a].rgba);
    engine.eval_in_page(&mut page, "var kept = document.getElementById('a'); kept.remove();");
    engine.restyle(&mut page);
    assert!(!page.images.contains_key(&a));
    assert!(original.upgrade().is_none(), "the density view is gone");
    let cached = pixels.upgrade().expect("the underlying decode is cached");
    engine.eval_in_page(&mut page, "document.body.appendChild(kept)");
    engine.restyle(&mut page);
    assert_eq!(shown(&page), (W, H, W / 2, H / 2));
    assert!(Arc::ptr_eq(&page.images[&a].rgba, &cached), "decoded an already cached image twice");
}

#[test]
fn reattaching_a_density_view_ignores_a_replacement_at_the_same_url() {
    let (engine, mut page) = densities("<img id=a srcset='/big.png 2x'>");
    let a = page.doc.element_by_id("a").unwrap();
    let original = page.images[&a].source.clone().unwrap();
    engine.eval_in_page(&mut page, "var kept = document.getElementById('a'); kept.remove();");
    engine.restyle(&mut page);
    engine.loader.clear_image_cache();
    engine.eval_in_page(&mut page, "var next = new Image(); next.id = 'b'; next.src = '/big.png'; document.body.appendChild(next);");
    engine.restyle(&mut page);
    let b = page.doc.element_by_id("b").unwrap();
    run_until(&engine, &mut page, |p| p.images.contains_key(&b));
    assert!(!Arc::ptr_eq(page.images[&b].source.as_ref().unwrap(), &original));
    engine.eval_in_page(&mut page, "document.body.appendChild(kept)");
    engine.restyle(&mut page);
    assert!(Arc::ptr_eq(page.images[&a].source.as_ref().unwrap(), &original));
    assert!(!Arc::ptr_eq(&page.images[&a].rgba, &page.images[&b].rgba));
    assert_eq!((page.image_info(a).natural_width, page.image_info(b).natural_width), (W / 2, W));
}

/// 40 pictures in a `display: none` block, as the app loads them.
fn hidden_gallery(w: u32, h: u32) -> (usize, Engine, Page) {
    let mut bytes = Vec::new();
    image::RgbaImage::new(w, h).write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png).unwrap();
    let images: String = (0..40).map(|i| format!("<img src='/big.png?{i}'>")).collect();
    let origin = serve(format!("<!doctype html><div style='display:none'>{images}</div>"), bytes.clone(), None);
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.defer_offscreen_images = false;
    engine.loader.prefetch_images = false;
    let vp = Viewport { width: 412.0, height: 800.0 };
    let loaded = engine.loader.load(&format!("{origin}/"), vp).expect("page loads");
    let page = engine.build_page(loaded, vp);
    (bytes.len(), engine, page)
}

#[test]
fn pictures_that_are_not_displayed_keep_only_their_encoded_bytes() {
    for (w, h) in [(W, H), (400, 300)] {
        let large = w >= 512 && h >= 512;
        let (encoded, engine, mut page) = hidden_gallery(w, h);
        let deadline = Instant::now() + Duration::from_secs(60);
        while !(page.images.len() == 40 && page.images_in_flight() == 0 && (!large || page.images.values().all(|i| i.width <= 16))) {
            assert!(Instant::now() < deadline, "{w}x{h}: {} images, widths {:?}", page.images.len(), page.images.values().map(|i| i.width).collect::<Vec<_>>());
            engine.tick(&mut page);
            std::thread::sleep(Duration::from_millis(2));
        }
        let kept = page.memory_report().image_bytes;
        eprintln!("40 hidden {w}x{h}: {kept} image bytes held by the page ({} encoded), cache {:?}", if large { 40 * encoded } else { 0 }, engine.loader.image_cache_stats());
        if large {
            assert!(kept < 40 * (encoded + 16 * 16 * 4), "{kept}");
            assert!(engine.loader.image_cache_stats().1 < 40 * (encoded + 16 * 16 * 4), "{:?}", engine.loader.image_cache_stats());
        }
    }
}

#[test]
fn a_picture_sent_with_an_error_status_is_shown() {
    let html = "<!doctype html><img id=a src=/gone.png><img id=b src=/missing.png>".to_string();
    let origin = serve(html, checker_png(), None);
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    let vp = Viewport { width: 412.0, height: 800.0 };
    let loaded = engine.loader.load(&format!("{origin}/"), vp).expect("page loads");
    let mut page = engine.build_page(loaded, vp);
    run_until(&engine, &mut page, |p| p.images.len() == 2 && p.images_in_flight() == 0);
    assert_eq!(engine.eval_in_page(&mut page, "document.getElementById('a').naturalWidth+','+document.getElementById('b').naturalWidth"), format!("'{W},0'"));
}
