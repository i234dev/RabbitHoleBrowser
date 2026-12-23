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
                "<a href='{named}'>direct</a> <a href='/redirect'>redirected</a> <form action='/redirect' method=post><button>go</button></form>"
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
        // The flag is named only while it is missing: it opens nothing for a
        // web page.
        let explained = |text: &str| text.contains("Not allowed to load local resource: file:") && text.contains("--allow-file") != allow_file;
        let mut a = make();
        let out = ok(&mut a, "open", json!({ "url": site.url("/popup") }));
        assert!(out.contains("Navigation blocked: ") && explained(&out), "{out}");
        assert_eq!(a.tabs.len(), 1, "{out}");
        for path in ["/link", "/noreferrer", "/frames"] {
            let mut a = make();
            ok(&mut a, "open", json!({ "url": site.url(path) }));
            let e = err(&mut a, "click", json!({ "selector": "a" }));
            assert!(e.contains("navigation blocked: ") || e.starts_with("Navigation blocked: "), "{path}: {e}");
            assert!(explained(&e), "{path}: {e}");
        }
    }
}

/// Parser-inserted scripts of every kind, in a page and its local frames.
fn scripts_page(from: &str) -> String {
    let tags = |c: &str| {
        format!(
            "<script async src='{from}/{c}-async.js'></script><script defer src='{from}/{c}-defer.js'></script>\
             <script type=module src='{from}/{c}-module.js'></script>"
        )
    };
    format!(
        "<!doctype html><script>var got=[];addEventListener('message',function(e){{got.push(e.data)}})</script>{}\
         <iframe srcdoc=\"{}\"></iframe><iframe sandbox=allow-scripts srcdoc=\"{}\"></iframe><iframe id=b></iframe>\
         <script>var d=document.getElementById('b').contentDocument;d.open();d.write(\"{}\".replace(/script>/g,'scr'+'ipt>'));d.close()</script>",
        tags("page"),
        tags("srcdoc"),
        tags("sandboxed"),
        tags("blank").replace("</script>", "<\\/script>"),
    )
}

#[test]
fn parser_scripts_of_local_frames_read_no_file() {
    let files = Files::new("parser");
    let names: Vec<String> = ["page", "srcdoc", "sandboxed", "blank"].iter().flat_map(|c| ["async", "defer", "module"].map(|k| format!("{c}-{k}"))).collect();
    let body = |name: &str| format!("parent.postMessage('{name}','*')");
    for name in &names {
        std::fs::write(files.dir.join(format!("{name}.js")), body(name)).unwrap();
    }
    let dir = files.url("");
    let dir = dir.trim_end_matches('/').to_string();
    std::fs::write(files.dir.join("p.html"), scripts_page(&dir)).unwrap();
    let web_reads_files = scripts_page(&dir);
    let site = serve(move |path| match path {
        "/file" => page(web_reads_files.clone()),
        "/http" => page(scripts_page("/s")),
        _ => {
            let name = path.trim_start_matches("/s/").trim_end_matches(".js");
            // (`serve` allows every origin: a second header line would allow none.)
            (200, "text/javascript", format!("parent.postMessage('{name}','*')").into_bytes(), Vec::new())
        }
    });
    let mut wrong = Vec::new();
    for allow_file in [false, true] {
        for target in [site.url("/http"), site.url("/file"), files.url("p.html")] {
            let local = target.starts_with("file:");
            if local && !allow_file {
                continue;
            }
            let mut a = Agent::new(Config { allow_file, test_public_addrs: vec![site.addr()], ..config() });
            ok(&mut a, "open", json!({ "url": target }));
            pump(&mut a, Duration::from_millis(900), || false);
            let got = ok(&mut a, "debug", json!({ "eval": "got.join(' ')+' '" }));
            for name in &names {
                // A sandboxed frame of a local page is not local either, and
                // such a page cannot write into its own about:blank frame.
                let want = target.ends_with("/http") || (local && (name.starts_with("page") || name.starts_with("srcdoc")));
                let ran = got.split(|c: char| c.is_whitespace() || c == '"' || c == '\'').any(|w| w == name);
                if ran != want {
                    wrong.push(format!("allow_file={allow_file} {target}: {name} ran = {ran} in {got}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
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

/// Every way a script can read a local file, reporting into `#o` what it got.
/// With `hide`, the requests carry no referrer. Markers are built at run time
/// so the source itself never matches.
fn file_probe(files: &Files, hide: bool) -> String {
    let [txt, js, css, png, html, wav] = ["s.txt", "s.js", "s.css", "s.png", "s.html", "s.wav"].map(|f| files.url(f));
    let policy = if hide { "no-referrer" } else { "" };
    let options = if hide { "{referrerPolicy:'no-referrer',referrer:''}" } else { "{}" };
    let meta = if hide { "<meta name=referrer content=no-referrer>" } else { "" };
    format!(
        r#"{meta}<div id=o></div><p id=t>x</p><p id=u class=u>x</p><script>
var R=(k,v)=>o.append('<'+k+':'+v+'>');
var E=(tag,set)=>{{var e=document.createElement(tag);e.referrerPolicy='{policy}';set(e);document.body.append(e);return e}};
R('ran',1);
try{{fetch('{txt}',{options}).then(r=>r.text()).then(v=>R('fetch',v),()=>0)}}catch(e){{}}
try{{var x=new XMLHttpRequest();x.open('GET','{txt}',false);x.send();if(x.responseText)R('xhr',x.responseText)}}catch(e){{}}
E('script',e=>{{e.onload=()=>R('script',window.leak);e.src='{js}'}});
E('link',e=>{{e.rel='stylesheet';e.onload=()=>setTimeout(()=>{{var w=getComputedStyle(t).width;if(w=='12'+'3px')R('css',w)}});e.href='{css}'}});
E('style',e=>e.textContent="@import url('{css}');");
setTimeout(()=>{{if(getComputedStyle(t).width=='12'+'3px')R('import','yes')}},150);
E('img',e=>{{e.onload=()=>{{if(e.naturalWidth)R('img','LOA'+'DED')}};e.src='{png}'}});
E('iframe',e=>e.src='{html}');
try{{var a=new Audio();a.onloadedmetadata=()=>R('audio','LOA'+'DED');a.src='{wav}';a.load()}}catch(e){{}}
var work=(k,src)=>{{try{{var w=new Worker(URL.createObjectURL(new Blob([src])));w.onmessage=m=>R(k,m.data)}}catch(e){{}}}};
work('worker',"fetch('{txt}',{options}).then(r=>r.text()).then(v=>postMessage(v))");
work('imports',"importScripts('{js}');postMessage(self.leak||globalThis.leak||(typeof window!='undefined'&&window.leak))");
</script>"#
    )
}

/// The probe run by a web page itself and by every kind of child document
/// whose requests may come without a referrer of their own.
fn probe_hosts(probe: &str) -> Vec<(&'static str, String)> {
    // Keep the inner document from closing the outer script element.
    let inner = serde_json::to_string(probe).unwrap().replace("</", "<\\/");
    let frame = |setup: &str| format!("<div id=o></div><script>var inner={inner};var f=document.createElement('iframe');{setup}</script>");
    vec![
        ("page", probe.to_string()),
        ("sandboxed iframe", frame("f.sandbox='allow-scripts';f.srcdoc=inner;document.body.append(f)")),
        ("srcdoc iframe", frame("f.srcdoc=inner;document.body.append(f)")),
        ("about:blank iframe", frame("document.body.append(f);var d=f.contentDocument;d.open();d.write(inner);d.close()")),
        ("data: iframe", frame("f.src='data:text/html,'+encodeURIComponent(inner);document.body.append(f)")),
    ]
}

/// What the probes reported, in the page and every frame below it, plus the
/// text of any frame that shows the secret file.
fn reports(page: &rabbithole_engine::Page, out: &mut String) {
    use rabbithole_engine::dom::Document;
    let doc = &page.doc;
    for node in doc.descendants(Document::ROOT) {
        if doc.attr(node, "id") == Some("o") {
            out.push_str(&doc.text_content(node));
        }
    }
    if page.url.scheme == "file" && page.url.path.ends_with("s.html") {
        out.push_str("<frame:shown>");
    }
    for child in page.frames.children.iter().filter_map(|c| c.page.as_deref()) {
        reports(child, out);
    }
}

fn probe_report(a: &mut Agent, url: String) -> String {
    ok(a, "open", json!({ "url": url }));
    pump(a, Duration::from_millis(900), || false);
    let mut out = String::new();
    reports(a.tabs[a.active.unwrap()].page().unwrap(), &mut out);
    out
}

fn write_wav(files: &Files) {
    let data = [0u8; 800];
    let mut wav = b"RIFF".to_vec();
    wav.extend((36 + data.len() as u32).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend([16, 0, 0, 0, 1, 0, 1, 0, 0x40, 0x1f, 0, 0, 0x80, 0x3e, 0, 0, 2, 0, 16, 0]);
    wav.extend(b"data");
    wav.extend((data.len() as u32).to_le_bytes());
    wav.extend(data);
    std::fs::write(files.dir.join("s.wav"), wav).unwrap();
}

#[test]
fn no_web_document_reads_a_file_with_or_without_a_referrer() {
    let files = Files::new("noref");
    write_wav(&files);
    let mut failures = Vec::new();
    for hide in [false, true] {
        let hosts = probe_hosts(&file_probe(&files, hide));
        let site = site_of(hosts.iter().map(|h| h.1.clone()).collect());
        for allow_file in [false, true] {
            for (i, (name, _)) in hosts.iter().enumerate() {
                let mut a = Agent::new(Config { allow_file, test_public_addrs: vec![site.addr()], ..config() });
                let got = probe_report(&mut a, site.url(&format!("/c/{i}")));
                // The probe has to have run for its silence to mean anything.
                assert!(got.contains("<ran:1>"), "{name} hide={hide}: {got}");
                let got = got.replace("<ran:1>", "");
                if !got.is_empty() {
                    failures.push(format!("allow_file={allow_file} hide={hide} {name}: {got}"));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// What a `file:` document loaded stays out of the web pages opened later
/// by the same agent, caches included.
#[test]
fn a_file_page_leaves_nothing_behind_for_web_pages() {
    let files = Files::new("cached");
    write_wav(&files);
    std::fs::write(files.dir.join("p.html"), file_probe(&files, false)).unwrap();
    let hosts = probe_hosts(&file_probe(&files, false));
    let site = site_of(hosts.iter().map(|h| h.1.clone()).collect());
    let mut a = Agent::new(Config { allow_file: true, test_public_addrs: vec![site.addr()], ..config() });
    for (i, (name, _)) in hosts.iter().enumerate() {
        assert!(probe_report(&mut a, files.url("p.html")).contains("<css:"));
        let got = probe_report(&mut a, site.url(&format!("/c/{i}")));
        assert_eq!(got.replace("<ran:1>", ""), "", "{name}");
    }
}

/// The same for what the markup asks for, without any script.
#[test]
fn static_markup_takes_nothing_from_the_caches() {
    let files = Files::new("static");
    let [png, css] = ["s.png", "s.css"].map(|f| files.url(f));
    std::fs::write(files.dir.join("f.ttf"), include_bytes!("../../../assets/fonts/DejaVuSansMono.ttf")).unwrap();
    let font = files.url("f.ttf");
    let body = format!(
        "<link rel=stylesheet href='{css}'><style>@font-face{{font-family:z;src:url('{font}')}}#f{{font-family:z}}#b{{width:9px;height:9px;background:url('{png}')}}</style>\
         <img id=i src='{png}'><p id=t>x</p><div id=b></div><span id=f>iiiiiiiiii</span>"
    );
    std::fs::write(files.dir.join("p.html"), &body).unwrap();
    let site = site_of(vec![body]);
    let mut a = Agent::new(Config { allow_file: true, test_public_addrs: vec![site.addr()], ..config() });
    let seen = |a: &mut Agent, url: String| {
        ok(a, "open", json!({ "url": url }));
        pump(a, Duration::from_millis(300), || false);
        let page = a.tabs[a.active.unwrap()].page().unwrap();
        let (images, backgrounds) = (page.images.values().filter(|i| !i.broken).count(), page.background_images.len());
        // The monospaced file font makes a row of `i` far wider.
        let found = ok(a, "debug", json!({ "eval": "[getComputedStyle(t).width=='123px',f.getBoundingClientRect().width>70]+''" }));
        (images, backgrounds, found)
    };
    let (images, backgrounds, found) = seen(&mut a, files.url("p.html"));
    assert!((images, backgrounds) == (1, 1) && found.contains("'true,true'"), "{images} {backgrounds} {found}");
    let (images, backgrounds, found) = seen(&mut a, site.url("/c/0"));
    assert!((images, backgrounds) == (0, 0) && found.contains("'false,false'"), "{images} {backgrounds} {found}");
}

/// The control of the test above: from a file document the probe does read.
#[test]
fn the_file_probe_reads_from_a_file_document() {
    let files = Files::new("probe");
    write_wav(&files);
    for (hide, name) in [(false, "p.html"), (true, "q.html")] {
        std::fs::write(files.dir.join(name), file_probe(&files, hide)).unwrap();
        let mut a = Agent::new(Config { allow_file: true, ..config() });
        let got = probe_report(&mut a, files.url(name));
        eprintln!("file probe hide={hide}: {got}");
        for marker in ["<fetch:", "<xhr:", "<script:", "<css:", "<img:", "<frame:"] {
            assert!(got.contains(marker), "hide={hide} {marker} {got}");
        }
    }
}

#[test]
fn media_of_a_removed_frame_cannot_reach_a_local_address() {
    let bad = forbidden();
    let target = bad.url("/x");
    let site = serve(move |_| {
        page(format!(
            "<div id=o></div><script>var f=document.createElement('iframe');document.body.append(f);var A=f.contentWindow.Audio;f.remove();\
             try{{var a=new A('{target}');a.load()}}catch(e){{}}try{{new A('{target}').play()}}catch(e){{}}</script>"
        ))
    });
    let mut a = restricted(&site);
    ok(&mut a, "open", json!({ "url": site.url("/") }));
    pump(&mut a, Duration::from_millis(900), || false);
    assert_eq!(bad.connections(), 0);
}

#[test]
fn popups_and_clicks_inside_a_frame_are_checked() {
    let files = Files::new("frame");
    let bad = forbidden();
    let (web, file) = (bad.url("/x"), files.url("s.html"));
    let site = {
        let (web, file) = (web.clone(), file.clone());
        serve(move |path| match path {
            "/inner" => page(format!(
                "<a id=a href='{web}' target=_blank>blank web</a> <a id=b href='{file}' target=_blank>blank file</a>\
                 <button id=c onclick=\"window.open('{web}')\">open web</button> <button id=d onclick=\"window.open('{file}')\">open file</button>\
                 <a id=e href='{web}' target=_top>top web</a> <a id=f href='{file}' target=_top>top file</a>\
                 <a id=g href='{web}'>self web</a> <a id=h href='{file}'>self file</a>"
            )),
            _ => page("<iframe src='/inner' width=800 height=400></iframe>"),
        })
    };
    for allow_file in [false, true] {
        for (id, flag) in [("a", "local"), ("b", "file"), ("c", "local"), ("d", "file"), ("e", "local"), ("f", "file"), ("g", "local"), ("h", "file")] {
            let mut a = Agent::new(Config { allow_file, test_public_addrs: vec![site.addr()], ..config() });
            ok(&mut a, "open", json!({ "url": site.url("/") }));
            let mut out = run(&mut a, "click", json!({ "selector": format!("#{id}") })).unwrap_or_else(|e| e);
            if a.tabs.len() > 1 {
                let popup = a.tabs[1].id;
                out.push_str(&run(&mut a, "tabs", json!({ "action": "switch", "id": popup })).unwrap_or_else(|e| e));
            }
            assert!(!out.contains("SECRET") && !out.contains("FORBIDDEN-CONTENT"), "{id}: {out}");
            // A popup to a file may be dropped by the engine before the agent sees it.
            if flag == "local" {
                assert!(out.contains("--allow-local"), "allow_file={allow_file} {id}: {out}");
            }
        }
    }
    assert_eq!(bad.connections(), 0);
}

#[test]
fn batch_and_followed_eval_are_checked() {
    let bad = forbidden();
    let site = serve(|_| page("<p>ok</p>"));
    let mut a = restricted(&site);
    ok(&mut a, "open", json!({ "url": site.url("/") }));
    let e = err(&mut a, "batch", json!({ "steps": [{ "tool": "open", "args": { "url": bad.url("/b") } }] }));
    assert!(e.contains("--allow-local"), "{e}");
    let e = err(&mut a, "debug", json!({ "eval": format!("location='{}'", bad.url("/e")), "follow": true }));
    assert!(e.contains("--allow-local"), "{e}");
    let e = err(&mut a, "batch", json!({ "steps": [{ "tool": "debug", "args": { "eval": format!("location='{}'", bad.localhost("/f")), "follow": true } }] }));
    assert!(e.contains("--allow-local"), "{e}");
    assert_eq!(bad.connections(), 0);
}

#[test]
fn saving_a_download_that_now_redirects_to_a_local_address_is_refused() {
    let bad = forbidden();
    let (to, asked) = (bad.url("/dl"), AtomicUsize::new(0));
    let site = serve(move |path| match path {
        "/dl" if asked.fetch_add(1, Ordering::SeqCst) == 0 => {
            (200, "application/octet-stream", b"data".to_vec(), vec![("Content-Disposition".into(), "attachment; filename=a.bin".into())])
        }
        "/dl" => redirect(to.clone()),
        _ => page("<a href='/dl'>get</a>"),
    });
    let files = Files::new("save");
    let out = files.dir.join("saved.bin");
    let mut a = restricted(&site);
    ok(&mut a, "open", json!({ "url": site.url("/") }));
    ok(&mut a, "click", json!({ "selector": "a" }));
    let e = err(&mut a, "tabs", json!({ "action": "download", "id": 1, "path": out.to_string_lossy() }));
    assert!(e.contains("--allow-local"), "{e}");
    assert_eq!(bad.connections(), 0);
    assert!(!std::fs::read_to_string(&out).unwrap_or_default().contains("data"));
}

/// The refusal of a local file is told by the engine, not by the console,
/// where a page writes what it likes: that text must not enter a tool result.
#[test]
fn a_page_cannot_forge_a_refusal() {
    let site = serve(|_| page("<button onclick=\"console.error('Not allowed to load local resource: FORGED')\">go</button>"));
    let mut a = restricted(&site);
    ok(&mut a, "open", json!({ "url": site.url("/") }));
    let out = ok(&mut a, "click", json!({ "selector": "button" }));
    assert!(!out.contains("Navigation blocked") && !out.contains("navigation blocked"), "{out}");
}
