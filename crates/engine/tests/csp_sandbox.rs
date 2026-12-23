//! The `sandbox` directive of a `Content-Security-Policy` response header
//! (CSP 3 §6.3.2): the document of such a response is sandboxed as one in a
//! sandboxed `<iframe>` is, whether or not it is framed.

use std::io::{BufRead, Read, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rabbithole_engine::{Engine, Page, Viewport};

const PNG: &[u8] = &[137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 156, 99, 248, 207, 192, 240, 31, 0, 5, 0, 1, 255, 137, 153, 61, 29, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130];

/// Reports to `/log` what the document may use.
const PROBE: &str = "<script>(async () => {
  const out = [];
  const t = (name, f) => { try { out.push(name + ':' + f()); } catch (e) { out.push(name + ':' + e.name); } };
  t('origin', () => self.origin);
  t('local', () => { localStorage.getItem('k'); return 'ok'; });
  t('session', () => { sessionStorage.getItem('k'); return 'ok'; });
  t('cookie', () => document.cookie);
  t('setcookie', () => { document.cookie = 'w=1'; return 'ok'; });
  t('domain', () => { document.domain = document.domain; return 'ok'; });
  t('idb', () => { indexedDB.open('x'); return 'ok'; });
  try { await caches.open('c'); out.push('caches:ok'); } catch (e) { out.push('caches:' + e.name); }
  try { await navigator.serviceWorker.register('/sw.js'); out.push('sw:ok'); } catch (e) { out.push('sw:' + e.name); }
  out.push('worker:' + await new Promise(done => { try { const w = new Worker('/worker.js'); w.onerror = () => done('error'); w.onmessage = () => done('ok'); } catch (e) { done('error'); } }));
  try { out.push('fetch:' + (await (await fetch('/who')).text())); } catch (e) { out.push('fetch:' + e.name); }
  await fetch('/log', { method: 'POST', mode: 'no-cors', body: WHO + ' ' + out.join(' ') });
})()</script>";

fn probe(who: &str) -> String {
    format!("<!doctype html><body><script>var WHO = '{who}';</script>{PROBE}")
}

const OPAQUE: &str = "origin:null local:SecurityError session:SecurityError cookie:SecurityError setcookie:SecurityError domain:SecurityError idb:SecurityError caches:SecurityError sw:SecurityError worker:error fetch:origin=null,cookie=-";

fn unrestricted(origin: &str) -> String {
    format!("origin:{origin} local:ok session:ok cookie:seen=1 setcookie:ok domain:ok idb:ok caches:ok sw:ok worker:ok")
}

/// Logs that something ran at all, from every place a document has script.
const RUNS: &str = "<!doctype html><body onload=\"fetch('/log',{method:'POST',body:'handler ran'})\">\
<script>fetch('/log',{method:'POST',body:'inline ran'})</script><script src='/external.js'></script>\
<script type=module>fetch('/log',{method:'POST',body:'module ran'})</script>\
<a id=go href=\"javascript:fetch('/log',{method:'POST',body:'javascript URL ran'})\">go</a>\
<noscript><img src='/noscript.png'></noscript>";

struct Server {
    origin: String,
    log: Arc<Mutex<Vec<String>>>,
    asked: Arc<Mutex<Vec<String>>>,
}

fn sandbox(value: &str) -> String {
    format!("Content-Security-Policy: {value}\r\n")
}

/// The response headers and body for `path?query`.
fn route(path: &str) -> (String, &'static str, String) {
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    let policy = |name: &str| match name {
        "scripts" => sandbox("default-src * 'unsafe-inline' data: blob:; sandbox allow-scripts"),
        "none" => sandbox("sandbox"),
        "same" => sandbox("sandbox allow-scripts allow-same-origin"),
        "case" => "content-security-policy: SANDBOX Allow-Scripts\r\n".to_string(),
        "list" => sandbox("sandbox allow-scripts allow-same-origin, sandbox allow-scripts"),
        "lines" => sandbox("sandbox allow-same-origin") + &sandbox("sandbox allow-scripts"),
        "popups" => sandbox("sandbox allow-scripts allow-popups"),
        "escape" => sandbox("sandbox allow-scripts allow-popups allow-popups-to-escape-sandbox"),
        "report-only" => "Content-Security-Policy-Report-Only: sandbox\r\n".to_string(),
        _ => String::new(),
    };
    let html = "text/html";
    match path {
        "/login" => ("Set-Cookie: seen=1; Path=/\r\n".into(), html, "ok".into()),
        "/probe" => (policy(query), html, probe(query)),
        "/meta" => (String::new(), html, format!("<!doctype html><meta http-equiv=Content-Security-Policy content=sandbox>{}", probe("meta"))),
        "/runs" => (policy(query), html, RUNS.into()),
        "/external.js" => (String::new(), "text/javascript", "fetch('/log',{method:'POST',body:'external ran'})".into()),
        "/worker.js" => (String::new(), "text/javascript", "postMessage(1)".into()),
        "/sw.js" => (String::new(), "text/javascript", String::new()),
        "/resources" => (policy(query), html, "<!doctype html><head><link rel=stylesheet href='/plain.css'>\
<link rel=stylesheet crossorigin href='/cors.css'></head><body><img src='/plain.png'><img crossorigin src='/cors.png'>\
<script src='/plain.js'></script><script crossorigin src='/cors.js'></script><p style='font-family:f'>text</p>".into()),
        "/plain.css" => (String::new(), "text/css", "@font-face{font-family:f;src:url(/face.woff2)} body{background-image:url(/bg.png)}".into()),
        "/cors.css" => (String::new(), "text/css", "p{}".into()),
        "/plain.js" | "/cors.js" => (String::new(), "text/javascript", "1".into()),
        "/attribute" => (String::new(), html, "<!doctype html><iframe sandbox='allow-scripts allow-same-origin' src='/probe?scripts'></iframe>\
<iframe sandbox='allow-same-origin' src='/runs?scripts'></iframe>".into()),
        "/framing" => (String::new(), html, "<!doctype html><iframe src='/probe?scripts'></iframe><iframe src='/runs?none'></iframe>".into()),
        "/children" => (policy(query), html, format!("<!doctype html><body><iframe srcdoc=\"<script>fetch('/log',{{method:'POST',mode:'no-cors',body:'srcdoc origin:'+self.origin}})</script>\"></iframe>\
<iframe id=blank></iframe><script>\
const d = document.getElementById('blank').contentWindow;\
let r; try {{ r = d.origin; d.localStorage.getItem('k'); r += ' local:ok'; }} catch (e) {{ r = e.name; }}\
fetch('/log', {{ method: 'POST', mode: 'no-cors', body: 'blank ' + r }});\
const u = URL.createObjectURL(new Blob(['<script>fetch(\"{{origin}}/log\",{{method:\"POST\",mode:\"no-cors\",body:\"blob origin:\"+self.origin}})<\\/script>'.replace('{{origin}}', location.origin)], {{ type: 'text/html' }}));\
const f = document.createElement('iframe'); f.src = u; document.body.append(f);\
const w = new Worker(URL.createObjectURL(new Blob(['fetch(\"' + location.origin + '/who\").then(r => r.text()).then(t => postMessage(self.origin + \" \" + t))'])));\
w.onmessage = e => fetch('/log', {{ method: 'POST', mode: 'no-cors', body: 'worker ' + e.data }});\
</script>")),
        "/opens" => (policy(query), html, "<!doctype html><script>window.open('/probe?popup')</script>".into()),
        "/openstarget" => (String::new(), html, "<!doctype html><script>window.open('/probe?scripts')</script>".into()),
        "/forbidden" => (policy(query), html, "<!doctype html><body><a id=blank target=_blank href='/probe?popup'>x</a><form action='/submitted'></form><script>\
const out = [String(window.open('/probe?popup'))];\
out.push(String(confirm('x')));\
document.getElementById('blank').click();\
document.querySelector('form').submit();\
fetch('/log', { method: 'POST', mode: 'no-cors', body: 'forbidden ' + out.join(' ') });\
</script>".into()),
        "/links" => (policy(query), html, "<!doctype html><body><a id=blank target=_blank href='/probe?popup'>x</a><script>\
document.getElementById('blank').click();\
fetch('/log', { method: 'POST', mode: 'no-cors', body: 'links clicked' });\
</script>".into()),
        "/reloads" => (policy(query), html, "<!doctype html><script>location.reload()</script>".into()),
        "/reloaded" => (policy(query), html, "<!doctype html><script>fetch('/log', { method: 'POST', mode: 'no-cors', body: 'reloaded origin:' + self.origin })</script>".into()),
        _ => (String::new(), "text/plain", String::new()),
    }
}

fn serve() -> Server {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let log = Arc::new(Mutex::new(Vec::new()));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let (l, a) = (log.clone(), asked.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let (l, a) = (l.clone(), a.clone());
            std::thread::spawn(move || {
                let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                if reader.read_line(&mut first).unwrap_or(0) == 0 { return; }
                let (mut client, mut cookie, mut length) = ("-".to_string(), "-".to_string(), 0);
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) <= 2 { break; }
                    let Some((name, value)) = line.split_once(':') else { continue };
                    if name.eq_ignore_ascii_case("origin") { client = value.trim().to_string(); }
                    if name.eq_ignore_ascii_case("cookie") { cookie = value.trim().to_string(); }
                    if name.eq_ignore_ascii_case("content-length") { length = value.trim().parse().unwrap(); }
                }
                let mut body = vec![0; length];
                if reader.read_exact(&mut body).is_err() { return; }
                let path = first.split(' ').nth(1).unwrap_or("").to_string();
                let cors = "Access-Control-Allow-Origin: *\r\n";
                let (headers, kind, body) = if path == "/log" {
                    l.lock().unwrap().push(String::from_utf8_lossy(&body).into_owned());
                    (cors.to_string(), "text/plain", Vec::new())
                } else {
                    a.lock().unwrap().push(format!("{path} origin={client} cookie={cookie}"));
                    if path == "/who" {
                        (cors.to_string(), "text/plain", format!("origin={client},cookie={cookie}").into_bytes())
                    } else if path.ends_with(".png") {
                        (cors.to_string(), "image/png", PNG.to_vec())
                    } else {
                        let again = path.starts_with("/reloads") && a.lock().unwrap().iter().filter(|line| line.starts_with("/reloads")).count() > 1;
                        let (headers, kind, body) = route(&if again { path.replace("/reloads", "/reloaded") } else { path.clone() });
                        (headers + cors, kind, body.into_bytes())
                    }
                };
                let head = format!("HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nCache-Control: no-store\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(head.as_bytes()).and_then(|_| stream.write_all(&body));
            });
        }
    });
    Server { origin, log, asked }
}

/// An engine that already holds the server's cookie.
fn engine(server: &Server) -> Engine {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.aux_windows = true;
    engine.dialog_policy.confirm = true;
    engine.loader.load_scripts = true;
    engine.loader.fetcher.cookies = Some(Arc::new(Mutex::new(rabbithole_net::cookies::CookieJar::new())));
    engine.load(&format!("{}/login", server.origin), viewport()).unwrap();
    server.asked.lock().unwrap().clear();
    engine
}

fn viewport() -> Viewport {
    Viewport { width: 640.0, height: 2400.0 }
}

/// Run the page until `done` says so (or give up), and its pending work.
fn run_until(engine: &mut Engine, page: &mut Page, done: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !done() && Instant::now() < end {
        engine.tick(page);
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// The line of the log starting with `who`, running the page until it is there.
fn report(server: &Server, engine: &mut Engine, page: &mut Page, who: &str) -> String {
    let prefix = format!("{who} ");
    let find = || server.log.lock().unwrap().iter().find(|line| line.starts_with(&prefix)).cloned();
    run_until(engine, page, || find().is_some());
    find().map_or_else(|| format!("no report from {who}: {:?}", server.log.lock().unwrap()), |line| line[prefix.len()..].to_string())
}

fn load(server: &Server, engine: &mut Engine, path: &str) -> Page {
    engine.load(&format!("{}{path}", server.origin), viewport()).unwrap()
}

#[test]
fn a_sandboxed_top_level_document_has_an_opaque_origin() {
    for case in ["scripts", "case", "list"] {
        let server = serve();
        let mut engine = engine(&server);
        let mut page = load(&server, &mut engine, &format!("/probe?{case}"));
        assert_eq!(report(&server, &mut engine, &mut page, case), OPAQUE, "{case}");
    }
}

#[test]
fn allow_same_origin_keeps_the_origin_of_the_url() {
    let server = serve();
    let mut engine = engine(&server);
    let mut page = load(&server, &mut engine, "/probe?same");
    let got = report(&server, &mut engine, &mut page, "same");
    assert!(got.starts_with(&unrestricted(&server.origin)), "{got}");
}

#[test]
fn only_an_enforced_header_sandboxes() {
    for (path, who) in [("/meta", "meta"), ("/probe?report-only", "report-only"), ("/probe?plain", "plain")] {
        let server = serve();
        let mut engine = engine(&server);
        let mut page = load(&server, &mut engine, path);
        let got = report(&server, &mut engine, &mut page, who);
        assert!(got.starts_with(&unrestricted(&server.origin)), "{who}: {got}");
    }
}

#[test]
fn without_allow_scripts_no_script_runs_or_is_fetched() {
    for case in ["none", "lines"] {
        let server = serve();
        let mut engine = engine(&server);
        let mut page = load(&server, &mut engine, &format!("/runs?{case}"));
        run_until(&mut engine, &mut page, || page_asked(&server, "/noscript.png"));
        let link = engine.eval_in_page(&mut page, "1");
        let _ = link;
        for _ in 0..50 {
            engine.tick(&mut page);
        }
        assert_eq!(*server.log.lock().unwrap(), Vec::<String>::new(), "{case}");
        assert!(!page_asked(&server, "/external.js"), "{case}: {:?}", server.asked.lock().unwrap());
        assert!(page_asked(&server, "/noscript.png"), "{case}: noscript content is shown");
    }
    // The control: the same document unsandboxed runs all of it.
    let server = serve();
    let mut engine = engine(&server);
    let mut page = load(&server, &mut engine, "/runs?plain");
    let want = ["external ran", "handler ran", "inline ran", "module ran"];
    run_until(&mut engine, &mut page, || server.log.lock().unwrap().len() >= want.len());
    let mut got = server.log.lock().unwrap().clone();
    got.sort();
    assert_eq!(got, want);
}

fn page_asked(server: &Server, path: &str) -> bool {
    server.asked.lock().unwrap().iter().any(|line| line.split(' ').next() == Some(path))
}

#[test]
fn the_requests_of_the_markup_are_those_of_an_opaque_origin() {
    for (case, scripts) in [("scripts", true), ("none", false)] {
        let server = serve();
        let mut engine = engine(&server);
        let mut page = load(&server, &mut engine, &format!("/resources?{case}"));
        let mut paths = vec!["/plain.css", "/cors.css", "/plain.png", "/cors.png", "/face.woff2", "/bg.png"];
        if scripts {
            paths.extend(["/plain.js", "/cors.js"]);
        }
        run_until(&mut engine, &mut page, || paths.iter().all(|path| page_asked(&server, path)));
        let asked = server.asked.lock().unwrap();
        for path in &paths {
            assert!(asked.iter().any(|line| line.starts_with(&format!("{path} "))), "{case}: {path} not asked: {asked:?}");
        }
        // (The favicon asked for may be the login page's, arriving late.)
        for line in asked.iter().filter(|line| !line.starts_with("/resources") && !line.starts_with("/favicon.ico")) {
            assert!(line.ends_with("cookie=-"), "{case}: {line}");
            let cors = ["/cors.", "/face."].iter().any(|prefix| line.starts_with(prefix));
            assert!(line.contains(if cors { "origin=null " } else { "origin=- " }), "{case}: {line}");
        }
        assert_eq!(scripts, asked.iter().any(|line| line.starts_with("/plain.js ")), "{case}: {asked:?}");
    }
}

#[test]
fn a_framed_response_is_sandboxed_by_its_own_header() {
    let server = serve();
    let mut engine = engine(&server);
    let mut page = load(&server, &mut engine, "/framing");
    assert_eq!(report(&server, &mut engine, &mut page, "scripts"), OPAQUE);
    assert!(!server.log.lock().unwrap().iter().any(|line| line.ends_with("ran")), "{:?}", server.log.lock().unwrap());
    let view = engine.eval_in_page(&mut page, "String(document.querySelector('iframe').contentDocument)");
    assert_eq!(view.trim_matches(|c| c == '\'' || c == '"'), "null");
}

#[test]
fn the_header_and_the_attribute_restrict_together() {
    let server = serve();
    let mut engine = engine(&server);
    let mut page = load(&server, &mut engine, "/attribute");
    // The attribute alone would keep the origin, the header alone the scripts.
    assert_eq!(report(&server, &mut engine, &mut page, "scripts"), OPAQUE);
    assert!(!server.log.lock().unwrap().iter().any(|line| line.ends_with("ran")), "{:?}", server.log.lock().unwrap());
}

#[test]
fn the_documents_a_sandboxed_one_creates_are_sandboxed() {
    let server = serve();
    let mut engine = engine(&server);
    let mut page = load(&server, &mut engine, "/children?scripts");
    assert_eq!(report(&server, &mut engine, &mut page, "srcdoc"), "origin:null");
    assert_eq!(report(&server, &mut engine, &mut page, "blank"), "SecurityError");
    assert_eq!(report(&server, &mut engine, &mut page, "blob"), "origin:null");
    assert_eq!(report(&server, &mut engine, &mut page, "worker"), "null origin=null,cookie=-");
}

#[test]
fn a_popup_stays_sandboxed_unless_it_may_escape() {
    for (case, escapes) in [("popups", false), ("escape", true)] {
        let server = serve();
        let mut engine = engine(&server);
        let mut page = load(&server, &mut engine, &format!("/opens?{case}"));
        let got = report(&server, &mut engine, &mut page, "popup");
        if escapes {
            assert!(got.starts_with(&unrestricted(&server.origin)), "{case}: {got}");
        } else {
            assert_eq!(got, OPAQUE, "{case}");
        }
    }
    // A popup is sandboxed by its own response too.
    let server = serve();
    let mut engine = engine(&server);
    let mut page = load(&server, &mut engine, "/openstarget");
    assert_eq!(report(&server, &mut engine, &mut page, "scripts"), OPAQUE);
}

#[test]
fn what_the_directive_does_not_allow_is_refused() {
    let server = serve();
    let mut engine = engine(&server);
    let mut page = load(&server, &mut engine, "/forbidden?scripts");
    assert_eq!(report(&server, &mut engine, &mut page, "forbidden"), "null false");
    for _ in 0..50 {
        engine.tick(&mut page);
    }
    assert!(engine.take_page_navigation(&mut page).is_none(), "a form was submitted");
    assert!(!page_asked(&server, "/probe?popup"), "{:?}", server.asked.lock().unwrap());
    assert!(!page_asked(&server, "/submitted?"), "{:?}", server.asked.lock().unwrap());
}

/// A scripted click on a `target=_blank` link opens nothing without
/// allow-popups, and does not navigate the document instead.
#[test]
fn a_scripted_link_click_opens_no_window_without_allow_popups() {
    for (case, opens) in [("scripts", false), ("popups", true)] {
        let server = serve();
        let mut engine = engine(&server);
        let mut page = load(&server, &mut engine, &format!("/links?{case}"));
        assert_eq!(report(&server, &mut engine, &mut page, "links"), "clicked");
        if opens {
            run_until(&mut engine, &mut page, || page_asked(&server, "/probe?popup"));
        }
        for _ in 0..200 {
            assert!(engine.tick(&mut page).navigation.or_else(|| engine.take_page_navigation(&mut page)).is_none(), "{case}");
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(page_asked(&server, "/probe?popup"), opens, "{case}: {:?}", server.asked.lock().unwrap());
    }
}

#[test]
fn a_reload_is_sandboxed_again() {
    let server = serve();
    let mut engine = engine(&server);
    let mut page = load(&server, &mut engine, "/reloads?scripts");
    let mut navigation = None;
    let end = Instant::now() + Duration::from_secs(20);
    while navigation.is_none() && Instant::now() < end {
        navigation = engine.tick(&mut page).navigation.or_else(|| engine.take_page_navigation(&mut page));
    }
    let request = navigation.expect("the page reloads").request;
    let rabbithole_engine::Loaded::Page(loaded) = engine.loader.load_request(&request, viewport()).unwrap() else { panic!("a page") };
    let mut page = engine.build_page(loaded, viewport());
    assert_eq!(report(&server, &mut engine, &mut page, "reloaded"), "origin:null");
}
