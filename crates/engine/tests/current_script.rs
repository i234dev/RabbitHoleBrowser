//! `document.currentScript` while a script runs and in the microtask
//! checkpoint that ends it, where bundlers start their entry module.

use rabbithole_engine::{net::Url, Engine, Viewport};
use std::io::{Read, Write};
use std::time::{Duration, Instant};

#[test]
fn the_checkpoint_after_a_classic_script_still_has_its_element() {
    let code = |name: &str| format!("note('{name}');Promise.resolve().then(async()=>{{await 0;note('{name} job')}});setTimeout(()=>note('{name} task'))");
    let source = |name: &str| format!("data:text/javascript,{}", code(name));
    // (A data: script that a script inserts runs at once, inside it.)
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}/", listener.local_addr().unwrap());
    let late = format!("{origin}late.js");
    let body = code("late");
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let _ = stream.read(&mut [0; 4096]);
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/javascript\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    let html = format!(
        "<!doctype html><script>window.seen = {{}}; function note(k) {{ const s = document.currentScript; seen[k] = s && s.id }}</script>
        <script id=inline>note('inline'); Promise.resolve().then(() => note('inline job'))</script>
        <script id=outer src=\"{}\"></script><script id=async async src=\"{}\" onload=\"note('async load')\"></script>
        <script id=module type=module src=\"{}\"></script><script id=amodule type=module async src=\"{}\"></script><script id=imodule type=module>{}</script>
        <script>const s = document.createElement('script'); s.id = 'late'; s.src = \"{}\"; s.onload = () => note('late load'); document.head.append(s)</script>",
        source("outer"), source("async"), source("module"), source("amodule"), code("imodule"), late
    );
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let mut page = engine.load_html(&html, Url::parse_absolute(&origin).unwrap(), Viewport { width: 200.0, height: 100.0 });
    let deadline = Instant::now() + Duration::from_secs(20);
    while engine.eval_in_page(&mut page, "Object.keys(seen).length") != "22" && Instant::now() < deadline {
        let _ = engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(2));
    }
    let seen = engine.eval_in_page(&mut page, "Object.keys(seen).sort().map(k => k + '=' + seen[k]).join('; ')");
    assert_eq!(seen.trim_matches('\''), "amodule=null; amodule job=null; amodule task=null; async=async; async job=async; async load=null; async task=null; imodule=null; imodule job=null; imodule task=null; inline=inline; inline job=inline; \
        late=late; late job=late; late load=null; late task=null; module=null; module job=null; module task=null; outer=outer; outer job=outer; outer task=null");
}
