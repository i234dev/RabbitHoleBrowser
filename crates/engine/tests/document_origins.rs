//! The URL a document may take without navigating, the storage area of each
//! origin, and the origin of object URLs. Loopback servers only.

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
                if kind == "redirect" {
                    let _ = write!(stream, "HTTP/1.1 302 Found\r\nLocation: {body}\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    return;
                }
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
fn object_urls_name_the_origin_of_their_creator() {
    let mut engine = engine();
    let body = r#"<iframe id=blank></iframe><script>window.got = null; onmessage = e => got = e.data;</script>
        <iframe sandbox=allow-scripts srcdoc="<script>parent.postMessage(URL.createObjectURL(new Blob(['x'])), '*')</script>"></iframe>"#;
    let mut a = page(&mut engine, "http://a.example.test/", body);
    wait(&engine, &mut a, "got !== null");
    assert_eq!(eval(&engine, &mut a, "got.startsWith('blob:null/')"), "true");
    assert_eq!(eval(&engine, &mut a, "URL.createObjectURL(new Blob(['x'])).startsWith('blob:http://a.example.test/')"), "true");
    assert_eq!(eval(&engine, &mut a, "document.getElementById('blank').contentWindow.URL.createObjectURL(new Blob(['x'])).startsWith('blob:http://a.example.test/')"), "true");
}

/// A document that stores what it can see of its embedder's storage.
const BLOB_DOCUMENT: &str = r#"window.blobDocument = () => URL.createObjectURL(new Blob([
  "<script>let seen; try { seen = localStorage.getItem('mine'); } catch (e) { seen = e.name; } top.postMessage(seen + ' ' + origin, '*')<\/script>"
], { type: 'text/html' }));"#;

#[test]
fn an_object_url_document_has_its_creators_origin_and_its_frames_sandbox() {
    let mut engine = engine();
    let body = format!("<script>{BLOB_DOCUMENT} window.got = []; onmessage = e => got.push(e.data); localStorage.setItem('mine', 'secret');</script><iframe id=child></iframe>");
    let mut a = page(&mut engine, "http://a.example.test/", &body);
    eval(&engine, &mut a, "const u = blobDocument(); const f = document.createElement('iframe'); f.src = u; document.body.append(f)");
    wait(&engine, &mut a, "got.length === 1");
    // A same-origin child of the creator may use it too.
    eval(&engine, &mut a, "window.made = blobDocument(); document.getElementById('child').srcdoc = '<script>const g = document.createElement(\\'iframe\\'); g.src = parent.made; document.documentElement.append(g)</scr' + 'ipt>'");
    wait(&engine, &mut a, "got.length === 2");
    eval(&engine, &mut a, "const s = document.createElement('iframe'); s.sandbox = 'allow-scripts'; s.src = blobDocument(); document.body.append(s)");
    wait(&engine, &mut a, "got.length === 3");
    assert_eq!(eval(&engine, &mut a, "got.join()"), "secret http://a.example.test,secret http://a.example.test,SecurityError null");
    assert_eq!(eval(&engine, &mut a, "window.read = null; fetch(blobDocument()).then(r => r.text()).then(t => read = t.length > 0); 1"), "1");
    wait(&engine, &mut a, "read === true");
}

#[test]
fn another_origin_cannot_frame_or_read_an_object_url() {
    let (other, _) = serve(|_| ("text/html", r#"<!doctype html><body><script>
        onmessage = e => {
          const url = e.data;
          fetch(url).then(() => 'read', () => 'refused').then(fetched => {
            const frame = document.createElement('iframe');
            frame.onload = () => parent.postMessage('done ' + fetched, '*');
            frame.src = url; document.body.append(frame);
          });
        };
        parent.postMessage('ready', '*');
    </script>"#.to_string()));
    let mut engine = engine();
    let body = format!("<script>{BLOB_DOCUMENT} window.got = []; localStorage.setItem('mine', 'secret');
        onmessage = e => {{ if (e.data === 'ready') e.source.postMessage(blobDocument(), '*'); else got.push(e.data); }};</script>
        <iframe src='{other}/child'></iframe>");
    let mut a = page(&mut engine, "http://a.example.test/", &body);
    wait(&engine, &mut a, "got.includes('done refused')");
    assert_eq!(eval(&engine, &mut a, "got.join()"), "done refused");
}

/// A worker script that reports its origin, the object stores of the database
/// it finds and what it fetches.
const WORKER: &str = r#"window.worker = () => `
  onmessage = async e => {
    const url = e.data;
    let stores;
    try {
      const open = indexedDB.open('embedder');
      stores = await new Promise(done => {
        open.onsuccess = () => done(Array.from(open.result.objectStoreNames).join('+') || 'empty');
        open.onerror = () => done('error');
      });
    } catch (error) { stores = error.name; }
    let fetched;
    try { fetched = await (await fetch(url)).text(); } catch (error) { fetched = 'refused'; }
    postMessage(self.origin + ' ' + stores + ' ' + fetched);
  };`;"#;

#[test]
fn workers_from_object_urls_keep_their_creators_origin() {
    let mut engine = engine();
    let body = format!(r#"<script>{WORKER} window.got = {{}}; onmessage = e => got[e.data[0]] = e.data[1];
        window.made = false;
        const open = indexedDB.open('embedder');
        open.onupgradeneeded = () => open.result.createObjectStore('secrets');
        open.onsuccess = () => {{ open.result.close(); made = true; }};
        </script>"#);
    let mut a = page(&mut engine, "http://a.example.test/", &body);
    wait(&engine, &mut a, "made");
    eval(&engine, &mut a, r#"
        const note = URL.createObjectURL(new Blob(['note']));
        const script = URL.createObjectURL(new Blob([worker()], { type: 'text/javascript' }));
        const w = new Worker(script); w.onmessage = e => got.blob = e.data; w.postMessage(note);
        const d = new Worker('data:text/javascript,' + encodeURIComponent(worker())); d.onmessage = e => got.data = e.data; d.postMessage(note);
        const sandboxed = `<script>
          onerror = m => parent.postMessage(['sandboxed', 'script ' + m], '*');
          ${'window.worker = () => ' + JSON.stringify(worker()) + ';'}
          const note = URL.createObjectURL(new Blob(['own']));
          const w = new Worker(URL.createObjectURL(new Blob([worker()], { type: 'text/javascript' })));
          w.onmessage = e => parent.postMessage(['sandboxed', e.data], '*'); w.onerror = e => parent.postMessage(['sandboxed', 'error ' + e.message], '*'); w.postMessage(note);
        <\/script>`;
        const f = document.createElement('iframe'); f.sandbox = 'allow-scripts'; f.srcdoc = sandboxed; document.body.append(f);
    "#);
    wait(&engine, &mut a, "got.blob !== undefined");
    wait(&engine, &mut a, "got.data !== undefined");
    wait(&engine, &mut a, "got.sandboxed !== undefined");
    assert_eq!(eval(&engine, &mut a, "got.blob"), "http://a.example.test secrets note");
    assert_eq!(eval(&engine, &mut a, "got.data"), "null SecurityError refused");
    assert_eq!(eval(&engine, &mut a, "got.sandboxed"), "null SecurityError own");
}

#[test]
fn a_sandboxed_document_has_no_storage_estimate_of_its_url() {
    let (own, _) = serve(|path| match path {
        "/app" => ("text/html", "<!doctype html><body><script>window.got = null; onmessage = e => got = e.data; localStorage.setItem('k', 'vvvv');</script><iframe sandbox=allow-scripts src=/child></iframe>".to_string()),
        // The page's own `origin` property does not decide this.
        _ => ("text/html", "<script>origin = 'https://other.test'; navigator.storage.estimate().then(e => 'usage ' + (e.usage > 0), e => e.name).then(r => parent.postMessage(r, '*'))</script>".to_string()),
    });
    let mut engine = engine();
    let mut page = engine.load(&format!("{own}/app"), VIEWPORT).unwrap();
    wait(&engine, &mut page, "window.got !== null");
    assert_eq!(eval(&engine, &mut page, "got"), "TypeError");
}

#[test]
fn an_object_url_frame_inside_srcdoc_inherits_origin_and_policies() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let own = format!("http://{}", listener.local_addr().unwrap());
    let body = r#"<!doctype html><body><script>localStorage.setItem('mine', 'secret'); window.got = null; onmessage = e => got = e.data;</script>
<iframe srcdoc="<script>
  const inner = '<script>let ran; try { eval(`1`); ran = `eval`; } catch (e) { ran = `no-eval`; }'
    + ' top.postMessage([origin, localStorage.getItem(`mine`), ran, document.permissionsPolicy.allowsFeature(`camera`), document.permissionsPolicy.allowsFeature(`geolocation`)].join(), `*`)<\/script>';
  const frame = document.createElement('iframe');
  frame.src = URL.createObjectURL(new Blob([inner], { type: 'text/html' }));
  document.body.append(frame);
</script>"></iframe>"#;
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut chunk = [0u8; 4096];
            let _ = stream.read(&mut chunk);
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Security-Policy: script-src 'unsafe-inline' blob:\r\nPermissions-Policy: camera=()\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    let mut engine = engine();
    let mut page = engine.load(&format!("{own}/app"), VIEWPORT).unwrap();
    wait(&engine, &mut page, "window.got !== null");
    assert_eq!(eval(&engine, &mut page, "got"), format!("{own},secret,no-eval,false,true"));
}

#[test]
fn document_open_from_an_inherited_frame_keeps_the_origins() {
    let (own, _) = serve(|path| match path {
        "/blank" => ("text/html", "<!doctype html><body><iframe></iframe>".to_string()),
        _ => ("text/html", "<!doctype html><body><iframe srcdoc=\"<body>\"></iframe>".to_string()),
    });
    let report = "(async () => { window.got = [origin, localStorage.getItem('k'), sessionStorage.getItem('k'), \
        await (await fetch(window.made)).text(), URL.createObjectURL(new Blob([])).startsWith('blob:' + origin)].join(); })()";
    for path in ["/blank", "/srcdoc"] {
        let mut engine = engine();
        let mut a = engine.load(&format!("{own}{path}"), VIEWPORT).unwrap();
        wait(&engine, &mut a, "document.querySelector('iframe').contentDocument.body !== null");
        eval(&engine, &mut a, "localStorage.setItem('k', 'l'); sessionStorage.setItem('k', 's'); window.made = URL.createObjectURL(new Blob(['b'])); \
            const d = document.querySelector('iframe').contentDocument; const s = d.createElement('script'); \
            s.textContent = 'parent.document.open()'; d.body.append(s)");
        wait(&engine, &mut a, "document.querySelector('iframe') === null");
        assert_ne!(eval(&engine, &mut a, "document.URL"), format!("{own}{path}"), "the frame is the caller");
        eval(&engine, &mut a, "document.write('<body><p>written</p>'); document.close()");
        eval(&engine, &mut a, report);
        wait(&engine, &mut a, "window.got !== undefined");
        assert_eq!(eval(&engine, &mut a, "got"), format!("{own},l,s,b,true"), "{path}");
        assert_eq!(eval(&engine, &mut a, "document.body.textContent"), "written", "{path}");
    }
}

/// The reverse direction: a frame's document keeps its creator's origin when
/// the creator opens it.
#[test]
fn document_open_of_an_inherited_frame_by_its_creator_keeps_the_origin() {
    let (own, _) = serve(|_| ("text/html", "<!doctype html><body><iframe></iframe><iframe srcdoc=\"<body>\"></iframe>".to_string()));
    let mut engine = engine();
    let mut a = engine.load(&format!("{own}/app"), VIEWPORT).unwrap();
    wait(&engine, &mut a, "frames[1].document.body !== null && frames[1].document.URL === 'about:srcdoc'");
    eval(&engine, &mut a, "localStorage.setItem('k', 'l'); for (const f of document.querySelectorAll('iframe')) { \
        const d = f.contentDocument; d.open(); d.write('<script>parent.document.title += [origin, localStorage.getItem(\"k\")].join() + \";\"</scr' + 'ipt>'); d.close(); }");
    wait(&engine, &mut a, "document.title.split(';').length === 3");
    assert_eq!(eval(&engine, &mut a, "document.title"), format!("{own},l;{own},l;"));
}

/// A service worker's script and import requests are made for the client that
/// registered it: whichever document runs the job, they carry that client's
/// origin and are listed in no document's resource timing.
#[test]
fn service_worker_job_requests_belong_to_the_registering_client() {
    let (other, seen) = serve(|path| match path {
        "/frame" => ("text/html", "<!doctype html><body><script>(async () => { \
            await navigator.serviceWorker.register('/module.js', {type: 'module', scope: '/module/'}); \
            await navigator.serviceWorker.register('/sw.js'); await navigator.serviceWorker.ready; \
            parent.postMessage(performance.getEntriesByType('resource').map(e => e.name).join(), '*'); })();</script>".to_string()),
        "/sw.js" => ("text/javascript", "importScripts('/first.js'); oninstall = () => importScripts('/installed.js');".to_string()),
        "/module.js" => ("text/javascript", "import './static.js';".to_string()),
        _ => ("text/javascript", String::new()),
    });
    let frame = format!("{other}/frame");
    let (own, _) = serve(move |_| ("text/html", format!("<!doctype html><body><script>window.got = null; onmessage = e => got = e.data;</script><iframe src=\"{frame}\"></iframe>")));
    let mut engine = engine();
    let mut page = engine.load(&format!("{own}/app"), VIEWPORT).unwrap();
    wait(&engine, &mut page, "got !== null");
    let entries = eval(&engine, &mut page, "got + ',' + performance.getEntriesByType('resource').map(e => e.name).join()");
    assert!(!entries.contains(".js"), "{entries}");
    let seen = seen.lock().unwrap();
    for script in ["/sw.js", "/first.js", "/installed.js", "/module.js", "/static.js"] {
        let (_, head) = seen.iter().find(|(path, _)| path == script).unwrap_or_else(|| panic!("{script} was not requested"));
        let head = head.to_ascii_lowercase();
        assert!(head.contains("sec-fetch-site: same-origin"), "{script}: {head}");
        assert!(!head.contains(&own.to_ascii_lowercase()), "{script}: {head}");
    }
}

/// Wait until the server has been asked for `path`; its header block.
fn requested(engine: &Engine, page: &mut Page, seen: &Seen, path: &str) -> String {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some((_, head)) = seen.lock().unwrap().iter().find(|(p, _)| p == path) {
            return head.clone();
        }
        assert!(Instant::now() < end, "{path} was not requested; console={:?}", page.take_console());
        engine.tick(page);
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// What a service worker requests while it handles events is its own, when a
/// document of another origin is the one running it.
#[test]
fn service_worker_event_requests_belong_to_the_worker() {
    let (other, seen) = serve(|path| match path {
        "/frame" => ("text/html", "<!doctype html><body><script>navigator.serviceWorker.register('/sw.js').then(() => parent.postMessage('registered', '*'));</script>".to_string()),
        "/sw.js" => ("text/javascript", "oninstall = e => e.waitUntil(new Promise(done => setTimeout(done, 500)).then(() => { \
            new WebSocket(location.origin.replace('http', 'ws') + '/socket'); new EventSource('/events'); return fetch('/own-data'); }));".to_string()),
        _ => ("text/plain", String::new()),
    });
    let frame = format!("{other}/frame");
    let (own, _) = serve(move |_| ("text/html", format!("<!doctype html><body><script>onmessage = () => document.querySelector('iframe').remove();</script><iframe src=\"{frame}\"></iframe>")));
    let mut engine = engine();
    let mut page = engine.load(&format!("{own}/app"), VIEWPORT).unwrap();
    wait(&engine, &mut page, "document.querySelector('iframe') === null");
    let socket = requested(&engine, &mut page, &seen, "/socket");
    assert!(socket.contains(&format!("origin: {other}")), "{socket}");
    for path in ["/events", "/own-data"] {
        let data = requested(&engine, &mut page, &seen, path);
        assert!(data.contains("sec-fetch-site: same-origin"), "{path}: {data}");
    }
}

/// A module worker's imports are requested for the worker, whatever URL the
/// importing module has: one it was redirected to, or a data: URL.
#[test]
fn service_worker_imports_keep_the_workers_origin() {
    let (far, far_seen) = serve(|path| match path {
        "/far.js" => ("text/javascript", "import './deeper.js';".to_string()),
        _ => ("text/javascript", String::new()),
    });
    let (hop, via, deeper) = (format!("{far}/far.js"), format!("{far}/through-data.js"), format!("{far}/deeper.js"));
    let (own, _) = serve(move |path| match path {
        "/app" => ("text/html", "<!doctype html><body><script>window.got = null; \
            navigator.serviceWorker.register('/module.js', {type: 'module'}).then(() => got = 'ok', e => got = String(e));</script>".to_string()),
        "/module.js" => ("text/javascript", format!("import './hop.js'; import 'data:text/javascript,import \"{via}\"';")),
        "/hop.js" => ("redirect", hop.clone()),
        // (A relative import of the redirected module is asked of this server.)
        "/deeper.js" => ("text/javascript", format!("import '{deeper}';")),
        _ => ("text/plain", String::new()),
    });
    let mut engine = engine();
    let mut page = engine.load(&format!("{own}/app"), VIEWPORT).unwrap();
    wait(&engine, &mut page, "got !== null");
    assert_eq!(eval(&engine, &mut page, "got"), "ok");
    for path in ["/far.js", "/deeper.js", "/through-data.js"] {
        let head = requested(&engine, &mut page, &far_seen, path);
        // Another origin to the worker: asked for the importing module's own
        // origin, it would read `same-origin`.
        assert!(head.contains("sec-fetch-site: same-site"), "{path}: {head}");
    }
}

/// What a service worker lets through stays the request of the document that
/// made it, whichever document runs the worker: its origin, its referrer and its
/// resource timing.
fn pass_through(parent_runs_scripts: bool) {
    let (other, seen) = serve(|path| match path {
        // Asks as soon as it is controlled, while the worker is still activating:
        // the event is dispatched by whichever document runs the worker then.
        "/frame" => ("text/html", "<!doctype html><body><script>navigator.serviceWorker.oncontrollerchange = () => { \
            const worker = new Worker('/worker.js'); \
            Promise.all([fetch('/data'), new Promise(done => worker.onmessage = done)]).then(() => setTimeout(() => \
                fetch('/report?' + performance.getEntriesByType('resource').map(e => new URL(e.name).pathname).join()), 50)); \
          }; navigator.serviceWorker.register('/sw.js');</script>".to_string()),
        "/sw.js" => ("text/javascript", "onactivate = e => e.waitUntil(clients.claim().then(() => new Promise(done => setTimeout(done, 300)))); onfetch = () => {};".to_string()),
        "/worker.js" => ("text/javascript", "postMessage('up');".to_string()),
        _ => ("text/plain", String::new()),
    });
    let frame = format!("{other}/frame");
    // The sandboxed sibling says so if it is ever listed one of those requests.
    let sibling = format!("<script>setInterval(() => {{ if (performance.getEntriesByType('resource').some(e => /data|worker/.test(e.name))) new Image().src = '{other}/listed-by-sibling'; }}, 5);</script>");
    let script = if parent_runs_scripts { "<script>setInterval(() => {}, 5);</script>" } else { "" };
    let (own, _) = serve(move |_| ("text/html", format!("<!doctype html><body>{script}<iframe sandbox='allow-scripts' srcdoc=\"{sibling}\"></iframe><iframe src=\"{frame}\"></iframe>")));
    let mut engine = engine();
    let mut page = engine.load(&format!("{own}/app"), VIEWPORT).unwrap();
    let end = Instant::now() + Duration::from_secs(20);
    let report = loop {
        let found = seen.lock().unwrap().iter().find(|(p, _)| p.starts_with("/report?")).map(|(p, _)| p.clone());
        if let Some(found) = found { break found; }
        assert!(Instant::now() < end, "no report: {:#?}; console={:?}", seen.lock().unwrap(), page.take_console());
        engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(2));
    };
    for path in ["/data", "/worker.js"] {
        assert!(report.contains(path), "{report}");
        let head = requested(&engine, &mut page, &seen, path);
        assert!(head.contains("sec-fetch-site: same-origin"), "{path}: {head}");
        assert!(head.contains(&format!("referer: {other}/frame")), "{path}: {head}");
        assert!(!head.contains("origin: null"), "{path}: {head}");
    }
    for _ in 0..100 {
        engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(2));
    }
    let top = eval(&engine, &mut page, "performance.getEntriesByType('resource').map(e => new URL(e.name).pathname).join()");
    assert!(!top.contains("/data") && !top.contains("/worker.js"), "{top}");
    assert!(!seen.lock().unwrap().iter().any(|(p, _)| p == "/listed-by-sibling"));
}

#[test]
fn service_worker_pass_through_requests_stay_their_documents() {
    pass_through(true);
}

#[test]
fn service_worker_pass_through_requests_stay_their_documents_beside_a_sandbox() {
    pass_through(false);
}

/// A data: worker asks as an opaque origin, also when the page it runs in is
/// controlled by a service worker that lets the request through, and when that
/// page is sandboxed.
#[test]
fn data_workers_stay_opaque_under_a_controlled_and_a_sandboxed_page() {
    let worker = |server: &str, name: &str| format!("new Worker('data:text/javascript,' + encodeURIComponent(\"fetch('{server}/{name}').then(() => postMessage(1), () => postMessage(0))\"))");
    let server: Arc<Mutex<String>> = Default::default();
    let this = server.clone();
    let (own, seen) = serve(move |path| {
        let this = this.lock().unwrap().clone();
        match path {
            "/controlled" => ("text/html", format!("<!doctype html><body><script>window.got = null; \
                navigator.serviceWorker.oncontrollerchange = async () => {{ await fetch('/page-data'); {}.onmessage = e => got = e.data; }}; \
                navigator.serviceWorker.register('/sw.js');</script>", worker(&this, "controlled-asks"))),
            "/sw.js" => ("text/javascript", "onactivate = e => e.waitUntil(clients.claim()); onfetch = () => {};".to_string()),
            "/sandboxing" => ("text/html", "<!doctype html><body><iframe sandbox='allow-scripts' src='/sandboxed'></iframe>".to_string()),
            "/sandboxed" => ("text/html", format!("<!doctype html><body><script>{};</script>", worker(&this, "sandboxed-asks"))),
            _ => ("text/plain", String::new()),
        }
    });
    *server.lock().unwrap() = own.clone();
    let mut engine = engine();
    let mut page = engine.load(&format!("{own}/controlled"), VIEWPORT).unwrap();
    wait(&engine, &mut page, "got !== null");
    // (The control: the page's own request, let through by the same worker.)
    let data = requested(&engine, &mut page, &seen, "/page-data");
    assert!(data.contains("sec-fetch-site: same-origin") && !data.contains("origin: null"), "{data}");
    let mut sandboxing = engine.load(&format!("{own}/sandboxing"), VIEWPORT).unwrap();
    requested(&engine, &mut sandboxing, &seen, "/sandboxed-asks");
    for path in ["/controlled-asks", "/sandboxed-asks"] {
        let head = requested(&engine, &mut page, &seen, path);
        assert!(head.contains("origin: null") && head.contains("sec-fetch-site: cross-site"), "{path}: {head}");
    }
}

/// Cookies and the policy's `'self'` go by a document's origin, also when its
/// URL is a blank or `srcdoc` one that says nothing of it: its own from the
/// start, or taken from the caller of `document.open()`.
#[test]
fn blank_and_srcdoc_urls_keep_the_origins_cookies_and_self() {
    let (own, seen) = serve(|path| match path {
        "/app" => ("text/html; charset=utf-8\r\nContent-Security-Policy: default-src 'self' 'unsafe-inline'", "<!doctype html><body><iframe></iframe><iframe srcdoc=\"<body>\"></iframe>".to_string()),
        _ => ("text/plain", String::new()),
    });
    let load = || {
        let mut engine = engine();
        engine.aux_windows = true;
        engine.loader.fetcher.cookies = Some(Default::default());
        let mut page = engine.load(&format!("{own}/app"), VIEWPORT).unwrap();
        wait(&engine, &mut page, "frames[1].document.body !== null && frames[1].document.URL === 'about:srcdoc'");
        eval(&engine, &mut page, "document.cookie = 'top=1'");
        (engine, page)
    };
    // The inherited documents' own scripts, and theirs after their creator
    // opens them.
    let (engine, mut a) = load();
    eval(&engine, &mut a, "window.targets = [frames[0].document, frames[1].document, window.open().document]; window.got = []; \
        targets.forEach((d, i) => { const s = d.createElement('script'); \
            s.textContent = `(window.opener || parent).got.push(document.cookie.startsWith('top=1')); document.cookie = 'k${i}=v'`; d.body.append(s); })");
    wait(&engine, &mut a, "got.join() === 'true,true,true'");
    assert_eq!(eval(&engine, &mut a, "document.cookie"), "top=1; k0=v; k1=v; k2=v");
    // Nor does a `<base>` of another origin move their `'self'` there.
    let other = own.replace("127.0.0.1", "localhost");
    eval(&engine, &mut a, &"window.based = []; targets.slice(0, 2).forEach(d => { const b = d.createElement('base'); b.href = 'OTHER/'; d.head.append(b); \
        const s = d.createElement('script'); s.textContent = `fetch('OTHER/based').then(() => parent.based.push('read'), () => parent.based.push('refused'))`; d.body.append(s); })".replace("OTHER", &other));
    wait(&engine, &mut a, "based.length === 2");
    assert_eq!(eval(&engine, &mut a, "based.join()"), "refused,refused");
    eval(&engine, &mut a, "targets.forEach(d => { d.open(); d.write('<script>(window.opener || parent).document.title += document.cookie.split(\"; \").length + \",\";</scr' + 'ipt>'); d.close(); })");
    wait(&engine, &mut a, "document.title === '4,4,4,'");

    // The other way round: the inherited document is the caller, and the
    // opened document takes its URL.
    for caller in ["frames[0]", "frames[1]", "window.open()"] {
        let (engine, mut a) = load();
        eval(&engine, &mut a, &format!("window.caller = {caller}; const d = caller.document; const s = d.createElement('script'); \
            s.textContent = '(window.opener || parent).document.open()'; d.body.append(s)"));
        wait(&engine, &mut a, "document.URL.startsWith('about:')");
        eval(&engine, &mut a, "document.write('<body><p>written</p>'); document.close()");
        assert_eq!(eval(&engine, &mut a, "origin"), own, "{caller}");
        assert_eq!(eval(&engine, &mut a, "document.cookie"), "top=1", "{caller}");
        eval(&engine, &mut a, "document.cookie = 'after=1'; window.got = null; fetch('/sent').then(r => got = r.status)");
        wait(&engine, &mut a, "got === 200");
        let sent = seen.lock().unwrap().iter().rev().find(|(path, _)| path == "/sent").unwrap().1.clone();
        assert!(sent.contains("cookie: top=1; after=1\r\n"), "{caller}: {sent}");
        // 'self' is still the origin, for elements and for scripts' requests.
        let name = caller.replace(['[', ']', '(', ')', '.'], "");
        eval(&engine, &mut a, &format!("window.shown = null; const i = document.createElement('img'); i.src = '/img-{name}'; i.onload = i.onerror = () => shown = 'done'; document.body.append(i)"));
        wait(&engine, &mut a, "shown !== null");
        assert!(seen.lock().unwrap().iter().any(|(path, _)| *path == format!("/img-{name}")), "{caller}: the image was not requested");
        seen.lock().unwrap().clear();
    }
}
