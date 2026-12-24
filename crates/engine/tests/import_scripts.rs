//! `importScripts` loads as a script element does: without CORS, under the
//! worker's own policies, and telling the page nothing about how a script of
//! another origin failed.
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rabbithole_engine::{Engine, Page, Viewport};

const JS: &str = "Content-Type: text/javascript\r\n";

/// Path -> (status, header lines, body).
type Routes = BTreeMap<String, (u16, String, String)>;

struct Server {
    origin: String,
    /// (path, headers) of each request.
    requests: Arc<Mutex<Vec<(String, String)>>>,
}

impl Server {
    fn new(routes: &[(&str, u16, &str, &str)]) -> Server {
        let routes: Routes = routes.iter().map(|(path, status, headers, body)| ((*path).into(), (*status, (*headers).into(), (*body).into()))).collect();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                answer(stream, &routes, &seen);
            }
        });
        Server { origin, requests }
    }

    fn paths(&self) -> Vec<String> {
        self.requests.lock().unwrap().iter().map(|(path, _)| path.clone()).collect()
    }
}

fn answer(mut stream: TcpStream, routes: &Routes, seen: &Mutex<Vec<(String, String)>>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut lines = BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok);
    let Some(first) = lines.next() else { return };
    let path = first.split_whitespace().nth(1).unwrap_or("/").to_string();
    let headers: String = lines.take_while(|line| !line.is_empty()).map(|line| line.to_ascii_lowercase() + "\n").collect();
    seen.lock().unwrap().push((path.clone(), headers));
    let missing = (404, "Content-Type: text/plain\r\n".to_string(), String::new());
    let (status, headers, body) = routes.get(&path).unwrap_or(&missing);
    let _ = write!(stream, "HTTP/1.1 {status} X\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
}

fn wait(engine: &Engine, page: &mut Page, condition: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while engine.eval_in_page(page, condition) != "true" {
        assert!(Instant::now() < deadline, "timed out waiting for {condition}: {:?}", page.take_console());
        engine.tick(page);
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// The messages of a worker at `/worker.js` of `site`, up to "done".
fn worker_says(site: &Server, ready: &str) -> String {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let mut page = engine.load(&format!("{}/", site.origin), Viewport { width: 320.0, height: 240.0 }).unwrap();
    wait(&engine, &mut page, ready);
    engine.eval_in_page(&mut page, "var said = []; new Worker('/worker.js').onmessage = e => said.push(e.data); 0");
    wait(&engine, &mut page, "said.includes('done')");
    engine.eval_in_page(&mut page, "said.join('\\n')").trim_matches('\'').to_string()
}

const HTML: &str = "Content-Type: text/html\r\n";
const TRY: &str = "const say = (name, url) => { try { importScripts(url); postMessage(name + ' ran'); } catch (e) { postMessage(name + ' ' + e.name + (e.message.includes('failed to load') ? '' : ' ' + e.message)); } };\n";

#[test]
fn scripts_of_another_origin_load_without_cors_and_with_muted_errors() {
    let home = Server::new(&[("/back.js", 200, JS, "throw new Error('back at home');")]);
    let back = format!("Location: {}/back.js\r\n", home.origin);
    let other = Server::new(&[
        ("/lib.js", 200, JS, "self.lib = 'loaded';"),
        ("/throws.js", 200, JS, "throw new Error('private detail');"),
        ("/syntax.js", 200, JS, "private detail"),
        ("/page.js", 200, HTML, "self.leak = 1;"),
        ("/data.js", 200, "Content-Type: application/json\r\n", "{\"private\": 1}"),
        ("/plain.js", 200, "Content-Type: text/plain\r\n", "self.leak = 1;"),
        ("/untyped.js", 200, "", "self.leak = 1;"),
        ("/nosniff.js", 200, "Content-Type: text/plain\r\nX-Content-Type-Options: nosniff\r\n", "self.leak = 1;"),
        ("/error.js", 500, JS, "self.leak = 1;"),
        ("/away.js", 302, &back, ""),
    ]);
    let mut worker = String::from(TRY);
    for name in ["lib", "throws", "syntax", "page", "data", "plain", "untyped", "nosniff", "error", "missing", "away"] {
        worker.push_str(&format!("say('{name}', '{}/{name}.js');\n", other.origin));
    }
    // The same worker still learns what its own origin's scripts throw.
    worker.push_str("say('own', '/own.js');\npostMessage(self.lib + ' ' + typeof self.leak); postMessage('done');");
    let site = Server::new(&[
        ("/", 200, "Content-Type: text/html\r\nSet-Cookie: site=1\r\n", "<!doctype html>"),
        ("/worker.js", 200, JS, &worker),
        ("/own.js", 200, JS, "throw new Error('own detail');"),
    ]);
    let said = worker_says(&site, "true");
    let expected = "lib ran\nthrows NetworkError\nsyntax NetworkError\npage NetworkError\ndata NetworkError\nplain NetworkError\n\
        untyped NetworkError\nnosniff NetworkError\nerror NetworkError\nmissing NetworkError\naway NetworkError\nown Error own detail\n\
        loaded undefined\ndone";
    assert_eq!(said.replace("\\n", "\n"), expected);
    let requests = other.requests.lock().unwrap();
    let (_, headers) = requests.iter().find(|(path, _)| path == "/lib.js").unwrap();
    assert!(headers.contains("sec-fetch-mode: no-cors\n") && headers.contains("sec-fetch-dest: script\n"), "{headers}");
    assert!(!headers.contains("\norigin:") && !headers.contains("\ncookie:"), "{headers}");
}

#[test]
fn the_policy_of_the_worker_decides_where_scripts_come_from() {
    let other = Server::new(&[("/lib.js", 200, JS, "self.leak = 1;")]);
    let away = format!("Location: {}/lib.js\r\n", other.origin);
    let worker = format!("{TRY}say('own', '/own.js'); say('direct', '{}/lib.js'); say('redirected', '/away.js');\n\
        say('blob', URL.createObjectURL(new Blob(['self.leak = 1;'], {{ type: 'text/javascript' }}))); say('data', 'data:text/javascript,self.leak=1');\n\
        postMessage(typeof self.leak); postMessage('done');", other.origin);
    let site = Server::new(&[
        ("/", 200, HTML, "<!doctype html>"),
        ("/worker.js", 200, "Content-Type: text/javascript\r\nContent-Security-Policy: script-src 'self'\r\n", &worker),
        ("/own.js", 200, JS, ""),
        ("/away.js", 302, &away, ""),
    ]);
    let said = worker_says(&site, "true");
    assert_eq!(said.replace("\\n", "\n"), "own ran\ndirect NetworkError\nredirected NetworkError\nblob NetworkError\ndata NetworkError\nundefined\ndone");
    assert_eq!(other.paths(), Vec::<String>::new(), "a refused script is not even requested");
}

#[test]
fn a_service_worker_can_answer_with_a_script_of_another_origin() {
    let other = Server::new(&[
        ("/lib.js", 200, JS, "self.lib = 'loaded';"),
        ("/other.js", 200, JS, "self.chosen = 1;"),
        ("/throws.js", 200, JS, "throw new Error('private detail');"),
    ]);
    let service_worker = format!("onactivate = e => e.waitUntil(clients.claim());\n\
        onfetch = e => {{\n\
          const path = new URL(e.request.url).pathname;\n\
          if (path === '/lib.js') e.respondWith(fetch(e.request));\n\
          else if (path === '/chosen.js') e.respondWith(fetch('{0}/other.js', {{ mode: 'no-cors' }}).then(r => r.clone()));\n\
          else if (path === '/made.js') e.respondWith(new Response('self.made = e => 1;', {{ headers: {{ 'content-type': 'text/javascript' }} }}));\n\
        }};", other.origin);
    let worker = format!("{TRY}say('passed on', '{0}/lib.js'); say('left alone', '{0}/throws.js'); say('chosen', '/chosen.js'); say('made', '/made.js');\n\
        postMessage(self.lib + ' ' + self.chosen + ' ' + typeof self.made); postMessage('done');", other.origin);
    let page = "<!doctype html><script>var controlled = false; navigator.serviceWorker.register('/sw.js');\
        navigator.serviceWorker.ready.then(r => controlled = navigator.serviceWorker.controller === r.active);</script>";
    let site = Server::new(&[
        ("/", 200, HTML, page),
        ("/sw.js", 200, JS, &service_worker),
        ("/worker.js", 200, JS, &worker),
        ("/chosen.js", 200, JS, "self.wrong = 1;"),
    ]);
    let said = worker_says(&site, "controlled === true");
    assert_eq!(said.replace("\\n", "\n"), "passed on ran\nleft alone NetworkError\nchosen ran\nmade ran\nloaded 1 function\ndone");
    assert!(!site.paths().contains(&"/chosen.js".to_string()), "the service worker's choice counts");
}

/// The worker may replace any method: none is handed the text of a script.
#[test]
fn the_text_of_a_script_does_not_reach_the_worker() {
    let other = Server::new(&[("/lib.js", 200, JS, "self.lib = 'private text';"), ("/throws.js", 200, JS, "throw new Error('private text');")]);
    let worker = format!("const seen = []; const note = v => {{ try {{ seen.push(typeof v === 'object' ? JSON.stringify(v) : String(v)); }} catch (e) {{}} }};\n\
        const post = postMessage.bind(self), push = Array.prototype.push, stringify = JSON.stringify, ids = [Array.prototype, String.prototype, Map.prototype, Set.prototype, WeakMap.prototype, Function.prototype, Object, Reflect, URL.prototype];\n\
        const call = Reflect.apply, define = Object.defineProperty, names = Object.getOwnPropertyNames, describe = Object.getOwnPropertyDescriptor;\n\
        let watching = false;\n\
        for (const o of ids) for (const k of names(o)) {{ const d = describe(o, k); if (typeof d.value !== 'function' || k === 'constructor' || o === Function.prototype && k !== 'call' && k !== 'apply') continue;\n\
          const real = d.value; d.value = function () {{ const r = call(real, this, arguments); if (watching) {{ watching = false; note(this); for (let i = 0; i < arguments.length; i++) note(arguments[i]); note(r); watching = true; }} return r; }}; define(o, k, d); }}\n\
        define(Array, Symbol.species, {{ get() {{ return function () {{ return new Proxy([], {{ defineProperty(t, k, d) {{ note(d.value); return Reflect.defineProperty(t, k, d); }} }}); }}; }} }});\n\
        for (const k of ['0', '1', 'source', 'text', 'body']) define(Object.prototype, k, {{ configurable: true, set(v) {{ note(v); }} }});\n\
        watching = true; importScripts('{0}/lib.js'); try {{ importScripts('{0}/throws.js'); }} catch (e) {{ note(e.stack); note(e.message); }} watching = false;\n\
        for (const k of ['0', '1', 'source', 'text', 'body']) delete Object.prototype[k];\n\
        post(self.lib === 'private text' ? 'ran' : 'did not run'); post(seen.join().includes('private') ? 'seen: ' + seen.join() : 'unseen'); post('done');", other.origin);
    let site = Server::new(&[("/", 200, HTML, "<!doctype html>"), ("/worker.js", 200, JS, &worker)]);
    assert_eq!(worker_says(&site, "true").replace("\\n", "\n"), "ran\nunseen\ndone");
}

/// What an imported script of another origin throws later is as muted as
/// what it throws at once, for the worker and for the page that owns it.
#[test]
fn an_imported_script_stays_muted_after_the_import() {
    let late = "setTimeout(() => { throw new Error('private'); }); setTimeout(() => { throw 'private'; }); setTimeout(() => { undefined.private; });\
        Promise.reject(new Error('private')); (async () => { throw 'private'; })(); self.later = () => setTimeout(() => { throw new Error('private'); });";
    let other = Server::new(&[("/late.js", 200, JS, late)]);
    for canceled in [true, false] {
        let worker = format!("self.onerror = (m, f, l, c, e) => {{ postMessage('error ' + [m, f, l, c, e]); return {canceled}; }}; self.onunhandledrejection = e => postMessage('rejection ' + e.reason);\n\
            importScripts('{}/late.js'); later(); setTimeout(() => {{ throw new Error('own'); }}); setTimeout(() => postMessage('done'), 300);", other.origin);
        let page = "<!doctype html><script>var atPage = []; addEventListener('error', e => atPage.push(e.message)); const start = Worker; \
            Worker = function (u) { const w = new start(u); w.addEventListener('error', e => atPage.push(e.message + '|' + e.filename)); return w; };</script>";
        let site = Server::new(&[("/", 200, HTML, page), ("/worker.js", 200, JS, &worker)]);
        let mut engine = Engine::new_bundled_fonts_only();
        engine.scripting = true;
        engine.loader.load_scripts = true;
        let mut page = engine.load(&format!("{}/", site.origin), Viewport { width: 320.0, height: 240.0 }).unwrap();
        engine.eval_in_page(&mut page, "var said = []; new Worker('/worker.js').onmessage = e => said.push(e.data); 0");
        wait(&engine, &mut page, "said.includes('done')");
        let all = engine.eval_in_page(&mut page, "[...said, '--', ...atPage].join(' ; ')");
        assert!(!all.contains("private"), "{all}");
        assert_eq!(engine.eval_in_page(&mut page, "said.filter(s => s === 'error Script error.,,0,0,').length"), "4", "{all}");
        assert_eq!(engine.eval_in_page(&mut page, "said.filter(s => s.startsWith('error') && s.includes('own')).length + ' ' + said.filter(s => s.startsWith('rejection')).length"), "'1 0'", "{all}");
        let at_page = engine.eval_in_page(&mut page, "atPage.filter(s => s.startsWith('Script error.')).length + ' ' + atPage.some(s => s.includes('own'))");
        assert_eq!(at_page, if canceled { "'0 false'" } else { "'4 true'" }, "{all}");
    }
}
