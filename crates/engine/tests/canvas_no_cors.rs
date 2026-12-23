//! With CORS checks turned off (`RH_NO_CORS`) nothing was checked, so
//! nothing is granted to what reads pixels. (A binary of its own: the setting
//! is read once per process.)

use std::io::{BufRead as _, Write as _};
use std::time::{Duration, Instant};

const PNG: &[u8] = include_bytes!("fixtures/images/red_20x10.png");
const WEBM: &[u8] = include_bytes!("../../media/tests/fixtures/red-av1.webm");

/// Serves `page` at `/` to an engine, and everything else, for any origin,
/// without a CORS header.
fn serve(page: String) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let page = page.clone();
            std::thread::spawn(move || {
                let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                if reader.read_line(&mut first).unwrap_or(0) == 0 { return; }
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) <= 2 { break; }
                }
                let (mime, body): (&str, &[u8]) = match first.split(' ').nth(1).unwrap_or("") {
                    "/" => ("text/html", page.as_bytes()),
                    "/a.webm" => ("video/webm", WEBM),
                    _ => ("image/png", PNG),
                };
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(body);
            });
        }
    });
    origin
}

#[test]
fn nothing_is_granted_when_nothing_was_checked() {
    // Before the first request of the process; no other thread runs yet.
    unsafe { std::env::set_var("RH_NO_CORS", "1") };
    let other = serve(String::new());
    let origin = serve(format!(
        "<script>var out = [], done = false;
        const verdict = s => {{ const c = document.createElement('canvas'); c.getContext('2d').drawImage(s, 0, 0); try {{ c.toDataURL(); return 'read'; }} catch (e) {{ return 'no'; }} }};
        const img = new Image(); img.crossOrigin = 'anonymous';
        img.onload = () => {{ out.push(verdict(img));
          const v = document.createElement('video'); v.crossOrigin = 'anonymous'; v.muted = true;
          v.requestVideoFrameCallback(() => {{ v.pause(); out.push(verdict(v)); done = true; }});
          v.onerror = () => {{ out.push('error'); done = true; }};
          v.src = '{other}/a.webm'; document.body.appendChild(v); v.play(); }};
        img.onerror = () => {{ out.push('error'); done = true; }};
        img.src = '{other}/a.png';</script>"
    ));
    let mut engine = rabbithole_engine::Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let mut page = engine.load(&format!("{origin}/"), rabbithole_engine::Viewport { width: 640.0, height: 480.0 }).unwrap();
    let end = Instant::now() + Duration::from_secs(20);
    while engine.eval_in_page(&mut page, "done") != "true" {
        assert!(Instant::now() < end, "did not finish: {}", engine.eval_in_page(&mut page, "out.join()"));
        engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(engine.eval_in_page(&mut page, "out.join()"), "'no,no'");
}
