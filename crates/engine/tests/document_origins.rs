//! The URL a document may take without navigating, and the storage
//! area of each origin. Loopback servers only.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, LocalStorage, Page, Viewport};

const VIEWPORT: Viewport = Viewport { width: 640.0, height: 480.0 };

fn engine() -> Engine {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    engine
}

fn url(text: &str) -> Url {
    Url::parse(text).unwrap()
}

fn page(engine: &mut Engine, at: &str, body: &str) -> Page {
    engine.load_html(&format!("<!doctype html><body>{body}"), url(at), VIEWPORT)
}

fn eval(engine: &Engine, page: &mut Page, js: &str) -> String {
    engine.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

/// Run the page until `condition` holds.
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

/// A request as the server saw it: path, then the lower-cased header block.
type Seen = Arc<Mutex<Vec<(String, String)>>>;

/// A loopback server answering each path with what `route` gives it.
fn serve(route: impl Fn(&str) -> (&'static str, String) + Send + Sync + 'static) -> (String, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen: Seen = Default::default();
    let log = seen.clone();
    let route = Arc::new(route);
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
                let head = String::from_utf8_lossy(&head).to_string();
                let path = head.split(' ').nth(1).unwrap_or("").to_string();
                log.lock().unwrap().push((path.clone(), head.to_ascii_lowercase()));
                let (kind, body) = route(&path);
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n{body}", body.len());
            });
        }
    });
    (format!("http://127.0.0.1:{port}"), seen)
}

/// Try a history URL change and describe what it left behind.
const ATTEMPT: &str = r#"<script>
window.pops = 0;
addEventListener('popstate', () => window.pops++);
window.attempt = (method, to) => {
  const before = [location.href, history.length, JSON.stringify(history.state), navigation.entries().length].join(' ');
  let result = 'changed';
  try { history[method]({ n: 9 }, '', to); } catch (e) { result = e instanceof DOMException ? e.name : 'other ' + e; }
  const after = [location.href, history.length, JSON.stringify(history.state), navigation.entries().length].join(' ');
  return before === after ? result + ' unchanged' : result;
};
</script>"#;

fn refused(engine: &Engine, page: &mut Page, targets: &[&str]) {
    for target in targets {
        for method in ["pushState", "replaceState"] {
            let got = eval(engine, page, &format!("attempt('{method}', '{target}')"));
            assert_eq!(got, "SecurityError unchanged", "{method} {target}");
        }
    }
}

#[test]
fn history_url_changes_stay_in_the_documents_origin() {
    let mut engine = engine();
    let mut page = page(&mut engine, "http://a.example.test/app", ATTEMPT);
    refused(&engine, &mut page, &[
        "http://b.example.test/", "http://a.example.test:8080/", "https://a.example.test/",
        "http://user@a.example.test/", "http://:secret@a.example.test/", "//b.example.test/x",
        "data:text/html,x", "about:blank", "blob:http://a.example.test/id", "http://[",
    ]);
    assert_eq!(page.location_url().to_string(), "http://a.example.test/app");

    // The same calls inside the origin, traversal and fragments keep working.
    eval(&engine, &mut page, "history.pushState({n: 1}, '', '/one?q=1'); history.pushState({n: 2}, '', 'two'); history.replaceState({n: 3}, '', '/three')");
    assert_eq!(eval(&engine, &mut page, "location.href + ' ' + history.length + ' ' + history.state.n"), "http://a.example.test/three 3 3");
    assert_eq!(page.location_url().to_string(), "http://a.example.test/three");
    eval(&engine, &mut page, "history.back()");
    wait(&engine, &mut page, "location.pathname === '/one' && window.pops === 1 && history.state.n === 1");
    eval(&engine, &mut page, "history.forward()");
    wait(&engine, &mut page, "location.pathname === '/three' && window.pops === 2 && history.state.n === 3");
    eval(&engine, &mut page, "window.hashes = []; addEventListener('hashchange', e => hashes.push(new URL(e.newURL).hash)); location.hash = 'part'");
    wait(&engine, &mut page, "hashes.join() === '#part' && location.href === 'http://a.example.test/three#part'");
}

#[test]
fn documents_without_a_web_origin_only_change_what_the_url_rules_allow() {
    let mut engine = engine();
    let mut file = page(&mut engine, "file:///dir/a.html", ATTEMPT);
    refused(&engine, &mut file, &["file:///dir/b.html", "file:///etc/x", "http://a.example.test/dir/a.html"]);
    assert_eq!(eval(&engine, &mut file, "attempt('pushState', '?q=1#c')"), "changed");
    assert_eq!(file.location_url().to_string(), "file:///dir/a.html?q=1#c");

    let mut data = page(&mut engine, "data:text/html,one", ATTEMPT);
    refused(&engine, &mut data, &["data:text/html,two", "http://a.example.test/"]);
    assert_eq!(eval(&engine, &mut data, "attempt('pushState', '#c')"), "changed");
    // Nor does a traversal asked for by the embedder move it elsewhere.
    assert!(engine.navigate_fragment(&mut data, url("data:text/html,two"), false, true).is_none());

    let frames = r#"<iframe id=blank></iframe><iframe id=doc srcdoc="<p>x</p>"></iframe>"#;
    let mut parent = page(&mut engine, "http://a.example.test/app", frames);
    wait(&engine, &mut parent, "document.getElementById('doc').contentDocument.querySelector('p') !== null");
    for id in ["blank", "doc"] {
        let got = eval(&engine, &mut parent, &format!(r#"(() => {{
            const w = document.getElementById('{id}').contentWindow, before = w.location.href;
            const out = ['http://a.example.test/x', 'http://b.example.test/', 'about:config'].map(to => {{
                try {{ w.history.pushState(null, '', to); return 'changed'; }} catch (e) {{ return e.name; }}
            }});
            out.push(String(w.location.href === before));
            w.history.pushState(null, '', before + '#h');
            out.push(w.location.hash);
            return out.join();
        }})()"#));
        assert_eq!(got, "SecurityError,SecurityError,SecurityError,true,#h", "{id}");
    }
}

#[test]
fn a_traversal_checks_the_url_of_the_entry_it_is_given() {
    let mut engine = engine();
    let mut page = page(&mut engine, "http://a.example.test/app", ATTEMPT);
    eval(&engine, &mut page, r#"
        history.pushState({n: 1}, '', '/one');
        const proto = NavigationHistoryEntry.prototype;
        window.original = Object.getOwnPropertyDescriptor(proto, 'url');
        Object.defineProperty(proto, 'url', { configurable: true, get: () => 'http://b.example.test/' });
        window.done = false;
        history.back();
        setTimeout(() => setTimeout(() => window.done = true, 0), 0);
    "#);
    wait(&engine, &mut page, "window.done");
    assert_eq!(eval(&engine, &mut page, "[location.href, window.pops, history.state.n, navigation.currentEntry.index].join()"), "http://a.example.test/one,0,1,1");
    assert_eq!(page.location_url().to_string(), "http://a.example.test/one");
    // The same through symbols the page finds on the entries.
    eval(&engine, &mut page, r#"
        Object.defineProperty(NavigationHistoryEntry.prototype, 'url', original);
        for (const entry of navigation.entries())
          for (const s of Object.getOwnPropertySymbols(entry)) entry[s].url = 'http://b.example.test/';
        window.done = false;
        history.back();
        setTimeout(() => setTimeout(() => window.done = true, 0), 0);
    "#);
    wait(&engine, &mut page, "window.done");
    assert_eq!(page.location_url().to_string(), "http://a.example.test/one");
    assert_eq!(eval(&engine, &mut page, "location.href + ' ' + window.pops"), "http://a.example.test/one 0");
}

#[test]
fn requests_after_a_refused_url_change_keep_the_documents_origin() {
    let (other, other_seen) = serve(|_| ("text/html", String::new()));
    let target = other.clone();
    let (own, _) = serve(move |path| match path {
        "/app" => ("text/html", format!("<!doctype html><body><script>
            try {{ history.pushState(null, '', '{target}/bank'); }} catch (e) {{}}
            const image = new Image(); image.src = '{target}/image'; window.parts = 0;
            image.onload = image.onerror = () => parts++;
            const frame = document.createElement('iframe'); frame.onload = () => parts++;
            frame.src = '{target}/frame'; document.body.append(frame);
        </script>")),
        _ => ("text/html", String::new()),
    });
    let mut engine = engine();
    let mut page = engine.load(&format!("{own}/app"), VIEWPORT).unwrap();
    wait(&engine, &mut page, "window.parts >= 2");
    let seen = other_seen.lock().unwrap();
    for path in ["/image", "/frame"] {
        let (_, head) = seen.iter().find(|(p, _)| p == path).unwrap_or_else(|| panic!("no request for {path}"));
        assert!(head.contains(&format!("referer: {own}/")), "{head}");
        assert!(!head.contains("/bank"), "{head}");
        assert!(head.contains("sec-fetch-site: same-site"), "{head}");
    }
}

/// Read one key of both areas in the window `w`.
const READ: &str = "const read = w => { try { return w.localStorage.getItem('k') + '/' + w.sessionStorage.getItem('k'); } catch (e) { return e.name; } };";

#[test]
fn inherited_documents_share_their_creators_storage_area() {
    let mut engine = engine();
    let body = r#"<iframe id=blank></iframe><iframe id=doc srcdoc="<iframe></iframe>"></iframe>"#;
    let mut a = page(&mut engine, "http://a.example.test/", body);
    wait(&engine, &mut a, "document.getElementById('doc').contentDocument.querySelector('iframe') !== null && document.getElementById('doc').contentDocument.querySelector('iframe').contentDocument !== null");
    eval(&engine, &mut a, &format!(r#"{READ}
        window.blank = document.getElementById('blank').contentWindow;
        window.doc = document.getElementById('doc').contentWindow;
        window.nested = doc.document.querySelector('iframe').contentWindow;
        window.events = [];
        for (const [name, w] of [['blank', blank], ['doc', doc], ['nested', nested]])
            w.addEventListener('storage', e => events.push(name + ':' + e.key + '=' + e.newValue + '@' + e.url));
        localStorage.setItem('k', 'a'); sessionStorage.setItem('k', 's');
        window.got = [read(blank), read(doc), read(nested)].join();"#));
    assert_eq!(eval(&engine, &mut a, "got"), "a/s,a/s,a/s");
    wait(&engine, &mut a, "events.length === 6");
    assert_eq!(eval(&engine, &mut a, "events.filter(e => e.endsWith('@http://a.example.test/')).length"), "6");

    // Another origin's inherited documents see none of it, and the reverse.
    let mut b = page(&mut engine, "http://b.example.test/", "<iframe></iframe>");
    let got = eval(&engine, &mut b, &format!("{READ} const w = document.querySelector('iframe').contentWindow; const first = read(w); w.localStorage.setItem('k', 'b'); first + ' ' + localStorage.getItem('k')"));
    assert_eq!(got, "null/null b");
    assert_eq!(eval(&engine, &mut a, "blank.localStorage.getItem('k')"), "a");
}

#[test]
fn documents_with_an_opaque_origin_have_no_storage_area() {
    let mut engine = engine();
    let probe = "(() => ['localStorage', 'sessionStorage'].map(area => { try { window[area]; return 'open'; } catch (e) { return e.name; } }).join())()";
    for at in ["data:text/html,x", "about:blank"] {
        let mut top = page(&mut engine, at, "");
        assert_eq!(eval(&engine, &mut top, probe), "SecurityError,SecurityError", "{at}");
    }
    let report = "parent.postMessage(['localStorage','sessionStorage'].map(a => { try { self[a]; return 'open'; } catch (e) { return e.name; } }).join(), '*')";
    let body = format!("<script>window.got = []; onmessage = e => got.push(e.data);</script>
        <iframe src=\"data:text/html,<script>{}</script>\"></iframe>
        <iframe sandbox=allow-scripts srcdoc=\"<script>{}</script>\"></iframe>", report.replace("=>", "=%3E"), report);
    let mut a = page(&mut engine, "http://a.example.test/", &body);
    wait(&engine, &mut a, "got.length === 2");
    assert_eq!(eval(&engine, &mut a, "got.join(' ')"), "SecurityError,SecurityError SecurityError,SecurityError");
}

#[test]
fn file_documents_keep_a_storage_area_of_their_own() {
    let mut engine = engine();
    let mut first = page(&mut engine, "file:///dir/a.html", "<script>localStorage.setItem('k', 'f'); window.got = null; onmessage = e => got = e.data;</script><iframe srcdoc=\"<script>parent.postMessage(localStorage.getItem('k'), '*')</script>\"></iframe>");
    wait(&engine, &mut first, "got !== null");
    assert_eq!(eval(&engine, &mut first, "got"), "f");
    let mut second = page(&mut engine, "file:///dir/b.html", "");
    assert_eq!(eval(&engine, &mut second, "localStorage.getItem('k')"), "f");
    let storage = engine.local_storage.lock().unwrap().entries("file://");
    assert_eq!(storage, [("k".to_string(), "f".to_string())]);
}

#[test]
fn a_stored_null_area_is_neither_read_nor_written_back() {
    let path = std::env::temp_dir().join(format!("rh-null-area-{}.txt", std::process::id()));
    std::fs::write(&path, "null\tk\told\nhttp://a.example.test\tk\tkept\n").unwrap();
    let mut storage = LocalStorage::load(path.clone());
    assert_eq!(storage.entries("null"), []);
    storage.set("http://a.example.test", "more", Some("1"));
    storage.save().unwrap();
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains("kept") && !saved.contains("null\t"), "{saved}");
    let snapshot = path.with_extension("snapshot");
    std::fs::write(&snapshot, "null\tk\told\n").unwrap();
    storage.restore_snapshot(&snapshot).unwrap();
    assert_eq!(storage.origins(), Vec::<String>::new());
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(&snapshot);
}

#[test]
fn a_sandboxed_document_has_no_storage_estimate_of_its_url() {
    let (own, _) = serve(|path| match path {
        "/app" => ("text/html", "<!doctype html><body><script>window.got = null; onmessage = e => got = e.data; localStorage.setItem('k', 'vvvv');</script><iframe sandbox=allow-scripts src=/child></iframe>".to_string()),
        _ => ("text/html", "<script>navigator.storage.estimate().then(e => 'usage ' + (e.usage > 0), e => e.name).then(r => parent.postMessage(r, '*'))</script>".to_string()),
    });
    let mut engine = engine();
    let mut page = engine.load(&format!("{own}/app"), VIEWPORT).unwrap();
    wait(&engine, &mut page, "window.got !== null");
    assert_eq!(eval(&engine, &mut page, "got"), "TypeError");
}
