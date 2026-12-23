//! A `WebAssembly.Module` posted between windows arrives in a document of
//! the same agent cluster, and as `messageerror` in any other.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

#[test]
fn a_module_reaches_same_origin_frames_and_no_opaque_ones() {
    let child = r#"<script>
        addEventListener('message', e => parent.postMessage(window.name + ' ' + new WebAssembly.Instance(e.data).exports.f(), '*'));
        addEventListener('messageerror', () => parent.postMessage(window.name + ' messageerror', '*'));
    </script>"#.replace('"', "&quot;");
    let html = format!(r#"<!doctype html><script>var reports = []; addEventListener('message', e => reports.push(e.data));</script>
        <iframe name="same" srcdoc="{child}"></iframe><iframe name="opaque" sandbox="allow-scripts" srcdoc="{child}"></iframe>
        <script>onload = () => {{
            const m = new WebAssembly.Module(new Uint8Array([0,97,115,109,1,0,0,0, 1,5,1,96,0,1,127, 3,2,1,0, 7,5,1,1,102,0,0, 10,6,1,4,0,65,42,11]));
            frames[0].postMessage(m, '*');
            frames[1].postMessage(m, '*');
        }};</script>"#);
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let mut page = engine.load_html(&html, Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let reports = loop {
        engine.tick(&mut page);
        let reports = engine.eval_in_page(&mut page, "reports.sort().join()");
        if reports.contains(',') || std::time::Instant::now() >= deadline {
            break reports;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    assert_eq!(reports, "'opaque messageerror,same 42'");
}

/// A frame of another site is told, rather than left waiting, and what is
/// sent after the module still arrives.
#[test]
fn a_module_sent_to_a_cross_site_frame_is_a_messageerror() {
    const CHILD: &str = r#"<!doctype html><script>
        var errors = [];
        addEventListener('messageerror', e => errors.push(e.data + ' ' + e.origin));
        addEventListener('message', e => parent.postMessage(errors.join() + '; ' + e.data, '*'));
    </script>"#;
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in server.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let Some(Ok(start)) = lines.next() else { continue };
            while lines.next().is_some_and(|line| line.is_ok_and(|line| !line.is_empty())) {}
            let body = if start.contains(" /child ") { CHILD } else { "" };
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    let html = format!(r#"<!doctype html><script>var report = ''; addEventListener('message', e => report = e.data);</script>
        <iframe src="http://localhost:{port}/child" onload="const m = new WebAssembly.Module(new Uint8Array([0,97,115,109,1,0,0,0]));
            frames[0].postMessage(m, '*'); frames[0].postMessage('after', '*')"></iframe>"#);
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let url = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
    let mut page = engine.load_html(&html, url, Viewport { width: 800.0, height: 600.0 });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while engine.eval_in_page(&mut page, "report") == "''" && std::time::Instant::now() < deadline {
        engine.tick(&mut page);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(engine.eval_in_page(&mut page, "report"), format!("'null http://127.0.0.1:{port}; after'"));
}

/// Calling into a same-origin frame that has its own heap is not a
/// structured clone: arguments without serialization steps do not throw.
#[test]
fn scripted_calls_into_a_frame_accept_platform_objects() {
    let html = r#"<!doctype html><iframe srcdoc="<script>function take(v) { return typeof v; }</script>"></iframe>"#;
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    engine.shared_frame_agents = false;
    let mut page = engine.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline && (page.frames_loading() || engine.eval_in_page(&mut page, "typeof frames[0].take") != "'function'") {
        engine.tick(&mut page);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let got = engine.eval_in_page(&mut page, r#"[new URL('https://example.test/'), new Headers(), new Response(), new WebAssembly.Memory({ initial: 1 }), new SharedArrayBuffer(1)]
        .map((v) => { try { return frames[0].take(v); } catch (e) { return e.name; } }).join()"#);
    assert_eq!(got, "'object,object,object,object,object'");
}
