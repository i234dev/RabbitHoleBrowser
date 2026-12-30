//! Resource Timing of the fonts a document asks for: one entry per request,
//! for the faces a script makes as for those of a sheet.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};
use std::io::{BufRead, BufReader, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const FONT: &[u8] = include_bytes!("../../../assets/fonts/DejaVuSerif-Bold.ttf");

type Asked = Arc<Mutex<Vec<String>>>;

/// Serves the font at every address but `/missing.ttf`, and says what it was
/// asked for.
fn serve() -> (String, Asked) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let (origin, asked) = (format!("http://{}", listener.local_addr().unwrap()), Asked::default());
    let list = asked.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let Some(Ok(first)) = lines.next() else { continue };
            while lines.next().is_some_and(|line| line.is_ok_and(|line| !line.is_empty())) {}
            let path = first.split(' ').nth(1).unwrap_or("").to_string();
            let (status, body) = if path == "/missing.ttf" { (404, &b""[..]) } else { (200, FONT) };
            list.lock().unwrap().push(path);
            let _ = write!(stream, "HTTP/1.1 {status} OK\r\nContent-Type: font/ttf\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            let _ = stream.write_all(body);
        }
    });
    (origin, asked)
}

fn open(origin: &str, html: &str) -> (Engine, Page) {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    e.loader.load_fonts = true;
    let page = e.load_html(html, Url::parse_absolute(&format!("{origin}/page")).unwrap(), Viewport { width: 400.0, height: 300.0 });
    (e, page)
}

/// Runs the page until `done` is set, and gives how many entries `path` has.
fn entries(e: &Engine, page: &mut Page, path: &str) -> String {
    let end = Instant::now() + Duration::from_secs(10);
    while e.eval_in_page(page, "String(window.done)").contains("undefined") && Instant::now() < end {
        e.settle_for_snapshot(page, Duration::from_millis(50));
    }
    let said = e.eval_in_page(page, &format!("done + ' ' + performance.getEntriesByName(new URL('{path}', location).href).map(e => e.entryType).join()"));
    said.trim_matches('\'').to_string()
}

fn count(asked: &Asked, path: &str) -> usize {
    asked.lock().unwrap().iter().filter(|p| *p == path).count()
}

#[test]
fn a_font_a_script_loads_has_its_entry() {
    let (origin, asked) = serve();
    let (e, mut page) = open(&origin, "<!doctype html><p>text<script>new FontFace('A', 'url(a.ttf)').load().then(() => done = 'loaded', () => done = 'failed')</script>");
    assert_eq!(entries(&e, &mut page, "a.ttf"), "loaded resource");
    assert_eq!(count(&asked, "/a.ttf"), 1);
}

#[test]
fn a_font_that_was_preloaded_is_asked_for_once_and_has_one_entry() {
    let (origin, asked) = serve();
    let (e, mut page) = open(&origin, "<!doctype html><body><script>
        const link = document.createElement('link');
        link.rel = 'preload'; link.as = 'font'; link.href = 'b.ttf'; link.crossOrigin = 'anonymous';
        link.onload = link.onerror = () => new FontFace('B', 'url(b.ttf)').load().then(() => done = 'loaded', () => done = 'failed');
        document.body.append(link);
        </script>");
    assert_eq!(entries(&e, &mut page, "b.ttf"), "loaded resource");
    assert_eq!(count(&asked, "/b.ttf"), 1);
}

#[test]
fn a_font_that_fails_has_an_entry_and_one_that_is_refused_has_the_reason() {
    let (origin, asked) = serve();
    let load = |path: &str| format!("<script>document.addEventListener('securitypolicyviolation', e => window.why = e.effectiveDirective);
        new FontFace('C', 'url({path})').load().then(() => done = 'loaded', () => done = 'failed')</script>");
    let (e, mut page) = open(&origin, &format!("<!doctype html><p>text{}", load("missing.ttf")));
    assert_eq!(entries(&e, &mut page, "missing.ttf"), "failed resource");
    assert_eq!(count(&asked, "/missing.ttf"), 1);
    // The directive is still that of fonts.
    let (e, mut page) = open(&origin, &format!("<!doctype html><meta http-equiv=Content-Security-Policy content=\"font-src 'none'\"><p>text{}", load("c.ttf")));
    assert!(entries(&e, &mut page, "c.ttf").starts_with("failed"));
    assert_eq!(e.eval_in_page(&mut page, "String(window.why)").trim_matches('\''), "font-src");
    assert_eq!(count(&asked, "/c.ttf"), 0);
}
