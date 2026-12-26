//! The window's `load` event after a long tick is a turn of its own, so that
//! the embedder can paint and handle input first. Its place among the
//! page's own tasks and microtasks does not change.

use rabbithole_engine::{Engine, Page, Viewport};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const PNG: &[u8] = include_bytes!("fixtures/images/red_20x10.png");

/// The engine's: a tick this long makes `load` wait for the next one.
const LOAD_TURN: Duration = Duration::from_millis(50);

/// Serves `html` at `/` and, once told so, a picture anywhere else.
fn serve(html: String) -> (String, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let open = Arc::new(AtomicBool::new(false));
    let gate = open.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (html, gate) = (html.clone(), gate.clone());
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                reader.read_line(&mut first).ok();
                let mut line = String::new();
                while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
                    line.clear();
                }
                let page = first.starts_with("GET / ");
                while !page && !gate.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                let (ty, body) = if page { ("text/html", html.as_bytes()) } else { ("image/png", PNG) };
                let mut stream = stream;
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {ty}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).ok();
                stream.write_all(body).ok();
            });
        }
    });
    (origin, open)
}

fn eval(engine: &Engine, page: &mut Page, js: &str) -> String {
    engine.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

/// Loads a page whose only picture, inserted by a script, is still missing, runs `prepare` in it,
/// lets the picture come and ticks until `load`. Returns what the log held
/// after each tick that changed it, and how long the longest tick took.
fn turns(prepare: &str) -> (Vec<String>, Duration) {
    let (origin, open) = serve(
        "<!doctype html><body><script>const i = new Image(); i.id = 'i'; i.src = '/i.png'; document.body.append(i); window.log = []; onload = () => { log.push('load'); Promise.resolve().then(() => log.push('load job')); };
         i.onload = () => log.push('img'); i.onerror = () => log.push('no img');
         window.busy = (ms) => { const t = performance.now(); while (performance.now() - t < ms); };</script></body>"
            .into(),
    );
    let mut engine = Engine::new_bundled_fonts_only();
    engine.loader.load_fonts = false;
    engine.loader.prefetch_images = false;
    let viewport = Viewport { width: 800.0, height: 600.0 };
    let loaded = engine.loader.load(&format!("{origin}/"), viewport).expect("page loads");
    let mut page = engine.build_page(loaded, viewport);
    let mut seen = vec![eval(&engine, &mut page, "log.join()")];
    assert_eq!(seen[0], "", "the picture delays load");
    eval(&engine, &mut page, prepare);
    open.store(true, Ordering::SeqCst);
    let mut longest = Duration::ZERO;
    let deadline = Instant::now() + Duration::from_secs(30);
    while !seen.last().unwrap().contains("load job") {
        assert!(Instant::now() < deadline, "no load event: {seen:?}");
        let started = Instant::now();
        let _ = engine.tick(&mut page);
        longest = longest.max(started.elapsed());
        let log = eval(&engine, &mut page, "log.join()");
        if &log != seen.last().unwrap() {
            let done = log.contains("load");
            seen.push(log);
            // Held back, it is due at once.
            if !done && seen.last().unwrap().contains("img") && page.next_script_due() == Some(0.0) {
                seen.push("due".into());
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    (seen, longest)
}

#[test]
fn load_waits_for_the_next_tick_after_a_long_one() {
    // The picture's own handler is what makes the tick long.
    let (seen, _) = turns("document.getElementById('i').addEventListener('load', () => { busy(80); log.push('long'); Promise.resolve().then(() => log.push('job')); setTimeout(() => log.push('timer'), 0); }); 0");
    let at = seen.iter().position(|s| s.contains("long")).unwrap_or_else(|| panic!("{seen:?}"));
    assert!(seen[at].starts_with("img,long,job"), "microtasks belong to their task: {seen:?}");
    assert!(!seen[at].contains("load"), "a turn of its own: {seen:?}");
    assert_eq!(seen[at + 1], "due", "{seen:?}");
    let next = &seen[at + 2];
    assert!(next.ends_with("load,load job"), "first in the next tick, with its microtasks: {seen:?}");
}

#[test]
fn load_comes_with_a_short_tick() {
    // (A machine that stalls within a tick makes it a long one: once more.)
    let mut last = (Vec::new(), Duration::ZERO);
    for _ in 0..5 {
        last = turns("0");
        let (seen, tick) = &last;
        assert_eq!(seen.last().unwrap(), "img,load,load job");
        if seen.len() > 2 && *tick >= LOAD_TURN {
            continue;
        }
        assert_eq!(seen.len(), 2, "no turn between the picture and load: {seen:?} the longest tick took {tick:?}");
        return;
    }
    panic!("no short tick in five runs: {last:?}");
}
