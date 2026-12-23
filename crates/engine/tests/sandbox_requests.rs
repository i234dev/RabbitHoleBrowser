//! The first CORS request of a document loaded in a sandboxed frame is made
//! for its opaque origin, however the document got there: `Origin: null`
//! and no cookies.

use std::io::{BufRead, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PNG: &[u8] = &[137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 156, 99, 248, 207, 192, 240, 31, 0, 5, 0, 1, 255, 137, 153, 61, 29, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130];

/// How the frame reaches the document that asks for `/<case>.png`.
const CASES: [&str; 9] = ["src", "srcdoc", "nested", "link", "form", "reload", "targeted", "popup", "escaped"];

/// A document whose markup asks for the case's picture.
fn asking(origin: &str, case: &str) -> String {
    format!("<!doctype html><body><img crossorigin src='{origin}/{case}.png'>")
}

fn page(origin: &str) -> String {
    let srcdoc = asking(origin, "srcdoc").replace('\'', "&#39;");
    format!("<!doctype html><body>\
        <iframe sandbox src='/asking/src'></iframe>\
        <iframe sandbox srcdoc='{srcdoc}'></iframe>\
        <iframe sandbox src='/outer'></iframe>\
        <iframe sandbox='allow-scripts' src='/link'></iframe>\
        <iframe sandbox='allow-scripts allow-forms' src='/form'></iframe>\
        <iframe sandbox='allow-scripts' src='/reload'></iframe>\
        <iframe name=target sandbox src='about:blank'></iframe>\
        <iframe sandbox='allow-scripts allow-popups' src='/popup'></iframe>\
        <iframe sandbox='allow-scripts allow-popups allow-popups-to-escape-sandbox' src='/escape'></iframe>\
        <a id=go target=target href='/asking/targeted'></a>\
        <script>onload = () => document.getElementById('go').click();</script>")
}

#[test]
fn every_way_into_a_sandboxed_frame_asks_as_opaque() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let asked = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let (log, own) = (asked.clone(), origin.clone());
    std::thread::spawn(move || {
        let mut reloads = 0;
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
            let mut first = String::new();
            if reader.read_line(&mut first).unwrap_or(0) == 0 { continue; }
            let (mut client, mut cookie) = ("-".to_string(), "-".to_string());
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) <= 2 { break; }
                let Some((name, value)) = line.split_once(':') else { continue };
                if name.eq_ignore_ascii_case("origin") { client = value.trim().to_string(); }
                if name.eq_ignore_ascii_case("cookie") { cookie = value.trim().to_string(); }
            }
            let path = first.split(' ').nth(1).unwrap_or("");
            let path = path.split('?').next().unwrap_or("");
            let mut headers = String::new();
            let (kind, body) = if let Some(case) = path.strip_suffix(".png") {
                log.lock().unwrap().push((case[1..].to_string(), format!("origin={client} cookie={cookie}")));
                headers = "Access-Control-Allow-Origin: *\r\n".into();
                ("image/png", PNG.to_vec())
            } else {
                let body = match path {
                    "/" => { headers = "Set-Cookie: seen=1; Path=/\r\n".into(); page(&own) }
                    "/outer" => "<!doctype html><iframe src='/asking/nested'></iframe>".into(),
                    "/link" => "<!doctype html><a href='/asking/link'></a><script>document.querySelector('a').click()</script>".into(),
                    "/form" => "<!doctype html><form action='/asking/form'></form><script>document.querySelector('form').submit()</script>".into(),
                    "/reload" => {
                        reloads += 1;
                        if reloads == 1 { "<!doctype html><script>location.reload()</script>".into() } else { asking(&own, "reload") }
                    }
                    "/popup" => "<!doctype html><script>window.open('/asking/popup')</script>".into(),
                    "/escape" => "<!doctype html><script>window.open('/asking/escaped')</script>".into(),
                    _ => path.strip_prefix("/asking/").map_or(String::new(), |case| asking(&own, case)),
                };
                ("text/html", body.into_bytes())
            };
            let head = format!("HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nCache-Control: no-store\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            let _ = stream.write_all(head.as_bytes()).and_then(|_| stream.write_all(&body));
        }
    });
    let mut engine = rabbithole_engine::Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.aux_windows = true;
    engine.loader.load_scripts = true;
    engine.loader.fetcher.cookies = Some(Arc::new(Mutex::new(rabbithole_net::cookies::CookieJar::new())));
    let mut loaded = engine.load(&format!("{origin}/"), rabbithole_engine::Viewport { width: 640.0, height: 4800.0 }).unwrap();
    let end = Instant::now() + Duration::from_secs(20);
    let missing = || CASES.iter().any(|case| !asked.lock().unwrap().iter().any(|(name, _)| name == case));
    while missing() && Instant::now() < end {
        engine.tick(&mut loaded);
        std::thread::sleep(Duration::from_millis(2));
    }
    let asked = asked.lock().unwrap();
    // The first request of each case.
    let got: Vec<String> = CASES.iter().map(|case| format!("{case}: {}", asked.iter().find(|(name, _)| name == case).map_or("not asked", |(_, how)| how))).collect();
    // A popup that escapes the sandbox is a document of its own origin.
    let expected: Vec<String> = CASES.iter().map(|case| format!("{case}: {}", if *case == "escaped" { "origin=- cookie=seen=1" } else { "origin=null cookie=-" })).collect();
    assert_eq!(got, expected);
}
