use image::{codecs::png::PngEncoder, ExtendedColorType, ImageEncoder};
use rabbithole_engine::{net::Url, Engine, Page, Viewport};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const GREEN: [u8; 3] = [0, 255, 0];
const BLUE: [u8; 3] = [0, 0, 255];
const RED: [u8; 3] = [255, 0, 0];

fn png(color: [u8; 3]) -> Vec<u8> {
    let mut bytes = Vec::new();
    PngEncoder::new(&mut bytes).write_image(&color, 1, 1, ExtendedColorType::Rgb8).unwrap();
    bytes
}

fn serve(handler: impl Fn(&str) -> (String, Vec<u8>) + Send + 'static) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let paths = Arc::new(Mutex::new(Vec::new()));
    let seen = paths.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let reader = BufReader::new(&mut stream);
            let mut lines = reader.lines();
            let Some(Ok(first)) = lines.next() else { continue };
            for line in lines {
                if line.map_or(true, |s| s.is_empty()) {
                    break;
                }
            }
            let Some(path) = first.split_whitespace().nth(1) else { continue };
            // (The page's icon is asked for whenever it suits the engine.)
            if path != "/favicon.ico" {
                seen.lock().unwrap().push(path.to_string());
            }
            let (head, body) = handler(path);
            let _ = write!(stream, "HTTP/1.1 {head}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            let _ = stream.write_all(&body);
        }
    });
    (origin, paths)
}

fn ok(mime: &str, body: impl Into<Vec<u8>>) -> (String, Vec<u8>) {
    (format!("200 OK\r\nContent-Type: {mime}"), body.into())
}

fn missing() -> (String, Vec<u8>) {
    ("404 Not Found".into(), Vec::new())
}

fn open(engine: &mut Engine, origin: &str, html: &str) -> Page {
    let url = Url::parse_absolute(&format!("{origin}/pages/main.html")).unwrap();
    let mut page = engine.load_html(html, url, Viewport { width: 120.0, height: 60.0 });
    engine.settle_for_snapshot(&mut page, Duration::from_millis(100));
    page
}

fn pixel(engine: &Engine, page: &Page, x: u32, y: u32) -> [u8; 3] {
    let frame = engine.snapshot(page);
    let i = ((y * frame.width + x) * 4) as usize;
    frame.rgba[i..i+3].try_into().unwrap()
}

#[test]
fn raster_filter_image_uses_document_base_and_updates_on_href_change() {
    let (origin, seen) = serve(|path| match path {
        "/images/first.png" => ok("image/png", png(GREEN)),
        "/images/second.png" => ok("image/png", png(BLUE)),
        _ => missing(),
    });
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = open(&mut engine, &origin, r#"<!doctype html><base href=/images/>
        <style>body { margin: 0 } #target { width: 20px; height: 20px; filter: url(#paint) }</style>
        <div id=target></div><svg width=0 height=0>
          <filter id=paint x="0%" y="0%" width="100%" height="100%">
            <feImage id=art href="first.png"/>
          </filter>
        </svg>"#);
    assert_eq!(pixel(&engine, &page, 10, 10), GREEN);
    engine.eval_in_page(&mut page, "document.getElementById('art').setAttribute('href', 'second.png')");
    engine.flush_display_list(&mut page);
    assert_eq!(pixel(&engine, &page, 10, 10), BLUE);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.iter().filter(|p| p.starts_with("/images/")).count(), 2);
}

#[test]
fn external_filter_uses_stylesheet_base_and_final_document_url() {
    let (origin, _) = serve(|path| match path {
        "/css/page.css" => ok("text/css", b"div, rect { filter: url('before.svg#paint') }".to_vec()),
        "/css/before.svg" => ("302 Found\r\nLocation: /filters/paint.svg".into(), Vec::new()),
        "/filters/paint.svg" => ok("image/svg+xml", br#"<svg xmlns="http://www.w3.org/2000/svg">
            <filter id="paint" x="0%" y="0%" width="100%" height="100%"><feImage href="paint.png"/></filter>
        </svg>"#.to_vec()),
        "/filters/paint.png" => ok("image/png", png(GREEN)),
        _ => missing(),
    });
    let mut engine = Engine::new_bundled_fonts_only();
    let page = open(&mut engine, &origin, r#"<!doctype html><link rel=stylesheet href=/css/page.css>
        <style>body { margin: 0 } div { width: 20px; height: 20px }
          svg { position: absolute; left: 30px; top: 0 }</style>
        <div></div><svg width=20 height=20><rect width=20 height=20 /></svg>"#);
    assert_eq!(pixel(&engine, &page, 10, 10), GREEN);
    assert_eq!(pixel(&engine, &page, 40, 10), GREEN);
}

#[test]
fn external_filter_rejects_cross_origin_urls_and_redirects() {
    let (foreign, seen) = serve(|_| ok("image/png", png(GREEN)));
    let target = foreign.clone();
    let (origin, _) = serve(move |path| match path {
        "/redirect" => (format!("302 Found\r\nLocation: {target}/paint.svg"), Vec::new()),
        _ => missing(),
    });
    let mut engine = Engine::new_bundled_fonts_only();
    let page = open(&mut engine, &origin, &format!(r#"<!doctype html>
        <style>body {{ margin: 0 }} div {{ position: absolute; width: 20px; height: 20px; background: red }}</style>
        <div style="filter: url({foreign}/paint.svg#paint)"></div>
        <div style="left: 30px; filter: url(/redirect#paint)"></div>
        <svg width=0 height=0><filter id=paint><feFlood flood-color="lime"/></filter></svg>"#));
    assert_eq!(pixel(&engine, &page, 10, 10), RED);
    assert_eq!(pixel(&engine, &page, 40, 10), RED);
    assert!(seen.lock().unwrap().is_empty());
}

const SPRITE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" style="display:none"><defs><linearGradient id="g"><stop stop-color="#00f"/></linearGradient></defs>
    <symbol id="icon" viewBox="0 0 10 10"><path d="M0 0h10v10H0z" fill="currentColor"/></symbol>
    <symbol id="filled" viewBox="0 0 10 10"><rect width="10" height="10" fill="url(#g)"/></symbol>
    <rect id="plain" width="10" height="10"/></svg>"##;

#[test]
fn use_elements_take_symbols_of_another_document() {
    let (origin, seen) = serve(|path| match path {
        "/icons/sprite.svg?v=1" => ok("image/svg+xml", SPRITE),
        _ => missing(),
    });
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = open(&mut engine, &origin, r##"<!doctype html><style>body { margin: 0; display: flex; color: rgb(0,255,0) } svg { width: 20px; height: 20px }</style>
        <svg id=a><use href="/icons/sprite.svg?v=1#icon"></use></svg>
        <svg style="color: rgb(0,0,255)"><use xlink:href="../icons/sprite.svg?v=1#icon"></use></svg>
        <svg><use href="/icons/sprite.svg?v=1#filled"></use><linearGradient id=g><stop stop-color=red /></linearGradient></svg>
        <svg fill="rgb(255,0,0)" viewBox="0 0 10 10"><use href="/icons/sprite.svg?v=1#plain"></use></svg>
        <svg><use href="/icons/sprite.svg?v=1#absent"></use></svg>"##);
    // The colour is the referencing element's; ids are the other document's.
    assert_eq!([10, 30, 50, 70, 90].map(|x| pixel(&engine, &page, x, 10)), [GREEN, BLUE, BLUE, RED, [255, 255, 255]]);
    assert_eq!(seen.lock().unwrap().as_slice(), ["/icons/sprite.svg?v=1"], "one request for all of them");
    // A script names another symbol of a document already here.
    engine.eval_in_page(&mut page, "document.querySelector('#a use').setAttribute('href', '/icons/sprite.svg?v=1#filled'); 1");
    engine.settle_for_snapshot(&mut page, Duration::from_millis(100));
    assert_eq!(pixel(&engine, &page, 10, 10), BLUE);
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[test]
fn use_elements_ask_only_for_allowed_documents_of_their_origin() {
    let (other, other_seen) = serve(|_| ok("image/svg+xml", SPRITE));
    let (origin, seen) = serve(|path| match path {
        "/text.svg" => ok("text/plain", SPRITE),
        _ => ok("image/svg+xml", SPRITE),
    });
    let body = |href: &str| format!("<!doctype html><style>body {{ margin: 0; color: rgb(0,255,0) }} svg {{ width: 20px; height: 20px }}</style><svg><use href='{href}'></use></svg>");
    let mut engine = Engine::new_bundled_fonts_only();
    for href in [format!("{other}/sprite.svg#icon"), "/text.svg#icon".into(), "data:image/svg+xml,<svg xmlns='http://www.w3.org/2000/svg'/>#icon".replace('\'', "%27")] {
        let page = open(&mut engine, &origin, &body(&href));
        assert_eq!(pixel(&engine, &page, 10, 10), [255; 3], "{href}");
    }
    assert!(other_seen.lock().unwrap().is_empty(), "no request to another origin");
    let before = seen.lock().unwrap().len();
    let csp = "<meta http-equiv=Content-Security-Policy content=\"img-src 'none'\">";
    let page = open(&mut engine, &origin, &body("/refused.svg#icon").replace("<style>", &format!("{csp}<style>")));
    assert_eq!(pixel(&engine, &page, 10, 10), [255; 3]);
    assert_eq!(seen.lock().unwrap().len(), before, "img-src refuses it before the request");
    let page = open(&mut engine, &origin, &body("/fine.svg#icon"));
    assert_eq!(pixel(&engine, &page, 10, 10), GREEN);
}
