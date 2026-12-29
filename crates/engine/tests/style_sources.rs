//! The images and fonts that a sheet names, and the policies of its document.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};
use std::io::{BufRead, BufReader, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const VIEW: Viewport = Viewport { width: 400.0, height: 300.0 };
const SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' width='9' height='9'><filter id='f'><feFlood flood-color='lime'/></filter><rect width='9' height='9'/></svg>";

struct Server {
    origin: String,
    asked: Arc<Mutex<Vec<String>>>,
}

impl Server {
    /// Whether `path` was asked for; what was is forgotten.
    fn was_asked(&self, path: &str) -> bool {
        std::mem::take(&mut *self.asked.lock().unwrap()).iter().any(|p| p == path)
    }
}

/// Every image and font, under any name; `/far/x` leads to `/x` of `far`.
fn serve(far: &str) -> Server {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let server = Server { origin: format!("http://{}", listener.local_addr().unwrap()), asked: Arc::default() };
    let (asked, far) = (server.asked.clone(), far.to_string());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let (asked, far) = (asked.clone(), far.clone());
            std::thread::spawn(move || {
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
                let Some(Ok(first)) = lines.next() else { return };
                while lines.next().is_some_and(|line| line.is_ok_and(|line| !line.is_empty())) {}
                let path = first.split(' ').nth(1).unwrap_or("").to_string();
                asked.lock().unwrap().push(path.clone());
                let (status, head, body) = match path.strip_prefix("/far/") {
                    Some(rest) => ("302 Found", format!("Location: {far}/{rest}\r\n"), ""),
                    None if path.ends_with(".svg") => ("200 OK", "Content-Type: image/svg+xml\r\n".into(), SVG),
                    None if path.ends_with(".js") => ("200 OK", "Content-Type: text/javascript\r\nContent-Security-Policy: font-src 'none'\r\n".into(),
                        "Promise.all(['f.ttf', 'data:font/ttf,x'].map(u => new FontFace('F', `url(${u})`).load().then(() => 'ok', e => e.name))).then(r => postMessage(r.join()))"),
                    None => ("200 OK", "Content-Type: font/ttf\r\n".into(), "a font"),
                };
                let _ = write!(stream, "HTTP/1.1 {status}\r\n{head}Access-Control-Allow-Origin: *\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            });
        }
    });
    server
}

fn engine(prefetch: bool) -> Engine {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    e.loader.prefetch_images = prefetch;
    e
}

fn open(e: &mut Engine, server: &Server, policy: &str, style: &str) -> Page {
    let meta = if policy.is_empty() { String::new() } else { format!("<meta http-equiv=Content-Security-Policy content=\"{policy}\">") };
    let html = format!("<!doctype html>{meta}<style>{style}</style><div id=a>x</div>");
    let mut page = e.load_html(&html, Url::parse_absolute(&format!("{}/page.html", server.origin)).unwrap(), VIEW);
    settle(e, &mut page);
    page
}

/// Loads what is asked for by layout, by painting and in the background.
fn settle(e: &Engine, page: &mut Page) {
    for _ in 0..3 {
        e.settle_for_snapshot(page, Duration::from_millis(100));
        e.snapshot(page);
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn eval(e: &Engine, page: &mut Page, js: &str) -> String {
    e.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

/// What a script leaves in `window.out`.
fn outcome(e: &Engine, page: &mut Page, js: &str) -> String {
    eval(e, page, js);
    let end = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let out = eval(e, page, "String(window.out)");
        if out != "undefined" || std::time::Instant::now() > end {
            return out;
        }
        e.tick(page);
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Each way a sheet names an image, `U` being its address.
const IMAGES: [&str; 11] = [
    "#a { background: url(U) }",
    "#a { background: image-set(url(U) 1x) }",
    "#a { mask-image: url(U) }",
    "#a { mask-border-source: url(U); -webkit-mask-box-image: url(U) }",
    "#a { border: 3px solid; border-image: url(U) 3 }",
    "#a { display: list-item; list-style-image: url(U) }",
    "#a::before { display: block; content: url(U) }",
    "#a { cursor: url(U), pointer }",
    "#a { float: left; shape-outside: url(U) }",
    "#a { width: 20px; height: 20px; background: red; filter: url(U#f) }",
    "#a { background: linear-gradient(red, blue), url(U) }",
];

#[test]
fn images_of_a_sheet_come_from_the_image_sources() {
    let server = serve("");
    for style in IMAGES.map(|style| style.replace('U', "/i.svg")) {
        for prefetch in [true, false] {
            for (policy, asked) in [
                ("", true),
                ("img-src 'self'", true),
                ("img-src 'none'", false),
                ("default-src 'none'; style-src 'unsafe-inline'", false),
            ] {
                let mut e = engine(prefetch);
                let page = open(&mut e, &server, policy, &style);
                let name = format!("prefetch {prefetch}: {policy}: {style}");
                assert_eq!(server.was_asked("/i.svg"), asked, "{name}");
                assert!(asked || page.background_images.is_empty(), "{name}");
            }
        }
    }
}

#[test]
fn an_image_kept_for_another_page_or_reached_by_a_redirect_follows_the_sources_too() {
    let far = serve("");
    let near = serve(&far.origin);
    let far_too = format!("img-src 'self' {}", far.origin);
    for prefetch in [true, false] {
        for (address, policy, shown) in [
            ("/i.svg", "img-src 'none'", false),
            ("/i.svg", "img-src 'self'", true),
            ("/far/i.svg", "img-src 'self'", false),
            ("/far/i.svg", far_too.as_str(), true),
        ] {
            let mut e = engine(prefetch);
            let style = format!("#a {{ background: url({address}) }}");
            for (policy, shown) in [("", true), (policy, shown), ("", true)] {
                let page = open(&mut e, &near, policy, &style);
                assert_eq!(page.background_images.len(), usize::from(shown), "prefetch {prefetch}: {policy}: {address}");
            }
        }
    }
}

const FONT: &str = r#"@font-face { font-family: F; src: url(U) format("truetype") } #a { font-family: F }"#;

#[test]
fn fonts_of_a_sheet_come_from_the_font_sources() {
    let far = serve("");
    let near = serve(&far.origin);
    let far_too = format!("font-src 'self' {}", far.origin);
    for (address, policy, used) in [
        ("/f.ttf", "", true),
        ("/f.ttf", "font-src 'self'", true),
        ("/f.ttf", "font-src 'none'", false),
        ("/f.ttf", "default-src 'none'; style-src 'unsafe-inline'", false),
        ("/far/f.ttf", "font-src 'self'", false),
        ("/far/f.ttf", far_too.as_str(), true),
        ("data:font/ttf,x", "font-src 'self'", false),
        ("data:font/ttf,x", "font-src data:", true),
    ] {
        let url = Url::parse_absolute(&format!("{}/page.html", near.origin)).unwrap();
        let html = |policy: &str| format!("<!doctype html><meta http-equiv=Content-Security-Policy content=\"{policy}\"><style>{}</style><div id=a>x</div>", FONT.replace('U', address));
        // From the network, and then from what another page left.
        for warm in [false, true] {
            let e = engine(true);
            if warm {
                assert_eq!(e.loader.load_html(&html(""), url.clone(), VIEW).fonts.len(), 1, "{address}");
            }
            near.was_asked("");
            assert_eq!(e.loader.load_html(&html(policy), url.clone(), VIEW).fonts.len(), usize::from(used), "warm {warm}: {policy}: {address}");
            if address == "/f.ttf" {
                assert_eq!(near.was_asked("/f.ttf"), used && !warm, "warm {warm}: {policy}");
            }
        }
        // A sheet that comes later.
        if address == "/f.ttf" {
            for progressive in [false, true] {
                let mut e = engine(true);
                e.loader.defer_scripts = progressive;
                let mut page = open(&mut e, &near, policy, "");
                near.was_asked("");
                eval(&e, &mut page, &format!("document.head.insertAdjacentHTML('beforeend', `<style>{}</style>`)", FONT.replace('U', address)));
                settle(&e, &mut page);
                assert_eq!(near.was_asked("/f.ttf"), used, "progressive {progressive}: {policy}: later");
            }
        }
    }
    // The next source of a face is asked for when the first is not allowed.
    let mut e = engine(true);
    open(&mut e, &near, "font-src 'self'", &format!("@font-face {{ font-family: F; src: url({}/f.woff2), url(/f.ttf) }} #a {{ font-family: F }}", far.origin));
    assert!(near.was_asked("/f.ttf"));
    assert!(!far.was_asked("/f.woff2"));
}

#[test]
fn fonts_of_a_script_come_from_the_font_sources() {
    let server = serve("");
    let load = "new FontFace('F', 'url(/f.ttf)').load().then(() => out = 'ok', e => out = e.name)";
    for (policy, got) in [
        ("", "ok"),
        ("font-src 'none'", "NetworkError"),
        // It is no request of the script's own.
        ("connect-src 'none'", "ok"),
        ("connect-src 'self'; font-src 'none'", "NetworkError"),
    ] {
        let mut e = engine(true);
        let mut page = open(&mut e, &server, policy, "");
        assert_eq!(outcome(&e, &mut page, load), got, "{policy}");
        assert_eq!(server.was_asked("/f.ttf"), got == "ok", "{policy}");
    }
    // One made of bytes asks for nothing.
    let mut e = engine(true);
    let mut page = open(&mut e, &server, "font-src 'none'", "#a { font-family: B }");
    let bytes = "window.told = 0; document.addEventListener('securitypolicyviolation', () => told++); \
        const face = new FontFace('B', new Uint8Array([0, 1, 0, 0])); document.fonts.add(face); face.loaded.then(() => out = 'ok', e => out = e.name)";
    assert_eq!(outcome(&e, &mut page, bytes), "ok");
    settle(&e, &mut page);
    assert_eq!(eval(&e, &mut page, "String(told)"), "0");
    // In a worker, the policy is its own.
    let mut page = open(&mut e, &server, "", "");
    server.was_asked("");
    assert_eq!(outcome(&e, &mut page, "new Worker('/w.js').onmessage = m => out = m.data"), "NetworkError,NetworkError");
    assert!(!server.was_asked("/f.ttf"));
}

#[test]
fn a_frame_without_a_response_has_the_sources_of_its_page() {
    let server = serve("");
    let style = "#a { background: url(ORIGIN/i.svg) } @font-face { font-family: F; src: url(ORIGIN/f.ttf) } #a { font-family: F }".replace("ORIGIN", &server.origin);
    let document = format!("<!doctype html><style>{style}</style><div id=a>x</div>");
    for (kind, make) in [
        ("srcdoc", "f.srcdoc = html"),
        ("about:blank", "f.onload = () => {}; setTimeout(() => { const d = f.contentDocument; d.body.innerHTML = html }, 0)"),
        ("blob:", "f.src = URL.createObjectURL(new Blob([html], { type: 'text/html' }))"),
        ("data:", "f.src = 'data:text/html,' + encodeURIComponent(html)"),
    ] {
        for (policy, asked) in [("", true), ("img-src 'none'; font-src 'none'", false)] {
            let mut e = engine(true);
            let mut page = open(&mut e, &server, policy, "");
            server.was_asked("");
            eval(&e, &mut page, &format!("const html = `{document}`; const f = document.createElement('iframe'); document.body.append(f); {make}"));
            let end = std::time::Instant::now() + Duration::from_millis(if asked { 10_000 } else { 400 });
            let mut seen = Vec::new();
            while std::time::Instant::now() < end && !["/i.svg", "/f.ttf"].iter().all(|p| seen.iter().any(|s| s == p)) {
                settle(&e, &mut page);
                seen.append(&mut server.asked.lock().unwrap());
            }
            assert_eq!(["/i.svg", "/f.ttf"].map(|p| seen.iter().any(|s| s == p)), [asked; 2], "{kind}: {policy}: {seen:?}");
        }
    }
}

#[test]
fn each_image_and_font_out_of_the_sources_is_reported_once_at_the_document() {
    let server = serve("");
    let mut e = engine(true);
    let mut page = open(&mut e, &server, "img-src 'none'; font-src 'none'", "");
    eval(&e, &mut page, "window.told = []; document.addEventListener('securitypolicyviolation', v => told.push([v.target.nodeName, v.effectiveDirective, new URL(v.blockedURI).pathname].join(' ')))");
    eval(&e, &mut page, &format!("document.head.insertAdjacentHTML('beforeend', `<style>#a {{ background: url(/i.svg) }} {}</style>`)", FONT.replace('U', "/f.ttf")));
    settle(&e, &mut page);
    eval(&e, &mut page, "document.getElementById('a').style.width = '50px'");
    settle(&e, &mut page);
    assert_eq!(eval(&e, &mut page, "told.sort().join()"), "#document font-src /f.ttf,#document img-src /i.svg");
}
