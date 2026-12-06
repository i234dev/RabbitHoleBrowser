//! Reporting API: `Reporting-Endpoints` and CSP `report-to` delivery.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport};

const VIEW: Viewport = Viewport { width: 800.0, height: 600.0 };

/// (path, content type, body) of each POST received.
type Posts = Arc<Mutex<Vec<(String, String, String)>>>;

fn serve(posts: Posts) -> String {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", server.local_addr().unwrap());
    let own = origin.clone();
    std::thread::spawn(move || {
        for stream in server.incoming() {
            let Ok(mut stream) = stream else { break };
            let posts = posts.clone();
            let own = own.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                let mut parts = line.split_whitespace();
                let method = parts.next().unwrap_or_default().to_string();
                let path = parts.next().unwrap_or_default().to_string();
                let (mut length, mut content_type) = (0usize, String::new());
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                    let lower = h.to_ascii_lowercase();
                    if let Some(v) = lower.strip_prefix("content-length:") {
                        length = v.trim().parse().unwrap_or(0);
                    }
                    if let Some(v) = lower.strip_prefix("content-type:") {
                        content_type = v.trim().to_string();
                    }
                }
                let mut body = vec![0; length];
                let _ = reader.read_exact(&mut body);
                let (extra, ct, out) = if method == "POST" {
                    posts.lock().unwrap().push((path.clone(), content_type, String::from_utf8_lossy(&body).into_owned()));
                    (String::new(), "text/plain", String::new())
                } else if path == "/page" {
                    (
                        format!("Reporting-Endpoints: g=\"{own}/r\"\r\nContent-Security-Policy: img-src 'none'; report-to g; report-uri /legacy\r\n"),
                        "text/html",
                        "<!doctype html><script>1</script><img src='/i.png'>".to_string(),
                    )
                } else {
                    (String::new(), "text/plain", String::new())
                };
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{out}", out.len());
            });
        }
    });
    origin
}

#[test]
fn csp_report_to_posts_a_reports_json_report_instead_of_report_uri() {
    let posts: Posts = Arc::default();
    let origin = serve(posts.clone());
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let url = Url::parse(&format!("{origin}/page")).unwrap();
    let Ok(rabbithole_engine::Loaded::Page(loaded)) = engine.loader.load_request(&rabbithole_engine::Request::get(url), VIEW) else { panic!("page load failed") };
    let mut page = engine.build_page(loaded, VIEW);
    let end = Instant::now() + Duration::from_secs(10);
    while posts.lock().unwrap().is_empty() && Instant::now() < end {
        let _ = engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(5));
    }
    // Give a (wrong) report-uri request time to arrive too.
    for _ in 0..20 {
        let _ = engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(10));
    }
    let posts = posts.lock().unwrap();
    assert_eq!(posts.len(), 1, "{posts:?}");
    let (path, content_type, body) = &posts[0];
    assert_eq!(path, "/r");
    assert_eq!(content_type, "application/reports+json");
    assert!(body.starts_with("[{\"type\":\"csp-violation\",\"age\":0,"), "{body}");
    assert!(body.contains("\"effectiveDirective\":\"img-src\"") && body.contains("\"disposition\":\"enforce\"") && body.contains("/i.png"), "{body}");
}
