//! In the app (`Loader::defer_scripts`) the network holds the page only for
//! what its first paint needs: not for a sheet that is not in use, nor for one
//! a script adds before `load`. Those delay `load`, as in other engines. Over
//! loopback HTTP, with the answers held until the test releases them.

use rabbithole_engine::net::{Fetcher, Initiator, Request, Url};
use rabbithole_engine::{Engine, Loaded, Loader, Page, Viewport};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const VIEW: Viewport = Viewport { width: 400.0, height: 300.0 };

/// Whether `/held*` is answered, the paths asked for so far.
type Gate = Arc<(Mutex<(bool, Vec<String>)>, Condvar)>;

fn serve(headers: &'static str, html: &'static str) -> (Url, Gate) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = Url::parse_absolute(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    let gate = Gate::default();
    let shared = gate.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let gate = shared.clone();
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
                let (mime, body) = if path == "/" { ("text/html", html) } else { ("text/css", "p { width: 123px }") };
                let extra = if path == "/" { headers } else { "" };
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            });
        }
    });
    (url, gate)
}

/// Load, paint and run the scripts, all before the held answer is given.
fn show(url: &Url, gate: &Gate) -> (Engine, Page) {
    let mut loader = Loader::new();
    loader.fetcher = Fetcher::isolated();
    loader.defer_scripts = true;
    let mut engine = Engine::new_bundled_fonts_only();
    engine.loader = loader.clone();
    let start = Instant::now();
    let Ok(Loaded::Page(loaded)) = loader.load_request(&Request::get(url.clone()).from_client(Initiator::Browser), VIEW) else { panic!("no page") };
    let mut page = engine.build_page_unscripted(loaded, VIEW);
    engine.finish_page_load(&mut page);
    // (The server gives up holding after 10 s.)
    assert!(start.elapsed() < Duration::from_secs(8), "waited for the held sheet");
    assert!(!gate.0.lock().unwrap().0);
    (engine, page)
}

fn tick(engine: &Engine, page: &mut Page, what: &str, done: impl Fn(&Engine, &mut Page) -> bool) {
    let start = Instant::now();
    while !done(engine, page) {
        assert!(start.elapsed() < Duration::from_secs(20), "{what}");
        engine.tick(page);
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn loaded(engine: &Engine, page: &mut Page) -> bool {
    engine.eval_in_page(page, "document.readyState") == "'complete'"
}

fn width(engine: &Engine, page: &mut Page) -> String {
    engine.eval_in_page(page, "getComputedStyle(document.querySelector('p')).width")
}

#[test]
fn a_sheet_not_in_use_holds_load_but_not_the_first_paint() {
    // The policy of the second makes the sheets be collected once more.
    for headers in ["", "Content-Security-Policy: style-src 'self'\r\n"] {
        let (url, gate) = serve(headers, "<!doctype html><link rel=stylesheet media=print href=held.css><link rel=stylesheet href=now.css><p>x</p>");
        let (engine, mut page) = show(&url, &gate);
        assert_eq!(width(&engine, &mut page), "'123px'", "the sheet in use");
        for _ in 0..20 {
            engine.tick(&mut page);
        }
        assert!(!loaded(&engine, &mut page), "load came before the sheet");
        gate.0.lock().unwrap().0 = true;
        gate.1.notify_all();
        tick(&engine, &mut page, "no load event", loaded);
        let mut asked = gate.0.lock().unwrap().1.clone();
        // (The page's icon is asked for with the images.)
        asked.retain(|path| path != "/favicon.ico");
        asked.sort();
        assert_eq!(asked, ["/", "/held.css", "/now.css"], "{headers}");
    }
}

#[test]
fn a_sheet_a_script_adds_does_not_hold_the_pages_thread() {
    let (url, gate) = serve("", "<!doctype html><p>x</p><script>
        window.seen = [];
        const link = document.createElement('link');
        link.rel = 'stylesheet'; link.href = 'held.css';
        link.onload = () => seen.push('sheet ' + getComputedStyle(document.querySelector('p')).width);
        addEventListener('load', () => seen.push('load'));
        document.head.append(link);
        seen.push(document.querySelector('p').offsetWidth !== 123);
    </script>");
    let (engine, mut page) = show(&url, &gate);
    assert!(!loaded(&engine, &mut page));
    gate.0.lock().unwrap().0 = true;
    gate.1.notify_all();
    tick(&engine, &mut page, "no load event", loaded);
    tick(&engine, &mut page, "no event of the sheet", |engine, page| engine.eval_in_page(page, "seen.length") == "3");
    assert_eq!(engine.eval_in_page(&mut page, "seen.join()"), "'true,sheet 123px,load'");
}
