//! SSRF hardening of agent mode: what a page or a tool call may reach.
//! Local servers only. The "public site" is a loopback server listed in
//! `test_public_addrs`; the "forbidden" one is any other loopback server,
//! and it counts the connections it accepts.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rabbithole_agent::{call, Agent, Config};
use serde_json::{json, Value};

type Reply = (u16, &'static str, Vec<u8>, Vec<(String, String)>);

struct Server {
    port: u16,
    connections: Arc<AtomicUsize>,
}

impl Server {
    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }
    /// The same server under another host name.
    fn localhost(&self, path: &str) -> String {
        format!("http://localhost:{}{path}", self.port)
    }
    fn addr(&self) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], self.port))
    }
    fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
}

fn serve(routes: impl Fn(&str) -> Reply + Send + Sync + 'static) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let connections = Arc::new(AtomicUsize::new(0));
    let count = connections.clone();
    let routes = Arc::new(routes);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            count.fetch_add(1, Ordering::SeqCst);
            let routes = routes.clone();
            std::thread::spawn(move || {
                let Ok(mut out) = stream.try_clone() else { return };
                let mut input = BufReader::new(stream);
                let mut line = String::new();
                if input.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
                let mut length = 0;
                loop {
                    let mut header = String::new();
                    if input.read_line(&mut header).unwrap_or(0) == 0 {
                        return;
                    }
                    if header.trim().is_empty() {
                        break;
                    }
                    if let Some((name, value)) = header.split_once(':') {
                        if name.eq_ignore_ascii_case("content-length") {
                            length = value.trim().parse().unwrap_or(0);
                        }
                    }
                }
                let mut body = vec![0; length];
                let _ = input.read_exact(&mut body);
                let (status, kind, body, extra) = routes(&path);
                let mut head = format!("HTTP/1.1 {status} X\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\nAccess-Control-Allow-Origin: *\r\n", body.len());
                for (name, value) in extra {
                    head.push_str(&format!("{name}: {value}\r\n"));
                }
                head.push_str("\r\n");
                let _ = out.write_all(head.as_bytes()).and_then(|_| out.write_all(&body));
            });
        }
    });
    Server { port, connections }
}

fn page(body: impl Into<String>) -> Reply {
    (200, "text/html; charset=utf-8", body.into().into_bytes(), vec![])
}

fn redirect(to: String) -> Reply {
    (302, "text/plain", vec![], vec![("Location".into(), to)])
}

fn forbidden() -> Server {
    serve(|path| {
        if path.ends_with("js") {
            (200, "text/javascript", b"export default 1;".to_vec(), vec![])
        } else if path.ends_with("css") {
            (200, "text/css", b"p{color:red}".to_vec(), vec![])
        } else if path.ends_with("dl") {
            (200, "application/octet-stream", b"data".to_vec(), vec![("Content-Disposition".into(), "attachment; filename=a.bin".into())])
        } else {
            page("<h1>FORBIDDEN-CONTENT</h1>")
        }
    })
}

fn config() -> Config {
    Config { images: true, settle_cap: Duration::from_secs(3), ..Config::default() }
}

/// The policy on, with `site` standing for a public server.
fn restricted(site: &Server) -> Agent {
    Agent::new(Config { test_public_addrs: vec![site.addr()], ..config() })
}

fn run(a: &mut Agent, tool: &str, args: Value) -> Result<String, String> {
    call(a, tool, &args).map(|out| out.text)
}

fn ok(a: &mut Agent, tool: &str, args: Value) -> String {
    run(a, tool, args.clone()).unwrap_or_else(|e| panic!("{tool} {args} failed: {e}"))
}

fn err(a: &mut Agent, tool: &str, args: Value) -> String {
    match run(a, tool, args.clone()) {
        Ok(text) => panic!("{tool} {args} should fail, got: {text}"),
        Err(e) => e,
    }
}

/// Keep the browser running until `done` or the time is over.
fn pump(a: &mut Agent, time: Duration, done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() && start.elapsed() < time {
        if a.active.is_some() {
            let _ = run(a, "snapshot", json!({}));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Every way a page makes a request, aimed at `base` (`http://host:port`).
fn request_kinds(base: &str) -> Vec<(&'static str, String)> {
    let ws = base.replacen("http", "ws", 1);
    let blob_worker = |source: String| format!("<script>new Worker(URL.createObjectURL(new Blob([\"{source}\"])))</script>");
    vec![
        ("img", format!("<img src='{base}/img'>")),
        ("script", format!("<script src='{base}/script.js'></script>")),
        ("stylesheet", format!("<link rel=stylesheet href='{base}/sheet.css'>")),
        ("@import", format!("<style>@import url('{base}/import.css');</style>")),
        ("iframe", format!("<iframe src='{base}/iframe'></iframe>")),
        ("fetch", format!("<script>fetch('{base}/fetch').catch(()=>0)</script>")),
        ("XHR", format!("<script>var x=new XMLHttpRequest();x.open('GET','{base}/xhr');x.send()</script>")),
        ("sendBeacon", format!("<script>navigator.sendBeacon('{base}/beacon','d')</script>")),
        ("EventSource", format!("<script>new EventSource('{base}/es')</script>")),
        ("WebSocket", format!("<script>new WebSocket('{ws}/ws')</script>")),
        ("worker fetch", blob_worker(format!("fetch('{base}/wfetch')"))),
        ("importScripts", blob_worker(format!("importScripts('{base}/imports.js')"))),
        ("module import", format!("<script type=module>import '{base}/module.js'</script>")),
        ("audio src", format!("<audio src='{base}/audio' preload=auto></audio><script>document.querySelector('audio').load()</script>")),
        ("video src", format!("<video src='{base}/video' preload=auto></video><script>document.querySelector('video').load()</script>")),
        ("location=", format!("<script>location='{base}/loc'</script>")),
        ("meta refresh", format!("<meta http-equiv=refresh content='0;url={base}/meta'>")),
        ("popup", format!("<script>window.open('{base}/popup')</script>")),
        ("form submit", format!("<form action='{base}/form' method=post></form><script>document.forms[0].submit()</script>")),
        ("redirected img", format!("<img src='/to?{base}/rimg'>")),
        ("redirected fetch", format!("<script>fetch('/to?{base}/rfetch').catch(()=>0)</script>")),
        ("redirected navigation", "<script>location='/to?".to_string() + base + "/rnav'</script>"),
    ]
}

/// A site whose `/c/N` page is the Nth body and `/to?URL` redirects there.
fn site_of(bodies: Vec<String>) -> Server {
    serve(move |path| {
        if let Some(to) = path.strip_prefix("/to?") {
            return redirect(to.to_string());
        }
        let body = path.strip_prefix("/c/").and_then(|n| n.parse::<usize>().ok()).and_then(|n| bodies.get(n));
        page(body.cloned().unwrap_or_else(|| "<p>ok</p>".into()))
    })
}

/// Load case `index` of `site` (and the popup it opens), ignoring errors.
fn load_case(a: &mut Agent, site: &Server, index: usize, name: &str) -> String {
    let mut out = match run(a, "open", json!({ "url": site.url(&format!("/c/{index}")) })) {
        Ok(text) => text,
        Err(e) => e,
    };
    if name == "popup" {
        out = match run(a, "tabs", json!({ "action": "switch", "id": 2 })) {
            Ok(text) => text,
            Err(e) => e,
        };
    }
    out
}

/// Run every request kind from a public page against the forbidden server
/// with `make` building the agent, and return those that connected.
fn connecting(host: &str, make: impl Fn(&Server, &Server) -> Agent, wait: Duration) -> Vec<(&'static str, bool)> {
    let bad = forbidden();
    let kinds = request_kinds(&format!("http://{host}:{}", bad.port));
    let site = site_of(kinds.iter().map(|k| k.1.clone()).collect());
    kinds
        .iter()
        .enumerate()
        .map(|(i, (name, _))| {
            let before = bad.connections();
            let mut a = make(&site, &bad);
            load_case(&mut a, &site, i, name);
            pump(&mut a, wait, || wait > Duration::from_secs(1) && bad.connections() > before);
            (*name, bad.connections() > before)
        })
        .collect()
}

#[test]
fn no_request_kind_reaches_a_local_address() {
    for host in ["127.0.0.1", "localhost"] {
        let reached: Vec<_> = connecting(host, |site, _| restricted(site), Duration::from_millis(600)).into_iter().filter(|k| k.1).collect();
        assert!(reached.is_empty(), "{host}: {reached:?}");
    }
}

#[test]
fn the_domain_allowlist_covers_every_request_kind() {
    // Both servers count as public: only the allowlist stands between them.
    let make = |site: &Server, bad: &Server| {
        Agent::new(Config { test_public_addrs: vec![site.addr(), bad.addr()], allowlist: vec!["127.0.0.1".into()], ..config() })
    };
    let reached: Vec<_> = connecting("localhost", make, Duration::from_millis(600)).into_iter().filter(|k| k.1).collect();
    assert!(reached.is_empty(), "{reached:?}");
}

/// The control of the two tests above: the same pages do make the requests.
#[test]
fn allow_local_restores_every_request_kind() {
    let make = |_: &Server, _: &Server| Agent::new(Config { allow_local: true, ..config() });
    let silent: Vec<_> = connecting("localhost", make, Duration::from_secs(4)).into_iter().filter(|k| !k.1).collect();
    assert!(silent.is_empty(), "no request: {silent:?}");
}

#[test]
fn refusals_name_the_flag_that_allows_them() {
    let bad = forbidden();
    let site = {
        let (direct, named) = (bad.url("/a"), bad.localhost("/b"));
        serve(move |path| match path {
            "/redirect" => redirect(direct.clone()),
            "/script" => page(format!("<script>location='{named}'</script>")),
            "/meta" => page(format!("<meta http-equiv=refresh content='0;url={direct}'>")),
            "/links" => page(format!(
                "<a href='{named}'>direct</a> <a href='/redirect'>redirected</a> <form action='/redirect'><button>go</button></form>"
            )),
            "/frames" => page("<iframe src='/inner'></iframe>"),
            "/inner" => page(format!("<a href='{direct}'>inner</a>")),
            _ => page("<p>ok</p>"),
        })
    };
    let mut a = restricted(&site);
    for url in [bad.url("/x"), bad.localhost("/x"), "http://[::1]:9/".into(), "http://10.0.0.1/".into(), "http://2130706433/".into()] {
        let e = err(&mut a, "open", json!({ "url": url }));
        assert!(e.starts_with("Navigation blocked: ") && e.contains("--allow-local"), "{e}");
    }
    let e = err(&mut a, "open", json!({ "url": "file:///nonexistent" }));
    assert!(e.starts_with("Navigation blocked: ") && e.contains("--allow-file"), "{e}");
    for path in ["/redirect", "/script", "/meta"] {
        let e = err(&mut a, "open", json!({ "url": site.url(path) }));
        assert!(e.contains("--allow-local"), "{path}: {e}");
    }
    for selector in ["a[href^='http']", "a[href='/redirect']", "button"] {
        ok(&mut a, "open", json!({ "url": site.url("/links") }));
        let e = err(&mut a, "click", json!({ "selector": selector }));
        assert!(e.contains("--allow-local"), "{selector}: {e}");
    }
    ok(&mut a, "open", json!({ "url": site.url("/frames") }));
    let e = err(&mut a, "click", json!({ "selector": "a" }));
    assert!(e.starts_with("Frame navigation blocked: ") && e.contains("--allow-local"), "{e}");
    assert_eq!(bad.connections(), 0);

    let mut listed = Agent::new(Config { allowlist: vec!["example.test".into()], ..config() });
    let e = err(&mut listed, "open", json!({ "url": bad.url("/x") }));
    assert!(e.contains("not in the domain allowlist") && e.contains("--allow"), "{e}");
    // Listing a local host is not enough to reach it.
    let mut listed = Agent::new(Config { allowlist: vec!["localhost".into()], ..config() });
    let e = err(&mut listed, "open", json!({ "url": bad.localhost("/x") }));
    assert!(e.contains("--allow-local"), "{e}");
    assert_eq!(bad.connections(), 0);
}

#[test]
fn a_download_redirected_to_a_local_address_is_refused() {
    let bad = forbidden();
    let to = bad.url("/dl");
    let site = serve(move |path| match path {
        "/dl" => redirect(to.clone()),
        _ => page("<a href='/dl'>get</a>"),
    });
    let mut a = restricted(&site);
    ok(&mut a, "open", json!({ "url": site.url("/") }));
    let e = err(&mut a, "click", json!({ "selector": "a" }));
    assert!(e.contains("--allow-local"), "{e}");
    assert_eq!(bad.connections(), 0);
    assert!(a.downloads.is_empty());
}

#[test]
fn tool_arguments_cannot_widen_the_access() {
    let bad = forbidden();
    let site = serve(|_| page("<title>Public</title><form><input name=q></form>"));
    let fixed = Config { test_public_addrs: vec![site.addr(), bad.addr()], allowlist: vec!["127.0.0.1".into()], ..config() };
    let mut a = Agent::new(fixed);
    ok(&mut a, "open", json!({ "url": site.url("/") }));
    let e = err(&mut a, "open", json!({ "url": bad.localhost("/"), "allowlist": ["localhost"] }));
    assert!(e.contains("not in the domain allowlist"), "{e}");
    // The narrowing stays until dropped, and dropping it does not widen --allow.
    let e = err(&mut a, "open", json!({ "url": site.url("/") }));
    assert!(e.contains("not in the domain allowlist"), "{e}");
    let e = err(&mut a, "open", json!({ "url": bad.localhost("/"), "allowlist": [] }));
    assert!(e.contains("not in the domain allowlist"), "{e}");
    ok(&mut a, "open", json!({ "url": site.url("/") }));
    assert_eq!(bad.connections(), 0);
    // Refused before the call does anything else.
    for list in [json!([" "]), json!([3]), json!([""]), json!("localhost")] {
        let e = err(&mut a, "open", json!({ "url": site.url("/other"), "allowlist": list, "javascript": false }));
        assert!(e.contains("allowlist"), "{e}");
        assert!(a.engine.scripting, "{list}: a refused call changed the settings");
    }
    ok(&mut a, "open", json!({ "url": site.url("/") }));

    let mut a = restricted(&site);
    ok(&mut a, "open", json!({ "url": site.url("/") }));
    let flags = json!({ "url": bad.url("/"), "allow_local": true, "allow_file": true, "allowLocal": true, "test_public_addrs": [bad.addr().to_string()] });
    assert!(err(&mut a, "open", flags.clone()).contains("--allow-local"));
    assert!(err(&mut a, "batch", json!({ "steps": [{ "tool": "open", "args": flags }] })).contains("--allow-local"));
    let _ = run(&mut a, "debug", json!({ "eval": format!("location='{}'", bad.url("/eval")), "follow": true, "allow_local": true }));
    let _ = run(&mut a, "fill", json!({ "selector": "form", "values": { "q": "x" }, "allow_local": true, "allow_file": true }));
    assert!(err(&mut a, "open", json!({ "url": "file:///nonexistent", "allow_file": true })).contains("--allow-file"));
    assert!(err(&mut a, "open", json!({ "url": bad.url("/after") })).contains("--allow-local"));
    assert!(!a.cfg.allow_local && !a.cfg.allow_file);
    assert_eq!(bad.connections(), 0);
}

struct Files {
    dir: PathBuf,
}

impl Files {
    fn new(name: &str) -> Files {
        let dir = std::env::temp_dir().join(format!("rh-ssrf-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let files = Files { dir };
        for (file, text) in [("s.txt", "SECRET-TXT"), ("s.html", "<title>SECRET-HTML</title><p>SECRET-HTML</p>"), ("s.js", "window.leak='SECRET-JS'"), ("s.css", "#t{width:123px}")] {
            std::fs::write(files.dir.join(file), text).unwrap();
        }
        image::RgbaImage::new(7, 3).save(files.dir.join("s.png")).unwrap();
        files
    }

    fn url(&self, name: &str) -> String {
        let path = self.dir.join(name).to_string_lossy().replace('\\', "/");
        format!("file:///{}", path.trim_start_matches('/'))
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Pages that try to read a local file, leaving what they got in `out`.
fn file_readers(files: &Files) -> Vec<(&'static str, String)> {
    let (txt, js, css, png, html) = (files.url("s.txt"), files.url("s.js"), files.url("s.css"), files.url("s.png"), files.url("s.html"));
    vec![
        ("fetch", format!("<script>var out='';fetch('{txt}').then(r=>r.text()).then(t=>out=t,()=>out='refused')</script>")),
        ("XHR", format!("<script>var out='';try{{var x=new XMLHttpRequest();x.open('GET','{txt}',false);x.send();out=x.responseText}}catch(e){{out='refused'}}</script>")),
        ("img", format!("<img id=i src='{png}'><script>var out='';i.onload=()=>out=i.naturalWidth?'LOADED':'';i.onerror=()=>out='refused'</script>")),
        ("script", format!("<script src='{js}'></script><script>var out=String(window.leak)</script>")),
        ("stylesheet", format!("<link rel=stylesheet href='{css}'><p id=t>x</p><script>var out='';onload=()=>out=getComputedStyle(t).width</script>")),
        ("iframe", format!("<iframe src='{html}'></iframe><script>var out=''</script>")),
    ]
}

/// What the page's script and its frames got hold of.
fn leaked(a: &mut Agent) -> String {
    let mut seen = ok(a, "debug", json!({ "eval": "String(out)" }));
    let page = a.tabs[a.active.unwrap()].page().unwrap();
    for child in page.frames.children.iter().filter_map(|c| c.page.as_deref()) {
        if let Some(body) = child.doc.body() {
            seen.push_str(&child.doc.text_content(body));
        }
    }
    seen
}

fn has_secret(text: &str) -> bool {
    ["SECRET", "LOADED", "123px"].iter().any(|s| text.contains(s))
}

#[test]
fn a_web_page_cannot_read_local_files_even_with_allow_file() {
    let files = Files::new("web");
    let readers = file_readers(&files);
    let secret = files.url("s.html");
    let site = {
        let bodies: Vec<String> = readers.iter().map(|r| r.1.clone()).collect();
        serve(move |path| match path {
            "/location" => page(format!("<script>location='{secret}'</script>")),
            "/meta" => page(format!("<meta http-equiv=refresh content='0;url={secret}'>")),
            "/popup" => page(format!("<script>window.open('{secret}')</script>")),
            "/link" => page(format!("<a href='{secret}'>file</a>")),
            "/noreferrer" => page(format!("<a rel=noreferrer referrerpolicy=no-referrer href='{secret}'>file</a>")),
            "/redirect" => redirect(secret.clone()),
            "/frames" => page("<iframe src='/link'></iframe>"),
            _ => page(path.strip_prefix("/c/").and_then(|n| n.parse::<usize>().ok()).map(|n| bodies[n].clone()).unwrap_or_default()),
        })
    };
    for allow_file in [false, true] {
        let make = || Agent::new(Config { allow_file, test_public_addrs: vec![site.addr()], ..config() });
        for (i, (name, _)) in readers.iter().enumerate() {
            let mut a = make();
            ok(&mut a, "open", json!({ "url": site.url(&format!("/c/{i}")) }));
            pump(&mut a, Duration::from_millis(300), || false);
            let got = leaked(&mut a);
            assert!(!has_secret(&got), "allow_file={allow_file} {name}: {got}");
        }
        for path in ["/location", "/meta", "/redirect"] {
            let out = run(&mut make(), "open", json!({ "url": site.url(path) })).unwrap_or_else(|e| e);
            assert!(!out.contains("SECRET-HTML"), "allow_file={allow_file} {path}: {out}");
        }
        let mut a = make();
        ok(&mut a, "open", json!({ "url": site.url("/popup") }));
        let out = run(&mut a, "tabs", json!({ "action": "switch", "id": 2 })).unwrap_or_else(|e| e);
        assert!(out.starts_with("Navigation blocked: ") && out.contains("--allow-file"), "{out}");
        for path in ["/link", "/noreferrer", "/frames"] {
            let mut a = make();
            ok(&mut a, "open", json!({ "url": site.url(path) }));
            let e = err(&mut a, "click", json!({ "selector": "a" }));
            assert!(e.contains("navigation blocked: ") || e.starts_with("Navigation blocked: "), "{path}: {e}");
            assert!(e.contains("--allow-file"), "{path}: {e}");
        }
    }
}

#[test]
fn allow_file_opens_files_and_their_own_subresources() {
    let files = Files::new("own");
    for (i, (_, body)) in file_readers(&files).iter().enumerate() {
        std::fs::write(files.dir.join(format!("c{i}.html")), body).unwrap();
    }
    std::fs::write(files.dir.join("link.html"), "<a href='s.html'>next</a>").unwrap();
    let mut a = Agent::new(Config { allow_file: true, ..config() });
    // The operator's own `open`.
    assert!(ok(&mut a, "open", json!({ "url": files.url("s.html") })).contains("SECRET-HTML"));
    for (i, (name, _)) in file_readers(&files).iter().enumerate() {
        ok(&mut a, "open", json!({ "url": files.url(&format!("c{i}.html")) }));
        pump(&mut a, Duration::from_millis(300), || false);
        let got = leaked(&mut a);
        assert!(has_secret(&got), "{name}: {got}");
    }
    ok(&mut a, "open", json!({ "url": files.url("link.html") }));
    assert!(ok(&mut a, "click", json!({ "selector": "a" })).contains("SECRET-HTML"));
    // Files are not a way to local addresses.
    let bad = forbidden();
    assert!(err(&mut a, "open", json!({ "url": bad.url("/") })).contains("--allow-local"));
    assert_eq!(bad.connections(), 0);
    // And --allow-local alone does not open files.
    let mut local = Agent::new(Config { allow_local: true, ..config() });
    assert!(err(&mut local, "open", json!({ "url": files.url("s.html") })).contains("--allow-file"));
    ok(&mut local, "open", json!({ "url": bad.localhost("/") }));
    assert!(bad.connections() > 0);
}
