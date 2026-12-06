//! A dedicated worker's ReportingObserver receives CSP violation reports of
//! the worker, whose `url` is the worker script's final URL.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport};

const VIEW: Viewport = Viewport { width: 800.0, height: 600.0 };

const PAGE: &str = "<!doctype html><script>
var w = new Worker('/w');
w.onmessage = function (e) { document.title = e.data; };
</script>";

const WORKER: &str = "new ReportingObserver(function (reports) {
  postMessage(reports.length + ' ' + reports[0].type + ' ' + reports[0].url + ' ' + reports[0].body.effectiveDirective);
}).observe();
fetch('/blocked').catch(function () {});";

fn serve() -> String {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", server.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in server.incoming() {
            let Ok(mut stream) = stream else { break };
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                let path = line.split_whitespace().nth(1).unwrap_or_default().to_string();
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                }
                let (status, extra, ct, body) = match path.as_str() {
                    "/page" => ("200 OK", "", "text/html", PAGE),
                    "/w" => ("302 Found", "Location: /final.js\r\n", "text/plain", ""),
                    "/final.js" => ("200 OK", "Content-Security-Policy: connect-src 'none'\r\n", "text/javascript", WORKER),
                    _ => ("200 OK", "", "text/plain", ""),
                };
                let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Type: {ct}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            });
        }
    });
    origin
}

#[test]
fn worker_observer_gets_csp_violation_with_the_scripts_final_url() {
    let origin = serve();
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let url = Url::parse(&format!("{origin}/page")).unwrap();
    let Ok(rabbithole_engine::Loaded::Page(loaded)) = engine.loader.load_request(&rabbithole_engine::Request::get(url), VIEW) else { panic!("page load failed") };
    let mut page = engine.build_page(loaded, VIEW);
    let end = Instant::now() + Duration::from_secs(10);
    while page.doc.title().unwrap_or_default().is_empty() && Instant::now() < end {
        let _ = engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(page.doc.title().unwrap_or_default(), format!("1 csp-violation {origin}/final.js connect-src"));
}
