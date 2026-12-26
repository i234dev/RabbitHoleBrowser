//! Referrer of subresource requests: the document's policy (header or
//! `<meta name=referrer>`), `referrerpolicy` attributes, and the document
//! URL after `history.replaceState`.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport};

const VIEW: Viewport = Viewport { width: 800.0, height: 600.0 };

/// Serve `page` at `/page` (with `headers`) and record `(path, referer)`
/// of every other request.
fn serve(page: String, headers: &'static str) -> (String, mpsc::Receiver<(String, Option<String>)>) {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", server.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for stream in server.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                continue;
            }
            let path = line.split_whitespace().nth(1).unwrap_or_default().to_string();
            let mut referer = None;
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if let Some((k, v)) = line.split_once(':') {
                    if k.eq_ignore_ascii_case("referer") {
                        referer = Some(v.trim().to_string());
                    }
                }
            }
            let (ct, extra, body) = match path.as_str() {
                "/page" => ("text/html", headers, page.clone()),
                // A worker with its own policy fetches /from-worker.
                "/worker.js" => ("text/javascript", "Referrer-Policy: no-referrer\r\n", "fetch('/from-worker')".to_string()),
                _ => ("text/javascript", "", String::new()),
            };
            if path != "/page" && path != "/favicon.ico" {
                let _ = tx.send((path, referer));
            }
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    (origin, rx)
}

fn referers(page: &str, headers: &'static str, expected: usize) -> (String, Vec<(String, Option<String>)>) {
    let (origin, rx) = serve(page.to_string(), headers);
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let url = Url::parse(&format!("{origin}/page")).unwrap();
    let Ok(rabbithole_engine::Loaded::Page(loaded)) = engine.loader.load_request(&rabbithole_engine::Request::get(url), VIEW) else { panic!("page load failed") };
    let mut page = engine.build_page(loaded, VIEW);
    let mut seen = Vec::new();
    let end = Instant::now() + Duration::from_secs(10);
    while seen.len() < expected && Instant::now() < end {
        let _ = engine.tick(&mut page);
        seen.extend(rx.try_iter());
        std::thread::sleep(Duration::from_millis(5));
    }
    seen.sort();
    (origin, seen)
}

#[test]
fn subresources_follow_the_document_and_element_policies() {
    let page = "<script src=/a.js></script><script>var s=document.createElement('script');s.src='/b.js';document.documentElement.appendChild(s);\
                var t=document.createElement('script');t.src='/c.js';t.referrerPolicy='unsafe-url';document.documentElement.appendChild(t);</script>";
    let (origin, seen) = referers(page, "Referrer-Policy: no-referrer\r\n", 3);
    assert_eq!(seen, vec![("/a.js".into(), None), ("/b.js".into(), None), ("/c.js".into(), Some(format!("{origin}/page")))]);
    let page = format!("<meta name=referrer content=origin>{page}");
    let (origin, seen) = referers(&page, "", 3);
    let o = Some(format!("{origin}/"));
    assert_eq!(seen, vec![("/a.js".into(), o.clone()), ("/b.js".into(), o), ("/c.js".into(), Some(format!("{origin}/page")))]);
}

/// The app fetches the scripts after the document was handed over.
#[test]
fn deferred_script_requests_follow_the_document_and_element_policies() {
    let deferred = |page: &str, headers| {
        let (origin, rx) = serve(page.to_string(), headers);
        let mut loader = rabbithole_engine::Loader::new();
        loader.defer_scripts = true;
        let url = Url::parse(&format!("{origin}/page")).unwrap();
        let Ok(rabbithole_engine::Loaded::Page(loaded)) = loader.load_request(&rabbithole_engine::Request::get(url.clone()), VIEW) else { panic!("page load failed") };
        let mut scripts = loaded.scripts.clone();
        loaded.bind_loader(&loader).fetch_non_async_script_sources(&url, &mut scripts);
        let mut seen: Vec<_> = rx.try_iter().collect();
        seen.sort();
        (origin, seen)
    };
    let page = "<script src=/a.js></script><script defer src=/b.js referrerpolicy=unsafe-url></script>";
    let (origin, seen) = deferred(page, "Referrer-Policy: no-referrer\r\n");
    let whole = |origin: &str| Some(format!("{origin}/page"));
    assert_eq!(seen, vec![("/a.js".into(), None), ("/b.js".into(), whole(&origin))]);
    let (origin, seen) = deferred(&format!("<meta name=referrer content=origin>{page}"), "");
    assert_eq!(seen, vec![("/a.js".into(), Some(format!("{origin}/"))), ("/b.js".into(), whole(&origin))]);
}

#[test]
fn script_requests_use_the_url_set_by_replace_state() {
    let page = "<script>history.replaceState(null, '', '/moved?q=1');var s=document.createElement('script');s.src='/d.js';document.documentElement.appendChild(s);</script>";
    let (origin, seen) = referers(page, "Referrer-Policy: unsafe-url\r\n", 1);
    assert_eq!(seen, vec![("/d.js".into(), Some(format!("{origin}/moved?q=1")))]);
}

#[test]
fn workers_use_the_referrer_policy_of_their_script_response() {
    let page = "<script>new Worker('/worker.js')</script>";
    let (origin, seen) = referers(page, "Referrer-Policy: unsafe-url\r\n", 2);
    assert_eq!(seen, vec![("/from-worker".into(), None), ("/worker.js".into(), Some(format!("{origin}/page")))]);
}
