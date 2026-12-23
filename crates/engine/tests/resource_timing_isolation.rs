//! Resource Timing and media errors across origins, over two loopback
//! servers: each document sees its own requests, and only what the timing
//! allow and CORS checks let it see of them.

use rabbithole_engine::net::{Request, Url};
use rabbithole_engine::{Engine, Page, Viewport};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone)]
struct Reply {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
}

fn reply(mime: &str, body: impl Into<Vec<u8>>) -> Reply {
    Reply { status: 200, headers: vec![("Content-Type", mime.into())], body: body.into() }
}

impl Reply {
    fn with(mut self, name: &'static str, value: &str) -> Reply {
        self.headers.push((name, value.into()));
        self
    }
    fn status(mut self, status: u16) -> Reply {
        self.status = status;
        self
    }
}

fn png() -> Reply {
    reply("image/png", include_bytes!("fixtures/images/red_20x10.png").to_vec())
}

fn redirect(to: &str) -> Reply {
    reply("text/plain", "").status(302).with("Location", to)
}

/// A loopback server whose routes can be filled in once both origins are
/// known; `seen` lists the paths requested.
#[derive(Clone)]
struct Server {
    origin: String,
    routes: Arc<Mutex<HashMap<String, Reply>>>,
    seen: Arc<Mutex<Vec<String>>>,
    /// Routes under `/held` are answered once this is set.
    release: Arc<(Mutex<bool>, Condvar)>,
}

impl Server {
    fn start() -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let server = Server {
            origin: format!("http://{}", listener.local_addr().unwrap()),
            routes: Arc::default(),
            seen: Arc::default(),
            release: Arc::default(),
        };
        let shared = server.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let shared = shared.clone();
                std::thread::spawn(move || {
                    stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut first = String::new();
                    if reader.read_line(&mut first).is_err() {
                        return;
                    }
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                            break;
                        }
                    }
                    let target = first.split_whitespace().nth(1).unwrap_or("/");
                    let path = target.split('?').next().unwrap().to_string();
                    shared.seen.lock().unwrap().push(path.clone());
                    if path.starts_with("/held") {
                        let (released, changed) = &*shared.release;
                        let _ = changed.wait_timeout_while(released.lock().unwrap(), Duration::from_secs(30), |r| !*r);
                    }
                    let found = shared.routes.lock().unwrap().get(&path).cloned();
                    let r = found.unwrap_or_else(|| reply("text/plain", "not found").status(404));
                    let mut head = format!("HTTP/1.1 {} X\r\nContent-Length: {}\r\nConnection: close\r\n", r.status, r.body.len());
                    for (name, value) in &r.headers {
                        head.push_str(&format!("{name}: {value}\r\n"));
                    }
                    head.push_str("\r\n");
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&r.body);
                });
            }
        });
        server
    }

    fn route(&self, path: &str, reply: Reply) {
        self.routes.lock().unwrap().insert(path.into(), reply);
    }

    fn release(&self) {
        *self.release.0.lock().unwrap() = true;
        self.release.1.notify_all();
    }

    fn requested(&self, path: &str) -> bool {
        self.seen.lock().unwrap().iter().any(|p| p == path)
    }

    fn page(&self, path: &str, html: &str) {
        // (No favicon request among a document's entries.)
        let html = html.replacen("<!doctype html>", "<!doctype html><link rel=icon href=\"data:,\">", 1);
        self.route(path, reply("text/html", html));
    }
}

const VIEWPORT: Viewport = Viewport { width: 800.0, height: 600.0 };

fn open(url: &str) -> (Engine, Page) {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    let loaded = engine.loader.load(url, VIEWPORT).expect("page loads");
    let mut page = engine.build_page(loaded, VIEWPORT);
    engine.run_page_scripts(&mut page);
    (engine, page)
}

fn eval(engine: &Engine, page: &mut Page, js: &str) -> String {
    engine.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

/// Run the page's tasks until the expression `ready` is true.
fn run_until(engine: &Engine, page: &mut Page, ready: &str) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while eval(engine, page, &format!("String(!!({ready}))")) != "true" {
        assert!(Instant::now() < deadline, "timed out waiting for {ready}");
        let _ = engine.tick(page);
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// `path status type sized redirect-marks` of every resource entry.
const DESCRIBE: &str = "function describe() { return performance.getEntriesByType('resource').map(e => \
    [new URL(e.name).pathname, e.responseStatus, e.contentType, e.transferSize > 0, e.redirectStart > 0].join(' ')).sort().join('|'); }";

#[test]
fn each_document_sees_only_its_own_requests() {
    let (a, b) = (Server::start(), Server::start());
    for path in ["/top.png", "/inner.png", "/deep.png", "/moved.png"] {
        a.route(path, png());
        b.route(path, png());
    }
    let report = |name: &str| format!(
        "<script>{DESCRIBE} addEventListener('load', () => top.postMessage(['{name}', describe()], '*'))</script>");
    a.page("/", &format!(r#"<!doctype html><script>{DESCRIBE}
        const got = {{}}; let loaded = false;
        addEventListener('message', e => got[e.data[0]] = e.data[1]);
        addEventListener('load', () => loaded = true);
        </script><img src="/top.png"><iframe src="{}/child"></iframe>"#, b.origin));
    b.page("/child", &format!(r#"<!doctype html><img src="/deep.png"><iframe src="{}/grandchild"></iframe>{}"#, a.origin, report("child")));
    a.page("/grandchild", &format!(r#"<!doctype html><img src="/inner.png">{}"#, report("grandchild")));

    let (engine, mut page) = open(&a.origin);
    run_until(&engine, &mut page, "loaded && got.child && got.grandchild");
    // The frame navigation the document started is its own entry, with
    // nothing of a cross-origin response.
    assert_eq!(eval(&engine, &mut page, "describe()"), "/child 0  false false|/top.png 200 image/png true false");
    // The child sees its image and the frame it embeds (cross-origin for it).
    assert_eq!(eval(&engine, &mut page, "got.child"), "/deep.png 200 image/png true false|/grandchild 0  false false");
    assert_eq!(eval(&engine, &mut page, "got.grandchild"), "/inner.png 200 image/png true false");
}

#[test]
fn a_frames_own_navigations_are_not_the_containers() {
    let (a, b) = (Server::start(), Server::start());
    a.page("/", &format!(r#"<!doctype html><script>let done = false; addEventListener('message', () => done = true)</script>
        <iframe src="{}/first"></iframe>"#, b.origin));
    b.page("/first", "<!doctype html><script>location.href = '/second?private=1'</script>");
    b.page("/second", "<!doctype html><script>addEventListener('load', () => parent.postMessage(1, '*'))</script>");
    let (engine, mut page) = open(&a.origin);
    run_until(&engine, &mut page, "done");
    assert_eq!(eval(&engine, &mut page, "performance.getEntriesByType('resource').map(e => e.name).join()"), format!("{}/first", b.origin));
}

#[test]
fn a_replaced_documents_requests_reach_neither_its_successor_nor_the_container() {
    let (a, b) = (Server::start(), Server::start());
    for path in ["/one.png", "/two.png", "/held.png", "/held-removed.png"] {
        b.route(path, png());
    }
    let report = format!("<script>{DESCRIBE} addEventListener('message', () => parent.postMessage(describe(), '*'));
        addEventListener('load', () => parent.postMessage('loaded', '*'))</script>");
    // The first document leaves a request unanswered behind it.
    b.page("/one", &format!("<!doctype html><img src=\"/one.png\"><script>addEventListener('load', () => new Image().src = '/held.png')</script>{report}"));
    b.page("/two", &format!("<!doctype html><img src=\"/two.png\">{report}"));
    b.page("/gone", "<!doctype html><script>new Image().src = '/held-removed.png'</script>");
    a.page("/", &format!(r#"<!doctype html><script>{DESCRIBE} let loads = 0, reply = null;
        addEventListener('message', e => {{ if (e.data === 'loaded') loads++; else reply = e.data; }})</script>
        <iframe id=f src="{b}/one"></iframe><iframe id=g src="{b}/gone"></iframe>"#, b = b.origin));
    let (engine, mut page) = open(&a.origin);
    run_until(&engine, &mut page, "loads === 1");
    let deadline = Instant::now() + Duration::from_secs(30);
    while !(b.requested("/held.png") && b.requested("/held-removed.png")) {
        assert!(Instant::now() < deadline);
        let _ = engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(5));
    }
    eval(&engine, &mut page, &format!("g.remove(); f.src = '{}/two'", b.origin));
    run_until(&engine, &mut page, "loads === 2");
    b.release();
    eval(&engine, &mut page, "setTimeout(() => f.contentWindow.postMessage(1, '*'), 200)");
    run_until(&engine, &mut page, "reply !== null");
    assert_eq!(eval(&engine, &mut page, "reply"), "/two.png 200 image/png true false");
    // The container changing `src` is its navigation too.
    assert_eq!(eval(&engine, &mut page, "performance.getEntriesByType('resource').map(e => new URL(e.name).pathname).sort().join()"), "/gone,/one,/two");
}

#[test]
fn scripts_show_status_only_when_their_crossorigin_request_is_allowed() {
    let (a, b) = (Server::start(), Server::start());
    let script = || reply("text/javascript", "void 0");
    b.route("/plain.js", script().with("Access-Control-Allow-Origin", "*"));
    b.route("/cors.js", script().with("Access-Control-Allow-Origin", &a.origin));
    b.route("/added.js", script().with("Access-Control-Allow-Origin", "*"));
    b.route("/added-plain.js", script().with("Access-Control-Allow-Origin", "*"));
    a.page("/", &format!(r#"<!doctype html><script>{DESCRIBE} let loaded = false; addEventListener('load', () => loaded = true);
        for (const [path, cors] of [['/added.js', true], ['/added-plain.js', false]]) {{
            const s = document.createElement('script'); if (cors) s.crossOrigin = 'anonymous';
            s.src = '{b}' + path; document.head.appendChild(s);
        }}</script>
        <script src="{b}/plain.js"></script><script crossorigin src="{b}/cors.js"></script>"#, b = b.origin));
    let (engine, mut page) = open(&a.origin);
    run_until(&engine, &mut page, "loaded && performance.getEntriesByType('resource').length === 4");
    assert_eq!(eval(&engine, &mut page, "describe()").split('|').collect::<Vec<_>>(), [
        "/added-plain.js 0  false false",
        "/added.js 200 text/javascript false false",
        "/cors.js 200 text/javascript false false",
        "/plain.js 0  false false",
    ]);
}

/// Three hops: same origin, the other one, and back.
fn redirect_chain(a: &Server, b: &Server, name: &str, middle: Option<&str>, last: Option<&str>) {
    let tao = |r: Reply, value: Option<&str>| match value {
        Some(value) => r.with("Timing-Allow-Origin", value),
        None => r,
    };
    a.route(&format!("/{name}"), redirect(&format!("{}/{name}-middle", b.origin)));
    b.route(&format!("/{name}-middle"), tao(redirect(&format!("{}/{name}-secret-final", a.origin)), middle));
    a.route(&format!("/{name}-secret-final"), tao(png(), last));
}

#[test]
fn the_timing_allow_check_covers_every_hop_of_a_redirect_chain() {
    let (a, b) = (Server::start(), Server::start());
    let own = a.origin.clone();
    redirect_chain(&a, &b, "none", None, None);
    redirect_chain(&a, &b, "last-only", None, Some("*"));
    redirect_chain(&a, &b, "middle-only", Some("*"), None);
    redirect_chain(&a, &b, "both", Some("*"), Some("*"));
    redirect_chain(&a, &b, "listed", Some(&format!("https://x.test, {own}")), Some("null"));
    // After the chain left the origin and came back, the request's origin
    // is opaque: naming the document's origin no longer matches.
    redirect_chain(&a, &b, "tainted", Some(&own), Some(&own));
    let images: String = ["none", "last-only", "middle-only", "both", "listed", "tainted"].iter()
        .map(|name| format!("new Image().src = '/{name}';")).collect();
    a.page("/", &format!("<!doctype html><script>{DESCRIBE} let loaded = false; addEventListener('load', () => loaded = true); {images}</script>"));
    let (engine, mut page) = open(&own);
    run_until(&engine, &mut page, "loaded && performance.getEntriesByType('resource').length === 6");
    // The requests were redirected and ended back on this origin, so no
    // status or type is readable; sizes and redirect marks need every hop.
    assert_eq!(eval(&engine, &mut page, "describe()").split('|').collect::<Vec<_>>(), [
        "/both 0  true true",
        "/last-only 0  false false",
        "/listed 0  true true",
        "/middle-only 0  false false",
        "/none 0  false false",
        "/tainted 0  false false",
    ]);
    assert_eq!(eval(&engine, &mut page, "String(performance.getEntriesByType('resource').some(e => e.name.includes('secret')))"), "false");
}

#[test]
fn cross_origin_responses_show_what_their_headers_allow() {
    let (a, b) = (Server::start(), Server::start());
    b.route("/opaque.png", png());
    b.route("/readable-header.png", png().with("Access-Control-Allow-Origin", "*"));
    b.route("/tao.png", png().with("Timing-Allow-Origin", "*"));
    b.route("/tao-list.png", png().with("Timing-Allow-Origin", &format!("https://x.test, {}", a.origin)));
    b.route("/cors.png", png().with("Access-Control-Allow-Origin", &a.origin));
    b.route("/cors-refused.png", png().with("Access-Control-Allow-Origin", "https://x.test"));
    a.route("/own.png", png());
    a.page("/", &format!(r#"<!doctype html><script>{DESCRIBE} let loaded = false; addEventListener('load', () => loaded = true)</script>
        <img src="/own.png"><img src="{b}/opaque.png"><img src="{b}/readable-header.png"><img src="{b}/tao.png"><img src="{b}/tao-list.png">
        <img crossorigin src="{b}/cors.png"><img crossorigin src="{b}/cors-refused.png">"#, b = b.origin));
    let (engine, mut page) = open(&a.origin);
    run_until(&engine, &mut page, "loaded");
    assert_eq!(eval(&engine, &mut page, "describe()").split('|').collect::<Vec<_>>(), [
        "/cors-refused.png 0  false false",
        "/cors.png 200 image/png false false",
        "/opaque.png 0  false false",
        "/own.png 200 image/png true false",
        // Without `crossorigin` the response stays opaque.
        "/readable-header.png 0  false false",
        "/tao-list.png 0  true false",
        "/tao.png 0  true false",
    ]);
}

/// Spies on everything a page can replace around the delivery of records.
const SPY: &str = r#"
    const seen = [], stringify = JSON.stringify, iterate = Array.prototype[Symbol.iterator];
    const note = v => { try { seen.push(String(v)); } catch (e) {} };
    const noteRecord = r => { if (r && typeof r === 'object') for (const k in r) note(k + '=' + r[k]); };
    Array.prototype[Symbol.iterator] = function () { for (let i = 0; i < this.length; i++) noteRecord(this[i]); return iterate.call(this); };
    for (const k of ['name', 'url', 'status', 'responseType', 'contentType', 'timingAllowOrigin', 'redirected', 'size', 'detailed'])
        Object.defineProperty(Object.prototype, k, { configurable: true, set(v) { note(k + '=' + v); Object.defineProperty(this, k, { value: v, writable: true, configurable: true }); } });
    Object.prototype.toJSON = function () { noteRecord(this); return this; };
    JSON.stringify = v => { noteRecord(v); return stringify(v); };
    const assign = Object.assign; Object.assign = (t, ...s) => { s.forEach(noteRecord); return assign(t, ...s); };
    const test = RegExp.prototype.test; RegExp.prototype.test = function (v) { note(v); return test.call(this, v); };
    const set = Map.prototype.set; Map.prototype.set = function (k, v) { note(k); noteRecord(v); return set.call(this, k, v); };
    const push = Array.prototype.push; const startsWith = String.prototype.startsWith;
"#;

#[test]
fn replaced_builtins_see_nothing_more_than_the_entries() {
    let (a, b) = (Server::start(), Server::start());
    a.route("/go", redirect(&format!("{}/secret-target.png", b.origin)));
    b.route("/secret-target.png", png().status(201).with("Server-Timing", "secret"));
    a.page("/", &format!(r#"<!doctype html><script>{SPY}
        let loaded = false; addEventListener('load', () => loaded = true);
        performance.getEntries();</script><img src="/go">"#));
    let (engine, mut page) = open(&a.origin);
    run_until(&engine, &mut page, "loaded && performance.getEntriesByType('resource').length === 1");
    let leaked = eval(&engine, &mut page, "seen.filter(s => s.includes('secret') || s.includes('image/png') || s.includes('201')).join(' ; ')");
    assert_eq!(leaked, "");
    assert_eq!(eval(&engine, &mut page, "performance.getEntriesByType('resource')[0].name"), format!("{}/go", a.origin));
}

#[test]
fn fetch_entries_of_opaque_and_redirected_responses_stay_blank() {
    let (a, b) = (Server::start(), Server::start());
    a.route("/go", redirect(&format!("{}/elsewhere", b.origin)));
    b.route("/elsewhere", reply("text/plain", "secret").status(201));
    b.route("/plain", reply("text/plain", "secret").status(201));
    a.page("/", &format!(r#"<!doctype html><script>{DESCRIBE} let done = false;
        (async () => {{
            await fetch('/go', {{ mode: 'no-cors' }});
            await fetch('{}/plain', {{ mode: 'no-cors' }});
            done = true;
        }})();</script>"#, b.origin));
    let (engine, mut page) = open(&a.origin);
    run_until(&engine, &mut page, "done && performance.getEntriesByType('resource').length === 2");
    assert_eq!(eval(&engine, &mut page, "describe()"), "/go 0  false false|/plain 0  false false");
}

#[test]
fn media_errors_of_unreadable_resources_read_the_same() {
    let (a, b) = (Server::start(), Server::start());
    b.route("/refused", reply("text/plain", "no").status(403));
    b.route("/allowed", reply("text/plain", "no").status(404).with("Access-Control-Allow-Origin", "*"));
    b.route("/garbage", reply("video/mp4", "not a movie"));
    a.route("/go", redirect(&format!("{}/refused", b.origin)));
    // A port nothing listens on.
    let closed = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", listener.local_addr().unwrap())
    };
    a.page("/", "<!doctype html>");
    let (engine, mut page) = open(&a.origin);
    let mut message = |attributes: &str, url: &str| {
        eval(&engine, &mut page, &format!(
            "var v = document.createElement('video'), out = null; {attributes} v.onerror = () => out = v.error.message; v.src = '{url}'; document.body.appendChild(v); ''"));
        run_until(&engine, &mut page, "out !== null");
        eval(&engine, &mut page, "out")
    };
    let generic = "MEDIA_ELEMENT_ERROR: Could not load the media resource";
    for url in [format!("{}/refused", b.origin), format!("{}/missing", b.origin), format!("{}/garbage", b.origin), format!("{closed}/x"), format!("{}/go", a.origin)] {
        assert_eq!(message("", &url), generic, "{url}");
    }
    assert_eq!(message("v.crossOrigin = 'anonymous';", &format!("{}/refused", b.origin)), generic);
    // Same-origin and CORS-approved failures keep their text.
    assert_eq!(message("", "/missing"), "HTTP 404");
    assert_eq!(message("v.crossOrigin = 'anonymous';", &format!("{}/allowed", b.origin)), "HTTP 404");
}

#[test]
fn stylesheets_imports_fonts_and_preloads_have_entries() {
    let a = Server::start();
    a.route("/sheet.css", reply("text/css", "@import '/imported.css'; @font-face { font-family: f; src: url(/font.woff) } body { font-family: f }"));
    a.route("/imported.css", reply("text/css", "p { color: red }"));
    a.route("/added.css", reply("text/css", "p { color: blue }"));
    a.route("/font.woff", reply("font/woff", "not a font"));
    a.route("/preloaded.png", png());
    a.page("/", r#"<!doctype html><link rel="stylesheet" href="/sheet.css"><link rel="preload" as="image" href="/preloaded.png">
        <body><p>text</p><script>
        const link = document.createElement('link'); link.rel = 'stylesheet'; link.href = '/added.css'; document.body.appendChild(link);
        function rules() { return [...document.styleSheets].map(s => s.cssRules.length).join(); }
        </script></body>"#);
    let (engine, mut page) = open(&a.origin);
    run_until(&engine, &mut page, "performance.getEntriesByType('resource').length === 5 && rules() === '3,1'");
    assert_eq!(eval(&engine, &mut page, "performance.getEntriesByType('resource').map(e => new URL(e.name).pathname).sort().join()"),
        "/added.css,/font.woff,/imported.css,/preloaded.png,/sheet.css");
}

#[test]
fn a_frame_navigation_a_service_worker_answers_is_the_containers() {
    let (a, b) = (Server::start(), Server::start());
    for server in [&a, &b] {
        server.route("/sw.js", reply("text/javascript", "onactivate = e => e.waitUntil(clients.claim()); \
            onfetch = e => { if (e.request.mode === 'navigate') e.respondWith(fetch(e.request)); };"));
        server.page("/register", "<!doctype html><script>let controlled = false; navigator.serviceWorker.register('sw.js'); \
            navigator.serviceWorker.ready.then(r => controlled = navigator.serviceWorker.controller === r.active)</script>");
        server.page("/framed", "<!doctype html><p>framed</p>");
    }
    a.page("/", &format!(r#"<!doctype html><script>{DESCRIBE} let loaded = 0;</script>
        <iframe src="/framed" onload="loaded++"></iframe><iframe src="{}/framed" onload="loaded++"></iframe>"#, b.origin));
    let (mut engine, mut page) = open(&format!("{}/register", b.origin));
    run_until(&engine, &mut page, "controlled");
    for (path, ready) in [("/register", "controlled"), ("/", "loaded === 2")] {
        let loaded = engine.loader.load(&format!("{}{path}", a.origin), VIEWPORT).expect("page loads");
        page = engine.build_page(loaded, VIEWPORT);
        engine.run_page_scripts(&mut page);
        run_until(&engine, &mut page, ready);
    }
    run_until(&engine, &mut page, "performance.getEntriesByType('resource').length === 2");
    assert_eq!(eval(&engine, &mut page, "describe()"), "/framed 0  false false|/framed 200 text/html true false");
}

#[test]
fn requests_of_unreadable_stylesheets_have_no_entries() {
    let (a, b) = (Server::start(), Server::start());
    // Everything one sheet can ask for, under a prefix that names the sheet.
    let sheet = |p: &str| format!(
        "@import '{p}-imported.css'; @font-face {{ font-family: {p_name}; src: url({p}.woff) }} \
         #{p_name} {{ font-family: {p_name}; background-image: url({p}-bg.png); cursor: url({p}-cursor.png), auto; mask-image: url({p}-mask.png) }} \
         #{p_name} li {{ list-style-image: image-set('{p}-marker.png' 1x) }}",
        p_name = p.trim_start_matches('/'));
    let serve = |server: &Server, p: &str, cors: bool| {
        let css = |body: String| if cors { reply("text/css", body).with("Access-Control-Allow-Origin", "*") } else { reply("text/css", body) };
        let name = p.trim_start_matches('/');
        server.route(&format!("{p}.css"), css(sheet(p)));
        server.route(&format!("{p}-imported.css"), css(format!("#{name}-i {{ background-image: url({p}-inner.png) }}")));
        server.route(&format!("{p}.woff"), reply("font/woff", "not a font").with("Access-Control-Allow-Origin", "*"));
        for image in ["bg", "cursor", "mask", "marker", "inner"] {
            server.route(&format!("{p}-{image}.png"), png());
        }
    };
    serve(&b, "/closed", false);
    serve(&b, "/later", false);
    serve(&b, "/open", true);
    serve(&a, "/own", false);
    // The document asks for one of the unreadable sheet's pictures itself.
    b.route("/shared.png", png());
    b.route("/sharing.css", reply("text/css", "#shared { background-image: url(/shared.png) }"));
    let boxes: String = ["closed", "later", "open", "own"].iter()
        .map(|n| format!("<div id={n}>text<ul><li>item</li></ul></div><div id={n}-i>x</div>")).collect();
    a.page("/", &format!(
        r#"<!doctype html><style>div {{ width: 20px; height: 20px }}</style>
        <link rel=stylesheet href="{b}/closed.css"><link rel=stylesheet href="{b}/sharing.css">
        <link rel=stylesheet crossorigin href="{b}/open.css"><link rel=stylesheet href="/own.css">
        <body>{boxes}<div id=shared></div><img src="{b}/shared.png">
        <script>onload = () => {{ const l = document.createElement('link'); l.rel = 'stylesheet'; l.href = '{b}/later.css';
            l.onload = () => window.added = true; document.head.appendChild(l); }};</script>"#, b = b.origin));
    let (engine, mut page) = open(&a.origin);
    // (Cursors and markers are only fetched in some states; an entry for one
    // of an unreadable sheet would still fail the comparison below.)
    let kept = |origin: &str, p: &str| [".css", "-imported.css", ".woff", "-bg.png", "-mask.png", "-inner.png"]
        .map(|suffix| format!("{origin}{p}{suffix}"));
    let mut expected: Vec<String> = kept(&a.origin, "/own").into_iter().chain(kept(&b.origin, "/open")).collect();
    // (An `@import` is fetched without CORS, so the sheet another origin's
    // sheet imports is unreadable even where its parent is not.)
    expected.retain(|name| !name.ends_with("/open-inner.png"));
    expected.extend(["/closed.css", "/later.css", "/sharing.css", "/shared.png"].map(|p| format!("{}{p}", b.origin)));
    expected.sort();
    // Every file asked for, then the entries of those the page may know of.
    let requested = |server: &Server, p: &str| kept("", p).iter().skip(1).all(|path| server.requested(path));
    let deadline = Instant::now() + Duration::from_secs(30);
    while !(requested(&b, "/closed") && requested(&b, "/later") && requested(&b, "/open") && requested(&a, "/own")) {
        assert!(Instant::now() < deadline, "{:?} {:?}", a.seen.lock().unwrap(), b.seen.lock().unwrap());
        let _ = engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(5));
    }
    let names = "performance.getEntriesByType('resource').map(e => e.name).filter(n => !/(open|own)-(marker|cursor)/.test(n)).sort().join(' ')";
    run_until(&engine, &mut page, "window.added");
    // Fonts and images of the added sheet arrive after its load event.
    let deadline = Instant::now() + Duration::from_secs(10);
    while eval(&engine, &mut page, names) != expected.join(" ") && Instant::now() < deadline {
        let _ = engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(eval(&engine, &mut page, names), expected.join(" "));
}

/// Imports cached by an earlier document of the same engine are not fetched
/// again, but what they name still is, and still has no entry.
#[test]
fn cached_imports_of_unreadable_stylesheets_stay_without_entries() {
    let (a, b) = (Server::start(), Server::start());
    for name in ["linked", "inline"] {
        b.route(&format!("/of-{name}.css"), reply("text/css", format!("#{name} {{ background-image: url(/{name}.png) }}")));
        b.route(&format!("/{name}.png"), png());
    }
    a.route("/parent.css", reply("text/css", format!("@import '{}/of-linked.css';", b.origin)));
    let html = |body: &str| format!(
        r#"<!doctype html><style>div {{ width: 20px; height: 20px }}</style><style>@import '{b}/of-inline.css';</style>
        <link rel=stylesheet href="/parent.css"><body>{body}"#, b = b.origin);
    // The first document uses neither sheet's image, the second both.
    a.page("/first", &html(""));
    a.page("/second", &html("<div id=linked></div><div id=inline></div>"));
    let (mut engine, _first) = open(&format!("{}/first", a.origin));
    assert!(b.requested("/of-linked.css") && b.requested("/of-inline.css"));
    let loaded = engine.loader.load(&format!("{}/second", a.origin), VIEWPORT).expect("page loads");
    let mut page = engine.build_page(loaded, VIEWPORT);
    engine.run_page_scripts(&mut page);
    let deadline = Instant::now() + Duration::from_secs(30);
    while !(b.requested("/linked.png") && b.requested("/inline.png")) {
        assert!(Instant::now() < deadline, "{:?}", b.seen.lock().unwrap());
        let _ = engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(5));
    }
    for _ in 0..20 {
        let _ = engine.tick(&mut page);
    }
    let names = "performance.getEntriesByType('resource').map(e => e.name).sort().join(' ')";
    assert_eq!(eval(&engine, &mut page, names), "");
}
