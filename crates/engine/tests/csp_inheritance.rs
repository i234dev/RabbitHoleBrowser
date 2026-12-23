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
/// One request a server of `reports_reach_endpoints_of_other_origins` got.
#[derive(Debug, Clone)]
struct Seen {
    path: String,
    referer: Option<String>,
    cookie: Option<String>,
    body: String,
}

#[test]
fn reports_reach_endpoints_of_other_origins() {
    use std::sync::{Arc, Mutex};
    type Route = Arc<dyn Fn(&str) -> (&'static str, String, String) + Send + Sync>;
    let seen = Arc::new(Mutex::new(Vec::<Seen>::new()));
    let start = |server: TcpListener, route: Route| {
        let seen = seen.clone();
        std::thread::spawn(move || {
            for stream in server.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    continue;
                }
                let (mut length, mut referer, mut cookie) = (0, None, None);
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                    let Some((name, value)) = h.split_once(':') else { continue };
                    let value = value.trim().to_string();
                    match name.to_ascii_lowercase().as_str() {
                        "content-length" => length = value.parse().unwrap_or(0),
                        "referer" => referer = Some(value),
                        "cookie" => cookie = Some(value),
                        _ => {}
                    }
                }
                let mut body = vec![0u8; length];
                let _ = std::io::Read::read_exact(&mut reader, &mut body);
                let path = line.split_whitespace().nth(1).unwrap_or_default().to_string();
                let (status, extra, page) = route(&path);
                seen.lock().unwrap().push(Seen { path, referer, cookie, body: String::from_utf8_lossy(&body).into_owned() });
                let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Type: text/html\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{page}", page.len());
            }
        });
    };
    let listen = || {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", server.local_addr().unwrap());
        (server, origin)
    };
    let (other_server, other) = listen();
    start(other_server, Arc::new(|path: &str| match path.starts_with("/moved") {
        true => ("302 Found", "Location: /followed\r\n".to_string(), String::new()),
        false => ("200 OK", String::new(), String::new()),
    }));
    let (own_server, own) = listen();
    // The same origin with credentials in its URLs.
    let private = own.replace("http://", "http://user:pw@");
    let route: Route = {
        let (other, private) = (other.clone(), private.clone());
        Arc::new(move |path: &str| {
            let policy = |policy: String, referrer: &str| format!("Content-Security-Policy: {policy}\r\nReferrer-Policy: {referrer}\r\n");
            match path {
                // (`report-uri` is ignored in a meta policy, so the frame's is a header's.)
                "/" => ("200 OK", policy(format!("script-src 'nonce-a'; report-uri {other}/moved?n {other}/report?n"), "unsafe-url") + "Set-Cookie: sid=1; Path=/\r\n",
                    format!("<!doctype html><script>1</script><iframe src=\"data:text/html,<script>1</script>\"></iframe><iframe src='{private}/framed#secret'></iframe><iframe src='{private}/quiet#secret'></iframe>")),
                "/framed" => ("200 OK", policy(format!("frame-ancestors 'none'; report-uri {other}/report?framed"), "unsafe-url"), String::new()),
                "/quiet" => ("200 OK", policy(format!("frame-ancestors 'none'; report-uri {other}/report?quiet"), "no-referrer"), String::new()),
                _ => ("404 Not Found", String::new(), String::new()),
            }
        })
    };
    start(own_server, route);
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let mut page = engine.load(&format!("{private}/#secret"), VIEW).unwrap();
    let reports = |path: &str| seen.lock().unwrap().iter().filter(|s| s.path.starts_with(path)).cloned().collect::<Vec<_>>();
    let end = Instant::now() + Duration::from_secs(10);
    // The page's own refused script, that of its data: frame, and the two
    // frames that refuse to be framed.
    while (reports("/report").len() < 4 || reports("/moved").len() < 2) && Instant::now() < end {
        let _ = engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!((reports("/report").len(), reports("/moved").len(), reports("/followed").len()), (4, 2, 0), "{:?}", seen.lock().unwrap());

    // The page's report: its URL without credentials or fragment.
    for path in ["/report?n", "/moved?n"] {
        let own_uri = format!("\"document-uri\":\"{own}/\"");
        let report = reports(path).into_iter().find(|s| s.body.contains(&own_uri)).unwrap_or_else(|| panic!("{:?}", reports(path)));
        assert_eq!(report.referer, Some(format!("{own}/")), "{path}");
    }
    let framed = &reports("/report?framed")[0];
    for part in [format!("\"document-uri\":\"{own}/framed\""), format!("\"blocked-uri\":\"{own}/framed\""), "\"effective-directive\":\"frame-ancestors\"".to_string()] {
        assert!(framed.body.contains(&part), "{framed:?}");
    }
    assert_eq!(framed.referer, Some(format!("{own}/framed")));
    // Each document's referrer policy governs its reports.
    assert_eq!(reports("/report?quiet")[0].referer, None);
    for report in reports("/report").into_iter().chain(reports("/moved")) {
        assert!(report.cookie.is_none(), "cookies went to another origin: {report:?}");
        assert!(!report.body.contains("secret") && !report.body.contains("pw@"), "{report:?}");
        assert!(report.referer.as_deref().is_none_or(|r| !r.contains("secret") && !r.contains("pw@")), "{report:?}");
    }
}
