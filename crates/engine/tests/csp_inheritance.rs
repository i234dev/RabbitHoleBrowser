//! Content Security Policy inheritance: srcdoc and about:blank frames
//! (and blob: and data: documents) get the policies of the document that
//! created them, so `eval` stays refused inside them.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport};

const VIEW: Viewport = Viewport { width: 800.0, height: 600.0 };

const PAGE: &str = "<!doctype html><script>var out = {};
function report(k, v) { out[k] = v; if (Object.keys(out).length == 4) document.title = Object.keys(out).sort().map(k => k + '=' + out[k]).join(' '); }
var blank = document.createElement('iframe');
document.body.appendChild(blank);
var r; try { blank.contentWindow.eval('1'); r = 'ran'; } catch (e) { r = 'blocked'; }
report('blank', r);
var img = blank.contentDocument.createElement('img');
img.onerror = function () { report('img', 'blocked'); };
img.onload = function () { report('img', 'loaded'); };
img.src = 'data:image/gif;base64,R0lGODlhAQABAAAAACw=';
blank.contentDocument.body.appendChild(img);
var blobUrl = URL.createObjectURL(new Blob(['<!doctype html><script>try { eval(\"1\"); parent.report(\"blob\", \"ran\"); } catch (e) { parent.report(\"blob\", \"blocked\"); }<' + '/script>'], { type: 'text/html' }));
var b = document.createElement('iframe'); b.src = blobUrl; document.body.appendChild(b);
</script><iframe srcdoc=\"<script>try { eval('1'); parent.report('srcdoc', 'ran'); } catch (e) { parent.report('srcdoc', 'blocked'); }</script>\"></iframe>";

fn serve() -> String {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", server.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in server.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                continue;
            }
            let target = line.split_whitespace().nth(1).unwrap_or_default().to_string();
            loop {
                let mut h = String::new();
                if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                    break;
                }
            }
            let body = if target.starts_with("/page") { PAGE } else { "" };
            let csp = "Content-Security-Policy: script-src 'unsafe-inline' blob:; img-src 'none'\r\n";
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n{csp}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    origin
}

#[test]
fn local_scheme_frames_inherit_the_creators_policies() {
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
    assert_eq!(page.doc.title().unwrap_or_default(), "blank=blocked blob=blocked img=blocked srcdoc=blocked");
}

/// Reports go to `report-uri` endpoints of any origin and never follow a
/// redirect, also those of an opaque origin's document.
#[test]
fn reports_reach_endpoints_of_other_origins() {
    use std::sync::{Arc, Mutex};
    let seen = Arc::new(Mutex::new(Vec::new()));
    let start = |page: String| {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", server.local_addr().unwrap());
        let seen = seen.clone();
        std::thread::spawn(move || {
            for stream in server.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    continue;
                }
                let mut length = 0;
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                    if let Some((_, v)) = h.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("content-length")) {
                        length = v.trim().parse().unwrap_or(0);
                    }
                }
                let _ = std::io::Read::read_exact(&mut reader, &mut vec![0u8; length]);
                let path = line.split_whitespace().nth(1).unwrap_or_default().to_string();
                seen.lock().unwrap().push(path.clone());
                let (status, extra) = if path.starts_with("/moved") { ("302 Found", "Location: /followed\r\n") } else { ("200 OK", "") };
                let body = if path == "/" { page.as_str() } else { "" };
                let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Type: text/html\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            }
        });
        origin
    };
    let other = start(String::new());
    // (`report-uri` is ignored in a meta policy, so the frame's is a header's.)
    let own = {
        let policy = format!("script-src 'nonce-a'; report-uri {other}/moved?n {other}/report?n");
        let page = "<!doctype html><script>1</script><iframe src=\"data:text/html,<script>1</script>\"></iframe>";
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", server.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in server.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut h = String::new();
                while reader.read_line(&mut h).unwrap_or(0) > 0 && !h.ends_with("\r\n\r\n") {}
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Security-Policy: {policy}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}", page.len());
            }
        });
        origin
    };
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let mut page = engine.load(&own, VIEW).unwrap();
    let reports = |path: &str| seen.lock().unwrap().iter().filter(|p| p.starts_with(path)).count();
    let end = Instant::now() + Duration::from_secs(10);
    // The page's own refused script and that of its data: frame.
    while (reports("/report") < 2 || reports("/moved") < 2) && Instant::now() < end {
        let _ = engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!((reports("/report"), reports("/moved"), reports("/followed")), (2, 2, 0), "{:?}", seen.lock().unwrap());
}
