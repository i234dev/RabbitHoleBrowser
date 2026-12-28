//! The page's thread does not wait for the modules a script imports: they are
//! requested in parallel, timers and events run meanwhile, and the script runs
//! when its graph is here. Over loopback HTTP, with the answers held until the
//! test releases them.

use rabbithole_engine::net::{Fetcher, Initiator, Request, Url};
use rabbithole_engine::{Engine, Loaded, Loader, Page, Viewport};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const VIEW: Viewport = Viewport { width: 400.0, height: 300.0 };
const SLICE: Option<Duration> = Some(Duration::from_millis(50));

/// Whether `/held*` is answered, the paths asked for so far.
type Gate = Arc<(Mutex<(bool, Vec<String>)>, Condvar)>;

fn module(path: &str) -> Option<&'static str> {
    Some(match path {
        "/entry.js" => "import './first.js'; import './held-second.js'; import data from './held-data.json' with { type: 'json' }; ran.push('entry', data.n);",
        "/first.js" => "import './leaf.js'; ran.push('first');",
        "/leaf.js" => "ran.push('leaf');",
        "/held-second.js" => "import './leaf.js'; ran.push('second');",
        "/held-data.json" => "{\"n\": 7}",
        "/moved.js" => "import './held-second.js'; ran.push('moved');",
        "/lazy.js" => "import './held-second.js'; ran.push('lazy'); export const answer = 42;",
        "/broken.js" => "import './held-missing.js'; ran.push('broken');",
        "/other.js" => "ran.push('other');",
        "/held-entry.js" => "ran.push('entry');",
        "/throws.js" => "import('./broken.js').catch(() => {}); throw new Error('thrown');",
        "/lib/in.js" => "ran.push('in');",
        "/unparsed.js" => "import './not-code.js';",
        "/not-code.js" => "import {",
        _ => return None,
    })
}

fn serve(html: &str) -> (Url, Gate) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = Url::parse_absolute(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    let gate = Gate::default();
    let (shared, html) = (gate.clone(), html.to_owned());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let (gate, html) = (shared.clone(), html.clone());
            std::thread::spawn(move || {
                let (mut head, mut buf) = (Vec::new(), [0u8; 1024]);
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    let Ok(n @ 1..) = stream.read(&mut buf) else { return };
                    head.extend_from_slice(&buf[..n]);
                }
                let path = String::from_utf8_lossy(&head).split(' ').nth(1).unwrap_or("").to_owned();
                let mut state = gate.0.lock().unwrap();
                state.1.push(path.clone());
                if path.starts_with("/held") {
                    state = gate.1.wait_timeout_while(state, Duration::from_secs(10), |s| !s.0).unwrap().0;
                }
                drop(state);
                let (status, mime, body) = match path.as_str() {
                    "/" => ("200 OK", "text/html;charset=utf-8", html.as_str()),
                    "/held.css" => ("200 OK", "text/css", "p { color: red }"),
                    "/redirect.js" => ("302 Found\r\nLocation: /moved.js", "text/plain", ""),
                    _ => match module(&path) {
                        Some(source) => ("200 OK", if path.ends_with(".json") { "application/json" } else { "text/javascript" }, source),
                        None => ("404 Not Found", "text/plain", ""),
                    },
                };
                let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            });
        }
    });
    (url, gate)
}

struct Shown {
    engine: Engine,
    page: Page,
    gate: Gate,
    /// The load-time scripts have run.
    done: bool,
}

const LIMIT: Duration = Duration::from_secs(8);

impl Shown {
    fn new(html: &str) -> Shown {
        let (url, gate) = serve(html);
        let mut loader = Loader::new();
        loader.fetcher = Fetcher::isolated();
        let mut engine = Engine::new_bundled_fonts_only();
        engine.loader = loader.clone();
        let Ok(Loaded::Page(loaded)) = loader.load_request(&Request::get(url).from_client(Initiator::Browser), VIEW) else { panic!("no page") };
        let mut page = engine.build_page_unscripted(loaded, VIEW);
        engine.start_page_load_scripts(&mut page);
        Shown { engine, page, gate, done: false }
    }

    /// One turn of an embedder's loop. (The server holds an answer for 10 s:
    /// a turn that waited for one takes longer than any here.)
    fn turn(&mut self) {
        let start = Instant::now();
        if !self.done && !self.page.waits_for_script() {
            self.done = self.engine.continue_page_load(&mut self.page, SLICE);
        }
        self.engine.tick(&mut self.page);
        assert!(start.elapsed() < Duration::from_secs(5), "the thread waited for a module");
        std::thread::sleep(Duration::from_millis(2));
    }

    fn until(&mut self, what: &str, done: impl Fn(&mut Shown) -> bool) {
        let start = Instant::now();
        while !done(self) {
            assert!(start.elapsed() < LIMIT, "{what}: {} {:?}", self.eval("ran.join() + ' ' + document.readyState"), self.gate.0.lock().unwrap());
            self.turn();
        }
    }

    fn asked(&self, path: &str) -> usize {
        self.gate.0.lock().unwrap().1.iter().filter(|p| *p == path).count()
    }

    fn release(&self) {
        self.gate.0.lock().unwrap().0 = true;
        self.gate.1.notify_all();
    }

    fn eval(&mut self, js: &str) -> String {
        self.engine.eval_in_page(&mut self.page, js)
    }

    fn is(&mut self, js: &str) -> bool {
        self.eval(js) == "true"
    }
}

const START: &str = "<script>window.ran = []; window.ticks = 0; setInterval(() => ticks++, 1); onload = () => ran.push('load');</script>";

#[test]
fn a_module_script_waits_for_its_graph_without_holding_the_page() {
    let mut shown = Shown::new(&format!("{START}<script type=module src=entry.js></script><script type=module>import './other.js'; ran.push('inline');</script><p>text</p>"));
    // All of both graphs is asked for, though the first needs what is held.
    shown.until("requests", |s| ["/held-second.js", "/held-data.json", "/leaf.js", "/other.js"].iter().all(|p| s.asked(p) == 1));
    let ticks: u32 = shown.eval("ticks").parse().unwrap();
    shown.until("timers", |s| s.eval("ticks").parse::<u32>().unwrap() > ticks + 3);
    assert!(shown.page.waits_for_script());
    assert!(shown.is("ran.length == 0 && document.readyState != 'complete'"));
    shown.release();
    shown.until("load", |s| s.is("ran.includes('load')"));
    assert_eq!(shown.eval("ran.join()"), "'leaf,first,second,entry,7,other,inline,load'");
    for path in ["/entry.js", "/first.js", "/leaf.js", "/held-second.js", "/held-data.json", "/other.js"] {
        assert_eq!(shown.asked(path), 1, "{path}");
    }
}

#[test]
fn an_async_module_waits_alone() {
    let mut shown = Shown::new(&format!("{START}<script type=module async src=entry.js></script><script type=module async src=other.js></script>"));
    shown.until("the other script", |s| s.asked("/held-second.js") == 1 && s.is("ran.includes('other')"));
    assert_eq!(shown.eval("ran.join()"), "'other'");
    shown.release();
    shown.until("load", |s| s.is("ran.includes('load')"));
    assert_eq!(shown.eval("ran.join()"), "'other,leaf,first,second,entry,7,load'");
}

/// What is asked for ahead goes through the import map by the same rules as
/// what the loader takes: nothing that is refused is requested.
#[test]
fn an_import_map_holds_for_what_is_asked_for_ahead() {
    let map = r#"{"imports":{"lib/":"/lib/","lib/none/":null,"data:text/":"/lib/"}}"#;
    let mut shown = Shown::new(&format!("<script type=importmap>{map}</script>{START}<script>window.thrown = []; window.addEventListener('error', e => {{ if (e.error) thrown.push(e.error.name); }});</script>
        <script type=module>import 'lib/in.js'; ran.push('mapped');</script>
        <script type=module>import 'lib/../other.js'; ran.push('out');</script>
        <script type=module>import 'lib/none/x.js'; ran.push('none');</script>
        <script type=module>
            for (const s of ['lib/../first.js', 'lib/none/y.js']) import(s).catch(e => ran.push(e.name));
            import('data:text/javascript,0').catch(() => {{}});
        </script>"));
    shown.until("load", |s| s.is("ran.includes('load') && ran.filter(r => r == 'TypeError').length == 2"));
    assert_eq!(shown.eval("ran.filter(r => r != 'load' && r != 'TypeError').join()"), "'in,mapped'");
    assert_eq!(shown.eval("thrown.join()"), "'TypeError,TypeError'");
    let asked: Vec<String> = shown.gate.0.lock().unwrap().1.iter().filter(|p| p.ends_with(".js") || p.starts_with("/lib")).cloned().collect();
    assert_eq!(asked, ["/lib/in.js"]);
}

#[test]
fn a_dynamic_import_waits_without_holding_the_page() {
    let mut shown = Shown::new(&format!("{START}<script>
        import('./lazy.js').then(m => ran.push(m.answer));
        import('./redirect.js').then(() => ran.push('redirected'));
        import('./broken.js').catch(e => ran.push(e.name));
        import('./other.js');</script>"));
    // `load` does not wait for them, and a redirected module's imports are
    // asked for as well.
    shown.until("requests", |s| s.asked("/held-second.js") == 1 && s.asked("/held-missing.js") == 1 && s.asked("/moved.js") == 1 && s.is("ran.includes('load') && ran.includes('other')"));
    let ticks: u32 = shown.eval("ticks").parse().unwrap();
    shown.until("timers", |s| s.eval("ticks").parse::<u32>().unwrap() > ticks + 3);
    assert_eq!(shown.eval("ran.filter(r => r != 'load' && r != 'other').join()"), "''");
    shown.release();
    shown.until("the imports", |s| s.is("ran.includes(42) && ran.includes('redirected') && ran.includes('TypeError')"));
    assert!(shown.is("!ran.includes('broken') && ran.filter(r => r == 'second').length == 1"));
    assert_eq!(shown.asked("/held-second.js"), 1);
}

#[test]
fn an_inserted_module_waits_without_holding_the_page() {
    let mut shown = Shown::new(&format!("{START}<script>
        const add = (set) => {{ const s = document.createElement('script'); s.type = 'module'; s.onload = () => ran.push('loaded'); s.onerror = () => ran.push('failed'); set(s); document.head.append(s); }};
        add(s => s.textContent = \"import './held-second.js'; ran.push('inline')\");
        add(s => s.src = 'lazy.js');
        add(s => s.src = 'broken.js');
        ran.push('added');</script>"));
    shown.until("requests", |s| s.asked("/held-second.js") == 1 && s.asked("/held-missing.js") == 1);
    let ticks: u32 = shown.eval("ticks").parse().unwrap();
    shown.until("timers", |s| s.eval("ticks").parse::<u32>().unwrap() > ticks + 3);
    assert_eq!(shown.eval("ran.join()"), "'added'");
    shown.release();
    shown.until("load", |s| s.is("ran.includes('load') && ran.includes('failed')"));
    assert!(shown.is("ran.includes('inline') && ran.includes('lazy') && !ran.includes('broken')"));
    // Only what has a `src` gets `load`.
    assert!(shown.is("ran.filter(r => r == 'loaded').length == 1 && ran.filter(r => r == 'failed').length == 1"));
}

/// A deferred script is the one its element named when it was parsed, once.
#[test]
fn a_deferred_script_does_not_start_again_when_its_element_changes() {
    for kind in ["defer", "type=module"] {
        for change in ["d.src = 'leaf.js'", "document.body.append(d)", "d.remove(); d.src = 'leaf.js'; document.body.append(d)", "document.body.append(d.cloneNode())"] {
            let mut shown = Shown::new(&format!("{START}<body><script id=d {kind} src=other.js></script><script>{{ const d = document.getElementById('d'); {change}; }}</script>"));
            shown.until("load", |s| s.is("ran.includes('load')"));
            assert_eq!(shown.eval("ran.join()"), "'other,load'", "{kind}: {change}");
            assert_eq!((shown.asked("/other.js"), shown.asked("/leaf.js")), (1, 0), "{kind}: {change}");
        }
    }
}

/// What a script inserts delays `load` until it ran, whether its own source
/// or something it imports is still to come, a classic script like a module.
#[test]
fn the_load_event_waits_for_inserted_scripts() {
    for (ty, src, held, order) in [
        ("module", "held-entry.js", "/held-entry.js", "'entry,loaded,load'"),
        ("module", "moved.js", "/held-second.js", "'leaf,second,moved,loaded,load'"),
        ("module", "broken.js", "/held-missing.js", "'failed,load'"),
        ("", "held-entry.js", "/held-entry.js", "'entry,loaded,load'"),
    ] {
        let mut shown = Shown::new(&format!("{START}<script>{{ const s = document.createElement('script'); s.type = '{ty}'; s.src = '{src}';
            s.onload = () => ran.push('loaded'); s.onerror = () => ran.push('failed'); document.head.append(s); }}</script>"));
        shown.until("the request", |s| s.done && s.asked(held) == 1);
        let ticks: u32 = shown.eval("ticks").parse().unwrap();
        shown.until("timers", |s| s.eval("ticks").parse::<u32>().unwrap() > ticks + 3);
        assert_eq!(shown.eval("ran.join() + document.readyState"), "'interactive'", "{ty} {src}");
        shown.release();
        shown.until("load", |s| s.is("ran.includes('load')"));
        assert_eq!(shown.eval("ran.join()"), order, "{ty} {src}");
    }
}

/// Styles added while `load` waits for such a script do not hold the thread,
/// and `load` waits for them as well.
#[test]
fn a_style_added_while_an_inserted_script_is_awaited_holds_nothing() {
    let mut shown = Shown::new(&format!("{START}<p>text</p><script>{{ const s = document.createElement('script'); s.src = 'held-entry.js'; document.head.append(s); }}</script>"));
    shown.until("the script's request", |s| s.done && s.asked("/held-entry.js") == 1);
    let start = Instant::now();
    shown.eval("{ const l = document.createElement('link'); l.rel = 'stylesheet'; l.href = 'held.css'; l.onload = () => ran.push('style'); document.head.append(l); }");
    shown.until("the style's request", |s| s.asked("/held.css") == 1);
    shown.turn();
    assert!(start.elapsed() < Duration::from_secs(5), "the thread waited for a style");
    assert!(shown.is("!ran.includes('load')"));
    shown.release();
    shown.until("load", |s| s.is("ran.includes('load')"));
    assert!(shown.is("ran.at(-1) == 'load' && ran.includes('style') && ran.includes('entry')"));
}

/// A module that could not be fetched, one it imports included, fires `error`
/// at its element, with a `src` or without. One that is all here but does not
/// compile or throws fires `load`, and the window has the exception.
#[test]
fn a_module_element_tells_a_failed_import_from_an_exception() {
    let heard = |name: &str| format!("onload=\"ran.push('{name} load')\" onerror=\"ran.push('{name} error')\"");
    let mut shown = Shown::new(&format!("<meta http-equiv=Content-Security-Policy content=\"script-src 'self' 'unsafe-inline'\">{START}
        <script>window.thrown = []; window.addEventListener('error', e => {{ if (e.error) thrown.push(e.error.name); }});</script>
        <script type=module src=broken.js {}></script><script type=module {}>import './held-missing.js';</script>
        <script type=module {}>import 'http://refused.localhost:1/x.js';</script>
        <script type=module src=throws.js {}></script><script type=module src=unparsed.js {}></script>
        <script type=module src=other.js {}></script><script type=module {}>ran.push('ran');</script>",
        heard("external"), heard("inline"), heard("refused"), heard("throws"), heard("unparsed"), heard("other"), heard("fine")));
    shown.release();
    shown.until("load", |s| s.is("ran.includes('load')"));
    assert_eq!(shown.eval("ran.join()"), "'external error,inline error,refused error,throws load,unparsed load,other,other load,ran,load'");
    assert_eq!(shown.eval("thrown.join()"), "'Error,SyntaxError'");
}
