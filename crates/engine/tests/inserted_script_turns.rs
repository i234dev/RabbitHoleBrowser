//! Scripts a page inserts run as they arrive, each a task of its own. Those
//! that arrived together do not run in one long tick: input and painting get
//! a turn in between.

use rabbithole_engine::{Engine, Page, Viewport};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

/// Serves `html` at `/` and at `/<name>-<ms>.js` a script that keeps the thread busy for `ms` and logs `name`
/// (`late`: after 650 ms).
fn serve(html: String) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let html = html.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                reader.read_line(&mut first).ok();
                let mut line = String::new();
                while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
                    line.clear();
                }
                let path = first.split(' ').nth(1).unwrap_or("/").trim_start_matches('/');
                if path.starts_with("late") {
                    std::thread::sleep(Duration::from_millis(650));
                }
                let (ty, body) = match path.strip_suffix(".js").and_then(|p| p.split_once('-')) {
                    Some((name, ms)) => ("text/javascript", format!("busy({ms}); log.push('{name}'); window.extra?.('{name}'); Promise.resolve().then(() => log.push('{name} job'));")),
                    None => ("text/html", html),
                };
                let mut stream = stream;
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {ty}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).ok();
            });
        }
    });
    origin
}

fn eval(engine: &Engine, page: &mut Page, js: &str) -> String {
    engine.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

/// The log after each tick that changed it, once every script of `insert` (names and ms) is there before the first of them runs.
fn turns(ordered: bool, insert: &[(&str, u32)]) -> Vec<String> {
    turns_with(ordered, insert, "")
}

/// [`turns`] on a page that runs `setup` first.
fn turns_with(ordered: bool, insert: &[(&str, u32)], setup: &str) -> Vec<String> {
    let origin = serve(
        "<!doctype html><body><script>window.log = []; window.busy = (ms) => { const t = performance.now(); while (performance.now() - t < ms); };
         window.add = (ordered, names) => { for (const n of names) { const s = document.createElement('script'); s.async = !ordered; s.src = '/' + n + '.js';
           s.onload = () => log.push(n.split('-')[0] + ' load'); document.body.append(s); } };</script></body>"
            .into(),
    );
    let mut engine = Engine::new_bundled_fonts_only();
    engine.loader.load_fonts = false;
    let viewport = Viewport { width: 800.0, height: 600.0 };
    let loaded = engine.loader.load(&format!("{origin}/"), viewport).expect("page loads");
    let mut page = engine.build_page(loaded, viewport);
    let names: Vec<String> = insert.iter().map(|(n, ms)| format!("'{n}-{ms}'")).collect();
    eval(&engine, &mut page, &format!("{setup}; 0"));
    eval(&engine, &mut page, &format!("add({ordered}, [{}]); 0", names.join(",")));
    // (All of them have arrived when the first tick looks.)
    std::thread::sleep(Duration::from_millis(500));
    let mut seen = vec![String::new()];
    let deadline = Instant::now() + Duration::from_secs(30);
    while insert.iter().any(|(n, _)| !seen.last().unwrap().contains(&format!("{n} load"))) {
        assert!(Instant::now() < deadline, "not every script ran: {seen:?}");
        let _ = engine.tick(&mut page);
        let log = eval(&engine, &mut page, "log.join()");
        if &log != seen.last().unwrap() {
            seen.push(log);
        }
        let now = engine.start.elapsed().as_secs_f64() * 1000.0;
        let left = insert.iter().any(|(n, _)| !seen.last().unwrap().contains(n));
        if left && seen.len() > 1 {
            assert!(page.next_script_due().is_some_and(|due| due <= now), "the next script is due at once: {seen:?}");
        } else if !left {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    seen.split_off(1)
}

#[test]
fn long_scripts_that_arrived_together_run_in_a_turn_each() {
    for ordered in [true, false] {
        let seen = turns(ordered, &[("a", 130), ("b", 130), ("c", 130)]);
        // The first tick ran one script with its microtasks, and no other.
        assert_eq!(["a job", "b job", "c job"].iter().filter(|n| seen[0].contains(**n)).count(), 1, "ordered {ordered}: {seen:?}");
        assert!(seen.len() >= 3, "ordered {ordered}: {seen:?}");
        if ordered {
            let last = seen.last().unwrap();
            let at = |n: &str| last.find(n).unwrap_or_else(|| panic!("{n}: {seen:?}"));
            assert!(at("a job") < at(",b,") && at("b job") < at(",c,"), "in order: {seen:?}");
        }
    }
}

#[test]
fn short_scripts_that_arrived_together_share_a_turn() {
    // (A machine that stalls takes more turns: once more.)
    let mut last = Vec::new();
    for _ in 0..5 {
        last = turns(true, &[("a", 1), ("b", 1), ("c", 1)]);
        if last[0].contains("c job") {
            return;
        }
    }
    panic!("three short scripts never ran in one tick: {last:?}");
}

/// A script that arrives while others wait for their turn does not overtake them, although its element was inserted before theirs.
#[test]
fn scripts_run_in_the_order_they_arrive_across_turns() {
    // (`late` arrives while `a` runs, from 500 ms on.)
    let seen = turns(false, &[("a", 400), ("late", 1), ("b", 130), ("c", 130)]);
    let last = seen.last().unwrap();
    let at = |n: &str| last.find(n).unwrap_or_else(|| panic!("{n}: {seen:?}"));
    assert!(at("a job") < at("b job") && at("b job") < at("c job") && at("c job") < at("late job"), "{seen:?}");
    // Each has its microtasks and its `load` event before the next one runs.
    assert_eq!(last, "a,a job,a load,b,b job,b load,c,c job,c load,late,late job,late load");
}

/// Between scripts that are ready the page is painted (`requestAnimationFrame`), but timers and messages come after the last of them, as in other browsers.
#[test]
fn timers_and_messages_wait_for_the_scripts_that_are_ready() {
    let setup = "window.extra = n => { setTimeout(() => log.push(n + ' timer'), 0); const c = new MessageChannel(); c.port1.onmessage = () => log.push(n + ' message'); c.port2.postMessage(0);
        requestAnimationFrame(() => log.push(n + ' frame')); }";
    for ordered in [true, false] {
        let seen = turns_with(ordered, &[("a", 130), ("b", 130), ("c", 130)], setup);
        let last = seen.last().unwrap();
        let at = |n: &str| last.find(n).unwrap_or_else(|| panic!("{n}: {seen:?}"));
        assert!(at("a frame") < at(",b,") && at("b frame") < at(",c,"), "ordered {ordered}: {seen:?}");
        for late in ["a timer", "a message", "b timer", "b message"] {
            assert!(!last.contains(late) || at(late) > at("c load"), "ordered {ordered}, {late}: {seen:?}");
        }
        assert!(at("a timer") > at("c load"), "ordered {ordered}: {seen:?}");
    }
}
