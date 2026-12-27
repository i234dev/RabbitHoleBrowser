//! `X-Frame-Options` and CSP `frame-ancestors` for framed responses.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport};

const VIEW: Viewport = Viewport { width: 800.0, height: 600.0 };

const PAGE: &str = "<!doctype html><script>var loaded = 0; function n(f) { var d = null; try { d = f.contentDocument; } catch (e) {} if (!d || d.URL != 'about:blank') loaded++; }</script>
<iframe id=deny src='/deny' onload='n(this)'></iframe><iframe id=ok src='/ok' onload='n(this)'></iframe>
<iframe id=none src='/none' onload='n(this)'></iframe><iframe id=same src='/same' onload='n(this)'></iframe>
<iframe id=both src='/both' onload='n(this)'></iframe>";

fn serve(reports: Arc<Mutex<Vec<String>>>, asked: Arc<Mutex<Vec<String>>>) -> String {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", server.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in server.incoming() {
            let Ok(mut stream) = stream else { break };
            let (reports, asked) = (reports.clone(), asked.clone());
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                let path = line.split_whitespace().nth(1).unwrap_or_default().to_string();
                asked.lock().unwrap().push(path.clone());
                let mut length = 0usize;
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                    if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0; length];
                let _ = reader.read_exact(&mut body);
                let framed = format!("<!doctype html><link rel=stylesheet href='/style?{path}'><script src='/script?{path}'></script><body><img src='/image?{path}'>framed</body>");
                let (extra, body) = match path.as_str() {
                    "/page" => ("", PAGE.to_string()),
                    "/deny" => ("X-Frame-Options: DENY\r\n", framed.to_string()),
                    "/ok" => ("Content-Security-Policy: frame-ancestors 'self'\r\n", framed.to_string()),
                    "/none" => ("Content-Security-Policy: frame-ancestors 'none'; report-uri /report\r\n", framed.to_string()),
                    "/same" => ("X-Frame-Options: SAMEORIGIN\r\n", framed.to_string()),
                    // An enforced frame-ancestors policy replaces X-Frame-Options.
                    "/both" => ("Content-Security-Policy: frame-ancestors 'self'\r\nX-Frame-Options: DENY\r\n", framed.to_string()),
                    "/report" => {
                        reports.lock().unwrap().push(String::from_utf8_lossy(&body).into_owned());
                        ("", String::new())
                    }
                    _ => ("", String::new()),
                };
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            });
        }
    });
    origin
}

#[test]
fn framed_responses_obey_frame_ancestors_and_x_frame_options() {
    let reports = Arc::new(Mutex::new(Vec::new()));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let origin = serve(reports.clone(), asked.clone());
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let url = Url::parse(&format!("{origin}/page")).unwrap();
    let Ok(rabbithole_engine::Loaded::Page(loaded)) = engine.loader.load_request(&rabbithole_engine::Request::get(url), VIEW) else { panic!("page load failed") };
    let mut page = engine.build_page(loaded, VIEW);
    let end = Instant::now() + Duration::from_secs(10);
    let loaded_count = |engine: &Engine, page: &mut rabbithole_engine::Page| engine.eval_in_page(page, "loaded").trim().to_string();
    while loaded_count(&engine, &mut page) != "5" && Instant::now() < end {
        let _ = engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(5));
    }
    let r = engine.eval_in_page(
        &mut page,
        "['deny', 'ok', 'none', 'same', 'both'].map(id => { var d = document.getElementById(id).contentDocument; return id + ':' + (d === null ? 'blocked' : d.body.textContent); }).join(' ')",
    );
    assert_eq!(r.trim_matches('\''), "deny:blocked ok:framed none:blocked same:framed both:framed");
    while reports.lock().unwrap().is_empty() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    // What is refused asks for nothing.
    let asked = asked.lock().unwrap();
    for kind in ["style", "script"] {
        let mut of: Vec<&str> = asked.iter().filter_map(|p| p.strip_prefix(&format!("/{kind}?/"))).collect();
        of.sort();
        assert_eq!(of, ["both", "ok", "same"], "{kind}");
    }
    assert!(!asked.iter().any(|p| p.ends_with("?/deny") || p.ends_with("?/none")), "{asked:?}");
    let reports = reports.lock().unwrap();
    assert_eq!(reports.len(), 1);
    assert!(reports[0].contains("\"effective-directive\":\"frame-ancestors\"") && reports[0].contains("/none"), "{}", reports[0]);
}
