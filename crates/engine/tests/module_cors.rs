//! Module scripts and `crossorigin` scripts are CORS requests: another origin
//! is only read or run when its response allows it. Loopback servers only.

use rabbithole_engine::{Engine, Page, Viewport};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const VIEWPORT: Viewport = Viewport { width: 800.0, height: 600.0 };

/// (path with query, request head in lower case)
type Seen = Arc<Mutex<Vec<(String, String)>>>;

struct Server {
    origin: String,
    seen: Seen,
}

/// A response's content type, its extra header lines and its body.
type Answer = (&'static str, String, String);

fn serve(route: impl Fn(&str, &str) -> Answer + Send + Sync + 'static) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let seen: Seen = Default::default();
    let (log, route) = (seen.clone(), Arc::new(route));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let (log, route) = (log.clone(), route.clone());
            std::thread::spawn(move || {
                let mut head = Vec::new();
                let mut chunk = [0u8; 4096];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => head.extend_from_slice(&chunk[..n]),
                    }
                }
                let head = String::from_utf8_lossy(&head).to_ascii_lowercase();
                let path = head.split(' ').nth(1).unwrap_or("").to_string();
                log.lock().unwrap().push((path.clone(), head.clone()));
                let (kind, mut headers, body) = route(&path, &head);
                if !headers.contains("Cache-Control") {
                    headers.push_str("Cache-Control: no-store\r\n");
                }
                let status = if headers.contains("Location: ") { "302 Found" } else { "200 OK" };
                let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n{headers}Connection: close\r\n\r\n{body}", body.len());
            });
        }
    });
    Server { origin, seen }
}

/// The CORS headers a path asks for: `?star`, `?exact` (with credentials) or
/// none.
fn allow(path: &str, head: &str) -> String {
    let query = path.split_once('?').map_or("", |(_, q)| q);
    if query.starts_with("star") {
        "Access-Control-Allow-Origin: *\r\n".into()
    } else if query.starts_with("exact") {
        let origin = head.lines().find_map(|l| l.strip_prefix("origin: ")).unwrap_or("null").trim();
        format!("Access-Control-Allow-Origin: {origin}\r\nAccess-Control-Allow-Credentials: true\r\n")
    } else {
        String::new()
    }
}

/// The other origin: modules of every type and classic scripts that record
/// that they ran.
fn other() -> Server {
    serve(|path, head| {
        let name = path.split('?').next().unwrap_or(path);
        let (kind, body) = match name {
            "/m.js" => ("text/javascript", "export const v = 'read';".to_string()),
            "/d.json" => ("application/json", "{\"v\":\"read\"}".to_string()),
            "/s.css" => ("text/css", ".read{color:red}".to_string()),
            "/t.txt" => ("text/plain", "read".to_string()),
            "/parent.js" => ("text/javascript", "import { v } from './m.js?exact&child'; window.ran.push(v);".to_string()),
            _ => ("text/javascript", format!("(window.ran = window.ran || []).push('{}');", path.split_once('?').map_or("", |(_, q)| q))),
        };
        (kind, allow(path, head), body)
    })
}

/// A page on its own origin with `body`.
fn own(body: String) -> Server {
    serve(move |path, _| match path.split('?').next().unwrap_or(path) {
        "/m.js" => ("text/javascript", String::new(), "export const v = 'read';".into()),
        "/login" => ("text/html", "Set-Cookie: strict=s; SameSite=Strict; Path=/\r\nSet-Cookie: lax=l; Path=/\r\n".into(), "in".into()),
        _ => ("text/html", String::new(), body.clone()),
    })
}

fn engine() -> Engine {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.loader.fetcher.cookies = Some(Arc::new(Mutex::new(rabbithole_net::cookies::CookieJar::new())));
    engine
}

fn eval(engine: &Engine, page: &mut Page, js: &str) -> String {
    engine.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

fn wait(engine: &Engine, page: &mut Page, condition: &str) {
    let end = Instant::now() + Duration::from_secs(20);
    while Instant::now() < end {
        if engine.eval_in_page(page, condition) == "true" {
            return;
        }
        engine.tick(page);
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("condition did not settle: {condition}; console={:?}", page.take_console());
}

fn head_of(server: &Server, path: &str) -> String {
    let seen = server.seen.lock().unwrap();
    seen.iter().find(|(p, _)| p == path).unwrap_or_else(|| panic!("{path} was not requested: {:?}", seen.iter().map(|(p, _)| p).collect::<Vec<_>>())).1.clone()
}

const KINDS: [(&str, &str, &str); 4] = [
    ("/m.js", "", "m.v"),
    ("/d.json", "with { type: 'json' }", "m.default.v"),
    ("/s.css", "with { type: 'css' }", "m.default.cssRules[0].selectorText.slice(1)"),
    ("/t.txt", "with { type: 'text' }", "m.default"),
];

#[test]
fn imports_of_another_origin_need_cors() {
    let far = other();
    let base = far.origin.clone();
    let mut script = "<!doctype html><body><script>window.got = {}; window.done = 0;".to_string();
    let mut statics = String::new();
    let mut expected = Vec::new();
    for (i, (path, attr, read)) in KINDS.iter().enumerate() {
        let ty = attr.strip_prefix("with ").map_or(String::new(), |a| format!(", {{ with: {a} }}"));
        for (answer, outcome) in [("none", "refused"), ("star", "read")] {
            script.push_str(&format!("import('{base}{path}?{answer}&d'{ty}).then(m => got.d{i}{answer} = {read}, () => got.d{i}{answer} = 'refused').finally(() => done++);"));
            statics.push_str(&format!("<script type=module>import * as m from '{base}{path}?{answer}&s' {attr}; got.s{i}{answer} = {read}; done++;</script>"));
            expected.push((format!("d{i}{answer}"), outcome));
            expected.push((format!("s{i}{answer}"), outcome));
        }
    }
    let page_server = own(format!("{script}</script>{statics}"));
    let mut engine = engine();
    let mut page = engine.load(&format!("{}/", page_server.origin), VIEWPORT).unwrap();
    // (A graph that fails to fetch leaves its inline script unrun, so the four
    // refused static ones never set their result.)
    wait(&engine, &mut page, "done >= 12");
    for _ in 0..100 {
        engine.tick(&mut page);
    }
    for (key, outcome) in expected {
        let got = eval(&engine, &mut page, &format!("String(got.{key})"));
        let want = if outcome == "read" { "read" } else if key.starts_with('s') { "undefined" } else { "refused" };
        assert_eq!(got, want, "{key}");
    }
    let head = head_of(&far, "/m.js?star&d");
    assert!(head.contains("sec-fetch-mode: cors") && head.contains(&format!("origin: {}", page_server.origin)), "{head}");
}

/// The imports of a worker made from an object URL are its creator's origin's:
/// another origin needs CORS and gets no cookies.
#[test]
fn imports_of_an_object_url_worker_are_requests_of_its_origin() {
    let far = other();
    let base = far.origin.clone();
    let page_server = own(format!("<!doctype html><body><script>window.got = []; for (const q of ['none', 'star']) {{ \
        const w = new Worker(URL.createObjectURL(new Blob([`import {{ v }} from '{base}/m.js?${{q}}'; postMessage(v)`], {{ type: 'text/javascript' }})), {{ type: 'module' }}); \
        w.onmessage = () => got.push(q + ' read'); w.onerror = () => got.push(q + ' refused'); }}</script>"));
    let mut engine = engine();
    // Cookies of the other server's host (cookies do not tell ports apart).
    let mut login = engine.load(&format!("{}/login", page_server.origin), VIEWPORT).unwrap();
    engine.tick(&mut login);
    let mut page = engine.load(&format!("{}/", page_server.origin), VIEWPORT).unwrap();
    wait(&engine, &mut page, "got.length === 2");
    assert_eq!(eval(&engine, &mut page, "got.sort().join()"), "none refused,star read");
    for q in ["none", "star"] {
        let head = head_of(&far, &format!("/m.js?{q}"));
        assert!(!head.contains("cookie:"), "{head}");
        assert!(head.contains(&format!("origin: {}", page_server.origin)), "{head}");
    }
}

#[test]
fn script_elements_with_cors_run_only_what_is_allowed() {
    let far = other();
    let base = far.origin.clone();
    let cases = [
        ("", "none&plain", true),
        ("type=module", "none&module", false),
        ("type=module", "star&module", true),
        ("crossorigin", "none&anonymous", false),
        ("crossorigin", "star&anonymous", true),
        ("crossorigin=use-credentials", "star&credentials", false),
        ("crossorigin=use-credentials", "exact&credentials", true),
    ];
    let mut body = "<!doctype html><body><script>window.ran = []; window.failed = [];</script>".to_string();
    for (attr, q, _) in cases {
        body.push_str(&format!("<script {attr} src='{base}/r.js?{q}&markup' onerror=\"failed.push('{q}&markup')\"></script>"));
        let attr = match attr { "" => "", "type=module" => "s.type = 'module';", "crossorigin" => "s.crossOrigin = '';", _ => "s.crossOrigin = 'use-credentials';" };
        body.push_str(&format!("<script>{{ const s = document.createElement('script'); {attr} s.src = '{base}/r.js?{q}&inserted'; s.onerror = () => failed.push('{q}&inserted'); document.body.append(s); }}</script>"));
    }
    let page_server = own(body);
    let mut engine = engine();
    let mut login = engine.load(&format!("{}/login", page_server.origin), VIEWPORT).unwrap();
    engine.tick(&mut login);
    let mut page = engine.load(&format!("{}/", page_server.origin), VIEWPORT).unwrap();
    wait(&engine, &mut page, &format!("ran.length + failed.length >= {}", cases.len() * 2));
    for (_, q, runs) in cases {
        for how in ["markup", "inserted"] {
            let key = format!("{q}&{how}");
            let got = eval(&engine, &mut page, &format!("[ran.includes('{key}'), failed.includes('{key}')].join()"));
            assert_eq!(got, format!("{runs},{}", !runs), "{key}");
        }
    }
    assert!(head_of(&far, "/r.js?exact&credentials&markup").contains("cookie:"));
    assert!(!head_of(&far, "/r.js?star&anonymous&markup").contains("cookie:"));
}

#[test]
fn imports_of_a_module_with_credentials_send_them_too() {
    let far = other();
    let base = far.origin.clone();
    let page_server = own(format!("<!doctype html><body><script>window.ran = [];</script><script type=module crossorigin=use-credentials src='{base}/parent.js?exact'></script>"));
    let mut engine = engine();
    let mut login = engine.load(&format!("{}/login", page_server.origin), VIEWPORT).unwrap();
    engine.tick(&mut login);
    let mut page = engine.load(&format!("{}/", page_server.origin), VIEWPORT).unwrap();
    wait(&engine, &mut page, "ran.length === 1");
    assert!(head_of(&far, "/m.js?exact&child").contains("cookie:"));
}

/// A CORS load after a no-CORS load of the same cacheable URL goes by the
/// ordinary HTTP cache, as in Chrome: the stored answer serves it unless its
/// `Vary` says it was for another request.
#[test]
fn a_cors_load_after_a_no_cors_one_goes_by_the_stored_answer() {
    // (server, requests in all, "ran failed")
    for (vary, always, requests, outcome) in [
        // Stored without the header: refused, without asking again.
        (false, false, 1, "1 1"),
        // `Vary: Origin`: asked again, and allowed.
        (true, false, 2, "2 0"),
        // Stored with the header: used without asking.
        (false, true, 1, "2 0"),
    ] {
        let far = serve(move |_, head| {
            let allow = if always || head.contains("\norigin: ") { "Access-Control-Allow-Origin: *\r\n" } else { "" };
            let vary = if vary { "Vary: Origin\r\n" } else { "" };
            ("text/javascript", format!("Cache-Control: max-age=600\r\n{vary}{allow}"), "window.ran++;".into())
        });
        let base = far.origin.clone();
        let page_server = own(format!("<!doctype html><body><script>window.ran = 0; window.failed = 0; \
            function add(cors) {{ const s = document.createElement('script'); if (cors) s.crossOrigin = ''; s.src = '{base}/lib.js'; \
            s.onerror = () => failed++; document.body.append(s); }} add(false);</script>"));
        let mut engine = engine();
        let mut page = engine.load(&format!("{}/", page_server.origin), VIEWPORT).unwrap();
        wait(&engine, &mut page, "ran === 1");
        eval(&engine, &mut page, "add(true)");
        wait(&engine, &mut page, "ran + failed === 2");
        assert_eq!(eval(&engine, &mut page, "ran + ' ' + failed"), outcome, "vary={vary} always={always}");
        assert_eq!(far.seen.lock().unwrap().len(), requests, "vary={vary} always={always}");
    }
}

/// A module fetched for one origin is not another's: each document and worker
/// asks for its own.
#[test]
fn a_module_one_origin_read_is_not_given_to_another() {
    // Allows the one origin the query names.
    let far = serve(|path, _| {
        let allowed = path.split_once("?for=").map_or(String::new(), |(_, origin)| origin.to_string());
        ("text/javascript", format!("Cache-Control: max-age=600\r\nAccess-Control-Allow-Origin: {allowed}\r\n"), "export const v = 'read';".into())
    });
    let far_origin = far.origin.clone();
    let framed = own(format!("<!doctype html><body><script>const url = location.hash.slice(1); \
        import(url).then(() => parent.postMessage('frame read', '*'), () => parent.postMessage('frame refused', '*'));</script>"));
    let framed_origin = framed.origin.clone();
    let page_server = own(format!("<!doctype html><body><script>window.got = []; onmessage = e => got.push(e.data); \
        const url = '{far_origin}/m.js?for=' + location.origin; \
        import(url).then(() => {{ got.push('page read'); \
            const f = document.createElement('iframe'); f.src = '{framed_origin}/#' + url; document.body.append(f); \
            const code = `import(\'${{url}}\').then(() => postMessage('worker read'), () => postMessage('worker refused'))`; \
            new Worker('data:text/javascript,' + encodeURIComponent(code)).onmessage = e => got.push(e.data); \
        }}, () => got.push('page refused'));</script>"));
    let mut engine = engine();
    let mut page = engine.load(&format!("{}/", page_server.origin), VIEWPORT).unwrap();
    wait(&engine, &mut page, "got.length === 3");
    assert_eq!(eval(&engine, &mut page, "got.sort().join()"), "frame refused,page read,worker refused");
}

/// An opaque response a service worker hands to a module worker's script
/// request is a network error. (Module imports and script elements do not go
/// through service workers here.)
#[test]
fn a_service_workers_opaque_response_is_not_a_module() {
    let far = other();
    let far_origin = far.origin.clone();
    let worker = format!("oninstall = () => skipWaiting(); onactivate = e => e.waitUntil(clients.claim()); \
        onfetch = e => {{ const q = new URL(e.request.url).search; \
            if (q === '?fetched') e.respondWith(fetch('{far_origin}/m.js?none', {{ mode: 'no-cors' }})); \
            if (q === '?stored') e.respondWith(caches.open('c').then(async c => {{ \
                await c.put('/kept', await fetch('{far_origin}/m.js?none2', {{ mode: 'no-cors' }})); return c.match('/kept'); }})); \
            if (q === '?made') e.respondWith(new Response(\"postMessage('read')\", {{ headers: {{ 'content-type': 'text/javascript' }} }})); }};");
    let body = "<!doctype html><body><script>window.got = []; \
        navigator.serviceWorker.register('/sw.js'); navigator.serviceWorker.oncontrollerchange = () => { \
            for (const q of ['fetched', 'stored', 'made']) { \
                const w = new Worker('/w.js?' + q, { type: 'module' }); \
                w.onmessage = e => got.push(q + ' ' + e.data); w.onerror = () => got.push(q + ' refused'); } };</script>";
    let page_server = serve(move |path, _| match path {
        "/sw.js" => ("text/javascript", String::new(), worker.clone()),
        p if p.starts_with("/w.js") => ("text/javascript", String::new(), "postMessage('from the network')".into()),
        _ => ("text/html", String::new(), body.into()),
    });
    let mut engine = engine();
    let mut page = engine.load(&format!("{}/", page_server.origin), VIEWPORT).unwrap();
    wait(&engine, &mut page, "got.length === 3");
    assert_eq!(eval(&engine, &mut page, "got.sort().join()"), "fetched refused,made read,stored refused");
}

/// Every hop of a redirect has to allow the importer, also a hop on its own
/// origin that leads elsewhere.
#[test]
fn every_hop_of_a_redirect_has_to_allow_the_importer() {
    let far = serve(|path, _| {
        let (name, query) = path.split_once('?').unwrap_or((path, ""));
        let (hop, last) = query.split_once('.').unwrap_or((query, ""));
        let allow = if hop == "star" { "Access-Control-Allow-Origin: *\r\n" } else { "" };
        match name {
            "/go-module" => ("text/plain", format!("{allow}Location: /m.js?{last}\r\n"), String::new()),
            "/go-script" => ("text/plain", format!("{allow}Location: /r.js?{last}\r\n"), String::new()),
            "/m.js" => ("text/javascript", allow.into(), "export const v = 'read';".into()),
            _ => ("text/javascript", allow.into(), "window.ran++;".into()),
        }
    });
    let base = far.origin.clone();
    let target = far.origin.clone();
    let body = format!("<!doctype html><body><script>window.got = []; window.ran = 0; \
        for (const q of ['star.star', 'none.star', 'star.none']) {{ \
            import('{base}/go-module?' + q).then(() => got.push('import ' + q + ' read'), () => got.push('import ' + q + ' refused')); \
            const s = document.createElement('script'); s.crossOrigin = ''; s.src = '{base}/go-script?' + q; \
            s.onload = () => got.push('script ' + q + ' read'); s.onerror = () => got.push('script ' + q + ' refused'); document.body.append(s); }} \
        for (const q of ['star', 'none']) \
            import('/away?' + q).then(() => got.push('away ' + q + ' read'), () => got.push('away ' + q + ' refused'));</script>");
    let page_server = serve(move |path, _| match path.split_once('?') {
        Some(("/away", q)) => ("text/plain", format!("Location: {target}/m.js?{q}\r\n"), String::new()),
        _ => ("text/html", String::new(), body.clone()),
    });
    let mut engine = engine();
    let mut page = engine.load(&format!("{}/", page_server.origin), VIEWPORT).unwrap();
    wait(&engine, &mut page, "got.length === 8");
    let expected = "away none refused,away star read,import none.star refused,import star.none refused,import star.star read,\
        script none.star refused,script star.none refused,script star.star read";
    assert_eq!(eval(&engine, &mut page, "got.sort().join()"), expected);
    assert_eq!(eval(&engine, &mut page, "ran"), "1");
}

/// An `about:srcdoc` document asks as its parent's origin, a sandboxed one as
/// an opaque origin.
#[test]
fn srcdoc_and_sandboxed_documents_ask_with_their_own_origin() {
    let far = other();
    let base = far.origin.clone();
    let frame = |name: &str, sandbox: &str| {
        let script = format!("for (const q of ['none', 'exact']) import('{base}/m.js?' + q + '&{name}')\
            .then(() => parent.postMessage('{name} ' + q + ' read', '*'), () => parent.postMessage('{name} ' + q + ' refused', '*'));");
        format!("<iframe {sandbox} srcdoc=\"<script>{script}</script>\"></iframe>")
    };
    let page_server = own(format!("<!doctype html><body><script>window.got = []; onmessage = e => got.push(e.data);</script>{}{}",
        frame("srcdoc", ""), frame("sandboxed", "sandbox='allow-scripts'")));
    let mut engine = engine();
    let mut page = engine.load(&format!("{}/", page_server.origin), VIEWPORT).unwrap();
    wait(&engine, &mut page, "got.length === 4");
    assert_eq!(eval(&engine, &mut page, "got.sort().join()"), "sandboxed exact read,sandboxed none refused,srcdoc exact read,srcdoc none refused");
    for (name, origin) in [("srcdoc", page_server.origin.as_str()), ("sandboxed", "null")] {
        let head = head_of(&far, &format!("/m.js?exact&{name}"));
        assert!(head.contains(&format!("origin: {origin}\r\n")) && !head.contains("cookie:"), "{head}");
    }
}

/// Every way a document with an opaque origin loads a module: it runs when the
/// response allows any origin or "null", and not without permission.
#[test]
fn opaque_documents_run_the_modules_they_may_read() {
    let far = serve(|path, head| {
        let name = path.split_once('?').map_or("", |(_, q)| q);
        ("text/javascript", allow(path, head), format!("parent.postMessage('{name}', '*'); export const v = 1;"))
    });
    let base = far.origin.clone();
    // The markup never says which permission it hopes for.
    let modules = move |frame: &str| {
        let mut out = String::new();
        for allowed in ["star", "exact", "none"] {
            let at = |kind: &str| format!("{base}/{kind}.js?{allowed}&{kind}&{frame}");
            out.push_str(&format!("<script type=module src='{}'></script>", at("parsed")));
            out.push_str(&format!("<script type=module crossorigin src='{}'></script>", at("anonymous")));
            out.push_str(&format!("<script type=module crossorigin=use-credentials src='{}'></script>", at("credentials")));
            out.push_str(&format!("<script type=module>import '{}';</script>", at("static")));
            out.push_str(&format!("<script>import('{}').catch(() => 0);</script>", at("dynamic")));
            out.push_str(&format!("<link rel=modulepreload href='{0}'><script type=module src='{0}'></script>", at("preloaded")));
        }
        out
    };
    let page_server = serve(move |path, _| match path {
        "/header" => ("text/html", "Content-Security-Policy: sandbox allow-scripts\r\n".into(), format!("<!doctype html><body>{}", modules("header"))),
        _ => ("text/html", String::new(), format!("<!doctype html><body><script>window.got = []; onmessage = e => got.push(e.data);</script>\
            <iframe sandbox='allow-scripts' srcdoc=\"{}\"></iframe><iframe src='/header'></iframe>", modules("srcdoc"))),
    });
    let mut engine = engine();
    let mut page = engine.load(&format!("{}/", page_server.origin), VIEWPORT).unwrap();
    let mut expected = Vec::new();
    for frame in ["srcdoc", "header"] {
        for kind in ["anonymous", "credentials", "dynamic", "parsed", "preloaded", "static"] {
            expected.push(format!("exact&{kind}&{frame}"));
            // "*" is no permission for a request with credentials.
            if kind != "credentials" { expected.push(format!("star&{kind}&{frame}")); }
        }
    }
    expected.sort();
    wait(&engine, &mut page, &format!("got.length >= {}", expected.len()));
    let end = Instant::now() + Duration::from_secs(20);
    while far.seen.lock().unwrap().iter().map(|(path, _)| path).collect::<std::collections::HashSet<_>>().len() < 36 && Instant::now() < end {
        engine.tick(&mut page);
    }
    // Time for anything that should not run to do so.
    let end = Instant::now() + Duration::from_millis(300);
    while Instant::now() < end {
        engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(eval(&engine, &mut page, "got.sort().join()"), expected.join(","));
    let seen = far.seen.lock().unwrap();
    assert_eq!(seen.iter().map(|(path, _)| path).collect::<std::collections::HashSet<_>>().len(), 36);
    for (path, head) in seen.iter() {
        assert!(head.contains("origin: null\r\n") && !head.contains("cookie:"), "{path}: {head}");
    }
}

/// A classic script of another origin loaded without CORS tells the page only
/// that it failed, whatever the page has put in the way.
#[test]
fn errors_of_a_no_cors_script_of_another_origin_are_muted() {
    let script = |path: &str| match path.split_once('?').map_or("", |(_, q)| q.split('&').nth(1).unwrap_or("")) {
        "parse" => "let secret = ;".to_string(),
        _ => "throw new TypeError('secret');".to_string(),
    };
    let far = serve(move |path, head| ("text/javascript", allow(path, head), script(path)));
    let base = far.origin.clone();
    // (what the script is, its attribute, its address, its errors are muted)
    let cases = [
        ("parsed", "", format!("{base}/a.js?none&throw"), true),
        ("parsed_syntax", "", format!("{base}/b.js?none&parse"), true),
        ("deferred", "defer", format!("{base}/c.js?none&throw"), true),
        ("anonymous", "crossorigin", format!("{base}/d.js?star&throw"), false),
        ("own", "", "/own.js".to_string(), false),
    ];
    let mut body = "<!doctype html><body><script>window.seen = []; window.taken = []; \
        for (const key of ['stack', 'message', 'name']) Object.defineProperty(Object.getPrototypeOf(TypeError.prototype), key, \
            { configurable: true, get() { taken.push(this); return ''; } }); \
        console.error = (...all) => taken.push(...all); \
        onerror = (message, file, line, column, error) => { seen.push([message, file, line, column, error === null || error === undefined ? 'none' : 'error'].join('|')); };</script>"
        .to_string();
    for (_, attr, src, _) in &cases {
        body.push_str(&format!("<script {attr} src='{src}'></script>"));
    }
    body.push_str(&format!("<script>const s = document.createElement('script'); s.src = '{base}/e.js?none&throw'; document.body.append(s);</script>"));
    // A sandboxed document's origin is nobody's: the server it came from is
    // another origin for it too.
    body.push_str("<script>window.boxed = []; onmessage = e => boxed.push(e.data);</script><iframe sandbox='allow-scripts' src='/boxed'></iframe>");
    let page_server = serve(move |path, _| match path {
        "/own.js" => ("text/javascript", String::new(), "throw new TypeError('secret');".into()),
        "/boxed" => ("text/html", String::new(), "<!doctype html><body><script>onerror = (message, file, line) => parent.postMessage([message, file, line].join('|'), '*');</script>\
            <script src='/own.js'></script>".into()),
        _ => ("text/html", String::new(), body.clone()),
    });
    let mut engine = engine();
    let mut page = engine.load(&format!("{}/", page_server.origin), VIEWPORT).unwrap();
    wait(&engine, &mut page, "seen.length === 6 && boxed.length === 1");
    assert_eq!(eval(&engine, &mut page, "boxed[0]"), "Script error.||0");
    let muted = eval(&engine, &mut page, "seen.filter(s => s === 'Script error.||0|0|none').length");
    assert_eq!(muted, "4", "{}", eval(&engine, &mut page, "seen.join(' ; ')"));
    // The others say where they failed.
    for name in ["/d.js", "/own.js"] {
        assert_eq!(eval(&engine, &mut page, &format!("seen.some(s => s.includes('{name}') && s.endsWith('|error'))")), "true", "{name}");
    }
    // Muted exceptions never reach the page's getters or console.
    assert_eq!(eval(&engine, &mut page, "taken.filter(x => String(x && x.constructor && x.constructor.name).includes('SyntaxError')).length"), "0");
}

/// Muting belongs to the script: what its functions throw later, and what
/// code they compile throws, is muted too. An error that the page's own
/// function throws is not, even if a muted script called it.
#[test]
fn a_script_stays_muted_after_it_has_run() {
    // Each statement fails once, later or in a job.
    let errors = [
        "setTimeout(() => { throw new Error('private'); })",
        "setTimeout(\"throw new Error('private')\")",
        "setTimeout(() => { throw 'private'; })",
        "setTimeout(() => { throw { name: 'private' }; })",
        "setTimeout(() => { undefined.private; })",
        "setTimeout(() => { JSON.parse('private'); })",
        "eval(\"setTimeout(() => { throw new Error('private'); })\")",
        "(0, eval)(\"setTimeout(() => { throw new Error('private'); })\")",
        "setTimeout(new Function(\"throw new Error('private')\"))",
        "setTimeout(() => { class Mine extends TypeError {} throw new Mine('private'); })",
        "setTimeout(() => { document.querySelector('private!'); })",
        "requestAnimationFrame(() => { throw new Error('private'); })",
        "addEventListener('ping', () => { throw new Error('private'); })",
        "document.body.onclick = () => { throw 'private'; }",
        "new MutationObserver(() => { throw new Error('private'); }).observe(document.body, { attributes: true })",
        "new ResizeObserver(() => { throw new Error('private'); }).observe(document.body)",
        "new PerformanceObserver(() => { throw new Error('private'); }).observe({ entryTypes: ['mark'] })",
        "realReport(new Error('private'))",
        "Promise.resolve().then(() => { throw { name: 'private' }; }).catch(realReport)",
    ];
    // These reach no listener: muted rejections, and errors in a microtask,
    // which only the console hears of.
    let silent = [
        "queueMicrotask(() => { throw new Error('private'); })",
        "Promise.reject(new Error('private'))",
        "Promise.reject('private')",
        "Promise.reject({ name: 'private' })",
        "(async () => { throw 'private'; })()",
        "(async () => { await 0; throw new Error('private'); })()",
        "Promise.resolve().then(() => { throw 'private'; }).then(() => {}).finally(() => {})",
        "Promise.all([Promise.resolve().then(() => { throw 'private'; })])",
        "new Promise((_, reject) => setTimeout(reject, 0, 'private'))",
    ];
    let expected = errors.len();
    let far = serve(move |path, head| {
        let body = if path.starts_with("/late.js") { errors.iter().chain(&silent).map(|s| format!("{s};\n")).collect::<String>() + "setTimeout(() => ofThePage());" } else { String::new() };
        ("text/javascript", allow(path, head), body)
    });
    let page_server = own(format!("<!doctype html><body><script>window.seen = []; window.rejected = []; window.taken = []; \
        const realReport = reportError; reportError = console.error = (...all) => taken.push(...all.map(String)); \
        onerror = (message, file, line, column, error) => {{ seen.push([message, file, line, column, error].join('|')); }}; \
        onunhandledrejection = e => {{ rejected.push(String(e.reason)); e.preventDefault(); }}; onrejectionhandled = e => rejected.push('handled'); \
        function ofThePage() {{ throw new Error('mine'); }}</script>\
        <script src='{}/late.js?none'></script>\
        <script>document.body.id = 'changed'; performance.mark('m'); dispatchEvent(new Event('ping')); document.body.click(); \
        setTimeout(() => {{ throw new Error('own'); }}); Promise.reject('own rejection'); </script>", far.origin));
    let mut engine = engine();
    let mut page = engine.load(&format!("{}/", page_server.origin), VIEWPORT).unwrap();
    let muted = "seen.filter(s => s === 'Script error.||0|0|').length";
    let settled = format!("{muted} >= {expected} && seen.some(s => s.includes('own')) && seen.some(s => s.includes('mine'))");
    let end = Instant::now() + Duration::from_secs(10);
    while engine.eval_in_page(&mut page, &settled) != "true" && Instant::now() < end {
        engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(2));
    }
    // (The console names the line of each error, for whoever reads a failure.)
    let console = page.take_console();
    let all = eval(&engine, &mut page, "[...seen, '--', ...rejected, '--', ...taken].join(' ; ')");
    assert!(!all.contains("private"), "{all}");
    assert_eq!(eval(&engine, &mut page, muted), expected.to_string(), "{all} {console:?}");
    // The page's own errors keep their details.
    assert_eq!(eval(&engine, &mut page, "seen.filter(s => /^(Uncaught )?(Error: )?(own|mine)\\|http.*Error: (own|mine)$/.test(s)).length"), "2", "{all}");
    assert_eq!(eval(&engine, &mut page, "rejected.join()"), "own rejection", "{all}");
}

/// A site reads the errors of its own scripts on another origin: with
/// `crossorigin` and CORS headers they keep every detail, whenever they come.
#[test]
fn a_script_allowed_by_cors_reports_late_errors_in_full() {
    let late = "setTimeout(() => { throw new TypeError('timer'); });\n\
        addEventListener('ping', () => { throw new Error('listener'); });\nPromise.reject(new Error('rejection'));\n\
        (async () => { await 0; throw 'primitive'; })();\nsetTimeout(() => reportError(new Error('reported')));";
    let far = serve(move |path, head| ("text/javascript", allow(path, head), if path.starts_with("/muted") { "setTimeout(() => { throw new Error('hidden'); });".to_string() } else { late.to_string() }));
    let page_server = own(format!("<!doctype html><body><script>window.seen = []; window.rejected = []; \
        onerror = (message, file, line, column, error) => {{ seen.push([message, file, line > 0, error instanceof Error].join('|')); return true; }}; \
        onunhandledrejection = e => {{ rejected.push(String(e.reason)); e.preventDefault(); }};</script>\
        <script src='{0}/muted.js?none'></script><script crossorigin src='{0}/late.js?star'></script><script crossorigin=use-credentials src='{0}/late.js?exact'></script>\
        <script>dispatchEvent(new Event('ping'));</script>", far.origin));
    let mut engine = engine();
    let mut page = engine.load(&format!("{}/", page_server.origin), VIEWPORT).unwrap();
    wait(&engine, &mut page, "seen.length >= 7 && rejected.length >= 4");
    let all = eval(&engine, &mut page, "[...seen, '--', ...rejected].join(' ; ')");
    for message in ["timer", "listener", "reported"] {
        let full = format!("seen.filter(s => s.split('|')[0].includes('{message}') && s.includes('/late.js?') && s.endsWith('|true|true')).length");
        assert_eq!(eval(&engine, &mut page, &full), "2", "{message}: {all}");
    }
    assert_eq!(eval(&engine, &mut page, "seen.filter(s => s.startsWith('Script error.|')).length"), "1", "{all}");
    assert_eq!(eval(&engine, &mut page, "rejected.sort().join()"), "Error: rejection,Error: rejection,primitive,primitive", "{all}");
}

/// Muted errors go by the whole redirect chain, not only by the URL the
/// script came from in the end.
#[test]
fn errors_stay_muted_through_redirects_between_origins() {
    // `/out?<own origin>`: on to that origin's script; `/back.js`: a script.
    let far = serve(|path, _| match path.split_once('?') {
        Some(("/back", own)) => ("text/plain", format!("Location: {own}/own.js?there-and-back\r\n"), String::new()),
        Some(("/home", own)) => ("text/plain", format!("Location: {}/own.js?sent-home\r\n", own.split('&').next().unwrap_or(own)), String::new()),
        _ => ("text/javascript", String::new(), "throw new TypeError('secret');".into()),
    });
    let base = far.origin.clone();
    let page_server = serve(move |path, head| {
        let host = head.lines().find_map(|l| l.strip_prefix("host: ")).unwrap_or("").trim();
        match path.split('?').next().unwrap_or(path) {
            "/own.js" => ("text/javascript", String::new(), "throw new TypeError('secret');".into()),
            // Own origin, then the other one, then own again.
            "/leave" => ("text/plain", format!("Location: {base}/back?http://{host}\r\n"), String::new()),
            "/stay" => ("text/plain", "Location: /own.js?stayed\r\n".into(), String::new()),
            _ => ("text/html", String::new(), format!("<!doctype html><body><script>window.seen = []; \
                onerror = message => {{ seen.push(message); }};</script>\
                <script src='/leave'></script><script src='{base}/home?http://{host}'></script><script src='/stay'></script>\
                <script>for (const src of ['/leave?later', '{base}/home?http://{host}&later', '/stay?later']) {{ \
                    const s = document.createElement('script'); s.src = src; document.body.append(s); }}</script>")),
        }
    });
    let mut engine = engine();
    let mut page = engine.load(&format!("{}/", page_server.origin), VIEWPORT).unwrap();
    wait(&engine, &mut page, "seen.length === 6");
    let got = eval(&engine, &mut page, "seen.sort().join()");
    assert_eq!(got.matches("Script error.").count(), 4, "{got}");
    assert_eq!(got.matches("secret").count(), 2, "{got}");
}

/// A data: worker's origin is opaque: its fetches and `import()`s are not its
/// creator's requests. The static imports of its own module script are, as
/// HTML fetches that graph for the creator.
#[test]
fn a_data_worker_asks_as_an_opaque_origin() {
    let page_server = own("<!doctype html><body><script>window.got = []; \
        for (const [name, type, code] of [['module', 'module', `import { v } from '${location.origin}/m.js?import'; postMessage('read')`], \
            ['fetch', 'classic', `fetch('${location.origin}/data').then(() => postMessage('read'), () => postMessage('refused'))`]]) { \
            const w = new Worker('data:text/javascript,' + encodeURIComponent(code), { type }); \
            w.onmessage = e => got.push(name + ' ' + e.data); w.onerror = () => got.push(name + ' refused'); }</script>".to_string());
    let mut engine = engine();
    let mut login = engine.load(&format!("{}/login", page_server.origin), VIEWPORT).unwrap();
    engine.tick(&mut login);
    let mut page = engine.load(&format!("{}/", page_server.origin), VIEWPORT).unwrap();
    wait(&engine, &mut page, "got.length === 2");
    assert_eq!(eval(&engine, &mut page, "got.sort().join()"), "fetch refused,module read");
    let head = head_of(&page_server, "/data");
    assert!(head.contains("origin: null") && !head.contains("cookie:"), "{head}");
    let head = head_of(&page_server, "/m.js?import");
    assert!(!head.contains("origin: null") && head.contains("lax=l"), "{head}");
}

#[test]
fn only_the_static_imports_of_a_data_worker_are_its_creators() {
    // Each worker has a static import with its own static import, and a
    // dynamic one with one. The nested worker's creator is a data: worker.
    let body = "<!doctype html><body><script>window.got = []; \
        const code = (who, tail) => `import '${location.origin}/static.js?${who}'; \
            const say = m => ${who === 'shared' ? 'port.postMessage(m)' : 'postMessage(m)'}; ${tail}`; \
        const dynamic = who => `import('${location.origin}/dynamic.js?${who}').then(() => say('${who} read'), () => say('${who} refused'));`; \
        const url = text => 'data:text/javascript,' + encodeURIComponent(text); \
        const d = new Worker(url(code('dedicated', dynamic('dedicated'))), { type: 'module' }); \
        d.onmessage = e => got.push(e.data); d.onerror = () => got.push('dedicated failed'); \
        const s = new SharedWorker(url(code('shared', '').replace('const say', 'let port; onconnect = e => { port = e.ports[0]; ' + dynamic('shared') + ' }; const say')), { type: 'module' }); \
        s.port.onmessage = e => got.push(e.data); s.onerror = () => got.push('shared failed'); \
        const inner = code('nested', \"postMessage('nested read')\"); \
        const n = new Worker(url(`const w = new Worker(${JSON.stringify(url(inner))}, { type: 'module' }); \
            w.onmessage = e => postMessage(e.data); w.onerror = () => postMessage('nested refused');`)); \
        n.onmessage = e => got.push(e.data);</script>";
    let page_server = serve(move |path, _| {
        let (name, who) = path.split_once('?').unwrap_or((path, ""));
        let script = |text: String| ("text/javascript", String::new(), text);
        match name {
            "/static.js" => script(format!("import './static-child.js?{who}';")),
            "/dynamic.js" => script(format!("import './dynamic-child.js?{who}';")),
            "/static-child.js" | "/dynamic-child.js" => script(String::new()),
            _ => ("text/html", String::new(), body.into()),
        }
    });
    let mut engine = engine();
    let mut page = engine.load(&format!("{}/", page_server.origin), VIEWPORT).unwrap();
    wait(&engine, &mut page, "got.length === 3");
    assert_eq!(eval(&engine, &mut page, "got.sort().join()"), "dedicated refused,nested refused,shared refused");
    for who in ["dedicated", "shared"] {
        for path in ["/static.js", "/static-child.js"] {
            let head = head_of(&page_server, &format!("{path}?{who}"));
            assert!(!head.contains("origin: null"), "{head}");
        }
        let head = head_of(&page_server, &format!("/dynamic.js?{who}"));
        assert!(head.contains("origin: null"), "{head}");
    }
    let head = head_of(&page_server, "/static.js?nested");
    assert!(head.contains("origin: null"), "{head}");
}
