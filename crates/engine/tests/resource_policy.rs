//! `Cross-Origin-Resource-Policy` and what the engine keeps in memory: an
//! answer for one origin is not another one's, in either order.

use rabbithole_engine::{Engine, Viewport};
use std::io::{Read as _, Write as _};
use std::time::{Duration, Instant};

const PNG: &[u8] = include_bytes!("fixtures/images/half_green_40x40.png");

fn serve() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            std::thread::spawn(move || {
                let mut head = Vec::new();
                let mut byte = [0];
                while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
                    head.push(byte[0]);
                }
                let head = String::from_utf8_lossy(&head).into_owned();
                let path = head.split(' ').nth(1).unwrap_or("");
                let (kind, body): (&str, Vec<u8>) = match path.rsplit('.').next().unwrap() {
                    "png" => ("image/png", PNG.to_vec()),
                    "css" if path.starts_with("/outer") => ("text/css", b"@import '/inner.css';".to_vec()),
                    "css" => ("text/css", b"p { color: rgb(1, 2, 3) }".to_vec()),
                    _ => ("text/html", Vec::new()),
                };
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nCross-Origin-Resource-Policy: same-origin\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(&body);
            });
        }
    });
    origin
}

/// Load a page of `origin` that shows the files of `files`: the picture, the
/// background picture, the sheet and the sheet that one imports.
fn shows(engine: &mut Engine, origin: &str, files: &str) -> String {
    let html = format!("<!doctype html><link rel=stylesheet href='{files}/sheet.css'><style>div {{ width: 40px; height: 40px; background: url({files}/back.png) }}</style><link rel=stylesheet href='{files}/outer.css'>\
        <p>text</p><div></div><img src='{files}/a.png'>");
    let base = rabbithole_engine::net::Url::parse_absolute(&format!("{origin}/")).unwrap();
    let mut page = engine.load_html(&html, base, Viewport { width: 400.0, height: 300.0 });
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end && (page.images_in_flight() > 0 || engine.eval_in_page(&mut page, "document.images[0].complete") != "true") {
        engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(5));
    }
    let seen = engine.eval_in_page(&mut page, "document.images[0].naturalWidth + ' ' + getComputedStyle(document.querySelector('p')).color");
    format!("{} {}", seen.trim_matches(['\'', '"']), page.background_images.len())
}

#[test]
fn an_answer_for_one_origin_is_not_handed_to_another_from_memory() {
    const ALL: &str = "40 rgb(1, 2, 3) 1";
    const NONE: &str = "0 rgb(0, 0, 0) 0";
    for foreign_first in [false, true] {
        let (own, foreign) = (serve(), serve());
        let mut engine = Engine::new_bundled_fonts_only();
        engine.scripting = true;
        if foreign_first {
            assert_eq!(shows(&mut engine, &foreign, &own), NONE, "asked first");
        }
        assert_eq!(shows(&mut engine, &own, &own), ALL, "its own files");
        assert_eq!(shows(&mut engine, &foreign, &own), NONE, "held in memory for their own origin");
        assert_eq!(shows(&mut engine, &own, &own), ALL, "again");
    }
}
