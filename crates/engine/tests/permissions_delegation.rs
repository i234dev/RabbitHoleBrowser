//! What an `allow` attribute delegates to a cross-origin frame goes to the
//! origin its `src` names: a document that navigates or is redirected to
//! another one does not keep it.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport};

const VIEW: Viewport = Viewport { width: 800.0, height: 600.0 };

/// A framed document: tells the top what it may use.
fn report(label: &str) -> String {
    format!("<!doctype html><script>const may = (f) => document.permissionsPolicy.allowsFeature(f);
        parent.postMessage('{label}=' + may('camera') + ',' + may('autoplay') + ',' + may('geolocation'), '*');</script>")
}

/// An HTTP server answering each path with what `route` says: a status line
/// with its extra headers, and a body.
fn serve(route: impl Fn(&str) -> (String, String) + Send + 'static) -> String {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", server.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in server.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                continue;
            }
            let path = line.split_whitespace().nth(1).unwrap_or_default().to_string();
            let mut header = String::new();
            while reader.read_line(&mut header).unwrap_or(0) != 0 && header != "\r\n" {
                header.clear();
            }
            let (head, body) = route(&path);
            let _ = write!(stream, "HTTP/1.1 {head}Content-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    origin
}

#[test]
fn delegation_stays_with_the_declared_origin() {
    let ok = |body: String| ("200 OK\r\n".to_string(), body);
    let elsewhere = serve(move |path| ok(report(path.trim_start_matches('/'))));
    let (there, other) = (elsewhere.clone(), elsewhere);
    let declared = serve(move |path| match path {
        "/redirect" => (format!("302 Found\r\nLocation: {there}/redirected\r\n"), String::new()),
        // Reports from the declared origin, then leaves it.
        "/navigate" => ok(format!("{}<script>location.href = '{other}/navigated';</script>", report("declared"))),
        _ => ok(String::new()),
    });
    let sandboxed = report("sandboxed").replace('"', "&quot;");
    let allow = "allow='camera; autoplay'";
    let page = format!(
        "<!doctype html><script>window.reports = []; addEventListener('message', e => reports.push(e.data));</script>
        <iframe {allow} src='{declared}/navigate'></iframe><iframe {allow} src='{declared}/redirect'></iframe>
        <iframe {allow} sandbox='allow-scripts' srcdoc=\"{sandboxed}\"></iframe>"
    );
    let top = serve(move |_| ("200 OK\r\n".to_string(), page.clone()));
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let url = Url::parse(&format!("{top}/")).unwrap();
    let Ok(rabbithole_engine::Loaded::Page(loaded)) = engine.loader.load_request(&rabbithole_engine::Request::get(url), VIEW) else { panic!("page load failed") };
    let mut page = engine.build_page(loaded, VIEW);
    let end = Instant::now() + Duration::from_secs(20);
    while engine.eval_in_page(&mut page, "reports.length").trim() != "4" && Instant::now() < end {
        let _ = engine.tick(&mut page);
        std::thread::yield_now();
    }
    let got = engine.eval_in_page(&mut page, "reports.sort().join(' ')");
    assert_eq!(
        got.trim_matches('\''),
        "declared=true,true,false navigated=false,false,false redirected=false,false,false sandboxed=true,true,false"
    );
}

#[test]
fn a_delegated_cross_origin_frame_writes_the_clipboard_only_after_a_gesture() {
    let write = |name: &str| {
        format!("<script>navigator.clipboard.writeText('x').then(() => parent.postMessage('{name}=written', '*'), (e) => parent.postMessage('{name}=' + e.name, '*'));</script>").replace('"', "&quot;")
    };
    let html = format!(
        "<script>window.reports = []; addEventListener('message', e => reports.push(e.data));</script>
        <iframe allow=clipboard-write sandbox=allow-scripts srcdoc=\"{}\"></iframe><iframe srcdoc=\"{}\"></iframe>",
        write("cross"),
        write("same")
    );
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let mut page = engine.load_html(&html, Url::parse("https://example.test/").unwrap(), VIEW);
    let end = Instant::now() + Duration::from_secs(20);
    while engine.eval_in_page(&mut page, "reports.length").trim() != "2" && Instant::now() < end {
        let _ = engine.tick(&mut page);
        std::thread::yield_now();
    }
    let got = engine.eval_in_page(&mut page, "reports.sort().join(' ')");
    assert_eq!(got.trim_matches('\''), "cross=NotAllowedError same=written");
}

/// The clipboard's refusal does not depend on what a page can replace.
#[test]
fn a_refused_clipboard_stays_closed_whatever_the_page_replaces() {
    let attempt = |name: &str| {
        format!("<script>const real = Promise.reject.bind(Promise); Promise.reject = e => {{ real(e).catch(() => {{}}); return null; }}; \
            try {{ Object.defineProperty(window, 'top', {{ value: window }}); }} catch (e) {{}} \
            Object.defineProperty(window, 'origin', {{ value: 'https://example.test' }}); \
            const said = m => parent.postMessage('{name}=' + m, '*'); \
            navigator.clipboard.addEventListener('clipboardchange', () => said('changed')); \
            for (const f of [() => navigator.clipboard.writeText('from {name}'), () => navigator.clipboard.write([new ClipboardItem({{ 'text/plain': 'from {name}' }})])]) \
                try {{ const p = f(); if (p) p.then(() => said('written'), () => {{}}); }} catch (e) {{}} \
            setTimeout(() => said('done'), 50);</script>").replace('"', "&quot;")
    };
    let html = format!(
        "<script>window.reports = []; addEventListener('message', e => reports.push(e.data));</script>
        <iframe allow=clipboard-write sandbox=allow-scripts srcdoc=\"{}\"></iframe><iframe allow=\"clipboard-write 'none'\" srcdoc=\"{}\"></iframe>",
        attempt("cross"),
        attempt("undelegated")
    );
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let mut page = engine.load_html(&html, Url::parse("https://example.test/").unwrap(), VIEW);
    let end = Instant::now() + Duration::from_secs(20);
    while engine.eval_in_page(&mut page, "reports.filter(r => r.endsWith('=done')).length").trim() != "2" && Instant::now() < end {
        let _ = engine.tick(&mut page);
        std::thread::yield_now();
    }
    let got = engine.eval_in_page(&mut page, "reports.sort().join(' ')");
    assert_eq!(got.trim_matches('\''), "cross=done undelegated=done");
}
