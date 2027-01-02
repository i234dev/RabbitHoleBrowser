//! The load-time scripts run as they arrive, in their order: a slow one holds
//! back only what comes after it.

use rabbithole_engine::net::{Fetcher, Url};
use rabbithole_engine::{Engine, Loader, ScriptSource, Viewport};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::time::Duration;

const VIEW: Viewport = Viewport { width: 400.0, height: 300.0 };
const SLICE: Option<Duration> = Some(Duration::from_secs(5));

fn loader() -> Loader {
    let mut loader = Loader::new();
    loader.fetcher = Fetcher::isolated();
    loader.defer_scripts = true;
    loader
}

fn here(script: &ScriptSource, source: &str) -> ScriptSource {
    ScriptSource { source: source.into(), fetched: true, ..script.clone() }
}

#[test]
fn a_script_still_to_come_holds_back_only_those_after_it() {
    let html = "<script src=a.js></script><script src=b.js></script><script>ran.push('inline')</script><script defer src=c.js></script><p>text</p>";
    let url = Url::parse_absolute("http://a.test/").unwrap();
    let loaded = loader().load_html(html, url, VIEW);
    let planned = loaded.scripts.clone();
    assert_eq!(planned.len(), 4);
    let engine = Engine::new_bundled_fonts_only();
    let mut page = engine.build_page_unscripted(loaded, VIEW);
    engine.start_page_load_scripts(&mut page);
    let ran = |page: &mut rabbithole_engine::Page| engine.eval_in_page(page, "(window.ran || []).join() + '|' + document.readyState");
    assert!(page.waits_for_script());
    assert!(!engine.continue_page_load(&mut page, SLICE));

    // The last one is here first: it waits for its turn.
    engine.script_arrived(&mut page, here(&planned[3], "ran.push('c')"));
    assert!(page.waits_for_script() && !engine.continue_page_load(&mut page, SLICE));
    assert_eq!(ran(&mut page), "'|loading'");

    engine.script_arrived(&mut page, here(&planned[0], "window.ran = ['a']"));
    assert!(!page.waits_for_script());
    assert!(!engine.continue_page_load(&mut page, SLICE));
    assert_eq!(ran(&mut page), "'a|loading'");
    assert!(page.waits_for_script());

    // One that fails does not hold the others.
    engine.script_arrived(&mut page, ScriptSource { fetched: true, failed: true, ..planned[1].clone() });
    while !engine.continue_page_load(&mut page, SLICE) {
        assert!(!page.waits_for_script());
    }
    assert_eq!(ran(&mut page), "'a,inline,c|complete'");
}

/// The server holds the first script until the second was given to the page.
#[test]
fn a_fast_script_is_not_held_by_a_slow_one() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = Url::parse_absolute(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    let (release, held) = mpsc::channel::<()>();
    let held = std::sync::Arc::new(std::sync::Mutex::new(held));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let held = held.clone();
            std::thread::spawn(move || {
                let (mut head, mut buf) = (Vec::new(), [0u8; 1024]);
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    let Ok(n @ 1..) = stream.read(&mut buf) else { return };
                    head.extend_from_slice(&buf[..n]);
                }
                if head.starts_with(b"GET /slow.js") {
                    let _ = held.lock().unwrap().recv_timeout(Duration::from_secs(10));
                }
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/javascript\r\nContent-Length: 2\r\nConnection: close\r\n\r\n1;");
            });
        }
    });
    let loader = loader();
    let loaded = loader.load_html("<script src=slow.js></script><script defer src=fast.js></script><script defer src=fast.js></script><script async src=async.js></script>", url.clone(), VIEW);
    let mut order = Vec::new();
    loaded.bind_loader(&loader).fetch_scripts_as_they_come(&url, &loaded.scripts, |script| {
        assert!(script.fetched && !script.failed && script.source == "1;");
        order.push(script.url.unwrap().path);
        if order.len() == 2 {
            release.send(()).unwrap();
        }
    });
    assert_eq!(order, ["/fast.js", "/fast.js", "/slow.js"]);
}

/// A frame is asked for early, but its document runs only once the scripts
/// before its element have: what it tells this page would be lost.
#[test]
fn a_frame_runs_after_the_scripts_before_it() {
    // (An icon of its own: the default one would be asked of the network.)
    let html = r#"<link rel=icon href="data:,"><iframe srcdoc="<script>parent.before = 1</script>"></iframe><script src=a.js></script>
        <script>addEventListener('message', e => ran.push(e.data))</script>
        <iframe srcdoc="<script>parent.after = 1; parent.postMessage('ready', '*')</script>"></iframe><script src=b.js></script>"#;
    let loaded = loader().load_html(html, Url::parse_absolute("http://a.test/").unwrap(), VIEW);
    let planned = loaded.scripts.clone();
    assert_eq!(planned.len(), 3);
    let engine = Engine::new_bundled_fonts_only();
    let mut page = engine.build_page_unscripted(loaded, VIEW);
    engine.start_page_load_scripts(&mut page);
    let until = |page: &mut rabbithole_engine::Page, js: &str| {
        let start = std::time::Instant::now();
        while engine.eval_in_page(page, js) != "true" {
            assert!(start.elapsed() < Duration::from_secs(10), "{js}: {}", engine.eval_in_page(page, "JSON.stringify([window.before, window.after, window.ran])"));
            if !page.waits_for_script() {
                engine.continue_page_load(page, SLICE);
            }
            engine.tick(page);
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    until(&mut page, "window.before === 1");
    for _ in 0..50 {
        engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(engine.eval_in_page(&mut page, "typeof window.after"), "'undefined'");
    assert!(page.next_script_due().is_none(), "the page is busy while it waits");
    // The script after the frame is still to come.
    engine.script_arrived(&mut page, here(&planned[0], "window.ran = ['a']"));
    until(&mut page, "ran.join() === 'a,ready'");
    assert!(page.waits_for_script());
    engine.script_arrived(&mut page, here(&planned[2], "ran.push('b')"));
    until(&mut page, "ran.join() === 'a,ready,b' && document.readyState === 'complete'");
}

/// Only a script that is still to run holds a frame: not one that never will,
/// nor a page whose load nobody goes on with.
#[test]
fn a_frame_does_not_wait_for_scripts_that_will_not_run() {
    const FRAME: &str = "<iframe srcdoc='<p>text</p>'></iframe>";
    let appears = |engine: &Engine, page: &mut rabbithole_engine::Page| {
        let start = std::time::Instant::now();
        while page.frames.children.first().is_none_or(|f| f.page.is_none()) && start.elapsed() < Duration::from_secs(5) {
            engine.tick(page);
            std::thread::sleep(Duration::from_millis(2));
        }
        page.frames.children.first().is_some_and(|f| f.page.is_some())
    };
    let build = |engine: &Engine, html: &str| engine.build_page_unscripted(loader().load_html(html, Url::parse_absolute("http://a.test/").unwrap(), VIEW), VIEW);
    let engine = Engine::new_bundled_fonts_only();
    // Built, and never told to run its scripts.
    for before in ["", "<p onclick='1'>text</p>", "<script type=module src=m.js></script><script defer src=d.js></script>"] {
        assert!(appears(&engine, &mut build(&engine, &format!("{before}{FRAME}"))), "{before}");
    }
    // The load is stopped while a script is still to come.
    let mut page = build(&engine, &format!("<script src=a.js></script>{FRAME}"));
    engine.start_page_load_scripts(&mut page);
    assert!(page.waits_for_script());
    for _ in 0..20 {
        engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(page.frames.children[0].page.is_none());
    engine.stop_page_scripts(&mut page);
    assert!(appears(&engine, &mut page), "after the load was stopped");
    // Scripts are off.
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = false;
    assert!(appears(&engine, &mut build(&engine, &format!("<script src=a.js></script><script>1</script>{FRAME}"))), "without scripts");
}
