//! Stylesheets and web fonts added by scripts after the first render load
//! in the background (over loopback HTTP with slow responses): the restyle
//! that finds them does not wait for the network, sheets apply when they
//! arrive and fonts follow `font-display`.

use rabbithole_engine::layout::DisplayItem;
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// path → (content type, body, delay before answering)
type Routes = HashMap<String, (String, Vec<u8>, u64)>;

/// A loopback HTTP server answering each request on its own thread.
fn serve(routes: Routes) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let routes = Arc::new(routes);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let routes = routes.clone();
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
                let (status, mime, body, delay) = match routes.get(&path) {
                    Some((m, b, d)) => (200, m.as_str(), b.as_slice(), *d),
                    None => (404, "text/plain", &b"not found"[..], 0),
                };
                std::thread::sleep(Duration::from_millis(delay));
                let _ = write!(stream, "HTTP/1.1 {status} OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(body);
            });
        }
    });
    origin
}

fn route(routes: &mut Routes, path: &str, mime: &str, body: impl Into<Vec<u8>>, delay: u64) {
    routes.insert(path.into(), (mime.into(), body.into(), delay));
}

fn open(origin: &str) -> (Engine, Page) {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.loader.load_images = false;
    let vp = Viewport { width: 800.0, height: 600.0 };
    let url = Url::parse(&format!("{origin}/")).unwrap();
    let loaded = engine.loader.load(&url.to_string(), vp).expect("page loads");
    let page = engine.build_page(loaded, vp);
    (engine, page)
}

/// Run the page's tasks until `done` holds (or a timeout).
fn run_until(engine: &Engine, page: &mut Page, ms: u64, done: impl Fn(&Page) -> bool) {
    let deadline = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < deadline && !done(page) {
        let _ = engine.tick(page);
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn eval(engine: &Engine, page: &mut Page, js: &str) -> String {
    engine.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

fn painted(page: &Page, needle: &str) -> bool {
    page.display_list.items.iter().any(|i| matches!(i, DisplayItem::Text { text, .. } if text.contains(needle)))
}

#[test]
fn script_inserted_stylesheet_loads_in_the_background() {
    let mut routes = Routes::new();
    route(&mut routes, "/", "text/html", r#"<!doctype html><body><div id="t" style="height:10px">box</div></body>"#, 0);
    route(&mut routes, "/late.css", "text/css", "@import url(more.css); #t { width: 123px }", 400);
    route(&mut routes, "/more.css", "text/css", "#t { min-height: 45px }", 100);
    let origin = serve(routes);
    let (engine, mut page) = open(&origin);
    let t0 = Instant::now();
    eval(
        &engine,
        &mut page,
        "window.loaded = 0; const l = document.createElement('link'); l.rel = 'stylesheet'; l.href = 'late.css'; l.onload = () => window.loaded++; document.head.appendChild(l); document.getElementById('t').offsetWidth; ''",
    );
    engine.relayout_only(&mut page);
    // The insertion and the layout it forced did not wait for the sheet.
    assert!(t0.elapsed() < Duration::from_millis(300), "blocked for {:?}", t0.elapsed());
    assert!(page.resources_in_flight());
    assert_eq!(eval(&engine, &mut page, "String(document.getElementById('t').offsetWidth)"), "784");
    run_until(&engine, &mut page, 5000, |p| !p.resources_in_flight());
    run_until(&engine, &mut page, 500, |_| false);
    assert_eq!(eval(&engine, &mut page, "String(document.getElementById('t').offsetWidth)"), "123");
    assert_eq!(eval(&engine, &mut page, "String(document.getElementById('t').offsetHeight)"), "45", "imported sheet applies");
    assert_eq!(eval(&engine, &mut page, "String(window.loaded)"), "1", "load event");
    if let Err(e) = engine.check_incremental(&mut page) {
        panic!("{e}");
    }
}

fn font_page(display: &str, delay: u64) -> (Engine, Page) {
    let mut routes = Routes::new();
    route(&mut routes, "/", "text/html", r#"<!doctype html><body><p><span id="p" style="font: 20px 'Late Font', sans-serif">Hello wide world</span></p><p>Other text</p><div id="ch" style="font: 20px 'Late Font'; width: 10ch">x</div></body>"#, 0);
    route(&mut routes, "/late.ttf", "font/ttf", include_bytes!("../../../assets/fonts/DejaVuSerif-Bold.ttf").to_vec(), delay);
    let origin = serve(routes);
    let (engine, mut page) = open(&origin);
    eval(
        &engine,
        &mut page,
        &format!("const s = document.createElement('style'); s.textContent = \"@font-face {{ font-family: 'Late Font'; src: url(late.ttf); font-display: {display} }}\"; document.head.appendChild(s); ''"),
    );
    engine.relayout_only(&mut page);
    (engine, page)
}

fn text_width(engine: &Engine, page: &mut Page) -> String {
    eval(engine, page, "String(document.getElementById('p').getBoundingClientRect().width)")
}

#[test]
fn block_font_hides_its_text_until_it_arrives() {
    let t0 = Instant::now();
    let (engine, mut page) = font_page("block", 500);
    assert!(t0.elapsed() < Duration::from_millis(450), "blocked for {:?}", t0.elapsed());
    assert!(page.resources_in_flight());
    // Block period: laid out with the fallback, painted invisible; other
    // text shows.
    assert!(!painted(&page, "Hello"), "text in its block period is invisible");
    assert!(painted(&page, "Other"));
    let fallback = text_width(&engine, &mut page);
    let ch = eval(&engine, &mut page, "String(document.getElementById('ch').offsetWidth)");
    let before = page.incr.stats.clone();
    run_until(&engine, &mut page, 5000, |p| !p.resources_in_flight());
    assert!(painted(&page, "Hello"), "text shows once its font arrived");
    // Only the text naming the family is restyled and laid out again.
    assert_eq!(page.incr.stats.style_full, before.style_full, "no full restyle when the font arrives");
    assert_eq!(page.incr.stats.layout_full, before.layout_full, "no full layout when the font arrives");
    assert_ne!(text_width(&engine, &mut page), fallback, "the web font replaced the fallback");
    assert_ne!(eval(&engine, &mut page, "String(document.getElementById('ch').offsetWidth)"), ch, "`ch` follows the web font");
    if let Err(e) = engine.check_incremental(&mut page) {
        panic!("{e}");
    }
}

#[test]
fn swap_font_shows_the_fallback_then_swaps() {
    let (engine, mut page) = font_page("swap", 300);
    assert!(painted(&page, "Hello"), "swap: no block period");
    let fallback = text_width(&engine, &mut page);
    run_until(&engine, &mut page, 5000, |p| !p.resources_in_flight());
    assert_ne!(text_width(&engine, &mut page), fallback);
}

#[test]
fn optional_font_arriving_late_is_not_used() {
    let (engine, mut page) = font_page("optional", 600);
    let fallback = text_width(&engine, &mut page);
    // The short block period ends: the fallback shows.
    run_until(&engine, &mut page, 1000, |p| painted(p, "Hello"));
    assert!(painted(&page, "Hello"));
    run_until(&engine, &mut page, 5000, |p| !p.resources_in_flight());
    run_until(&engine, &mut page, 200, |_| false);
    assert_eq!(text_width(&engine, &mut page), fallback, "no swap after the swap period");
}
