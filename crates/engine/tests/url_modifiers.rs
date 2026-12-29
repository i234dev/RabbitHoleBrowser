//! CSS Values 5 URL modifiers, from parsing to the requests and CSSOM.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rabbithole_engine::{net::Url, Engine, Page, Viewport};

const VIEW: Viewport = Viewport { width: 400.0, height: 300.0 };
const SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' width='9' height='9'><filter id='f'><feFlood flood-color='lime'/></filter><rect width='9' height='9'/></svg>";

#[derive(Debug)]
struct Hit {
    path: String,
    referer: Option<String>,
}

struct Server {
    rows: Arc<Mutex<Vec<Hit>>>,
    stop: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}

fn serve() -> (String, Server) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    let rows = Arc::new(Mutex::new(Vec::new()));
    let seen = rows.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let halt = stop.clone();
    let worker = std::thread::spawn(move || {
        while !halt.load(Ordering::Relaxed) {
            let mut stream = match listener.accept() {
                Ok((stream, _)) => stream,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::park_timeout(Duration::from_millis(1));
                    continue;
                }
                Err(_) => break,
            };
            stream.set_nonblocking(false).unwrap();
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut lines = BufReader::new(&mut stream).lines();
            let Some(Ok(first)) = lines.next() else { continue };
            let mut referer = None;
            let mut origin = String::new();
            for line in lines.map_while(Result::ok) {
                if line.is_empty() { break; }
                let Some((name, value)) = line.split_once(':') else { continue };
                if name.eq_ignore_ascii_case("Referer") {
                    referer = Some(value.trim().to_owned());
                } else if name.eq_ignore_ascii_case("Origin") {
                    origin = value.trim().to_owned();
                }
            }
            let path = first.split_whitespace().nth(1).unwrap_or_default().to_string();
            let headers = if path.starts_with("/anonymous/") {
                "Access-Control-Allow-Origin: *\r\n".to_string()
            } else if path.starts_with("/credentials/") {
                format!("Access-Control-Allow-Origin: {origin}\r\nAccess-Control-Allow-Credentials: true\r\n")
            } else {
                String::new()
            };
            let (mime, body) = match path.rsplit('.').next() {
                Some("css") if path == "/parent.css" => ("text/css", "@import url('nested.css' referrer-policy(unsafe-url));".to_string()),
                Some("css") if path == "/top.css" => ("text/css", "@import 'sub/inner.css' layer(p);".into()),
                Some("css") if path == "/sub/inner.css" => ("text/css", "@media screen { #t { background-image: url('a.svg' referrer-policy(unsafe-url)) } }".into()),
                Some("css") if path == "/broken.css" => ("text/css", "@import '/none.txt' layer(in); #t { margin-left: 1px }".into()),
                Some("woff") => ("font/woff", "fixture".to_string()),
                Some("css") => ("text/css", "#a{margin-left:5px}".to_string()),
                Some("svg") => ("image/svg+xml", SVG.to_string()),
                _ => ("text/plain", String::new()),
            };
            if path != "/favicon.ico" {
                seen.lock().unwrap().push(Hit { path, referer });
            }
            let _ = write!(stream, "HTTP/1.1 200 OK\r\n{headers}Content-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    (origin, Server { rows, stop, worker: Some(worker) })
}

fn open(origin: &str, style: &str) -> (Engine, Page) {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let html = format!("<!doctype html><style id=s>{style}</style><ul><li>x</ul><div id=t>text</div><div id=a></div>");
    let mut page = engine.load_html(&html, Url::parse_absolute(&format!("{origin}/page.html")).unwrap(), VIEW);
    engine.settle_for_snapshot(&mut page, Duration::from_millis(200));
    (engine, page)
}

/// What the server was asked for by a page with the sheet `style`, where `M`
/// stands for the modifiers.
fn asked(style: &str, modifiers: &str) -> Vec<String> {
    let (origin, seen) = serve();
    let _page = open(&origin, &style.replace(" M", modifiers));
    let seen = seen.rows.lock().unwrap().iter().map(|h| h.path.clone()).collect();
    seen
}

const MODIFIERS: [&str; 4] = [
    " cross-origin(anonymous)",
    " cross-origin(use-credentials)",
    " integrity(\"sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\")",
    " referrer-policy(no-referrer)",
];

fn check_css_image(style: &str) {
    for mode in ["", MODIFIERS[0], MODIFIERS[1], MODIFIERS[2], MODIFIERS[3]] {
        let (origin, hits) = serve();
        let (_, page) = open(&origin, &style.replace(" M", mode));
        let hits = hits.rows.lock().unwrap();
        assert_eq!(hits.len(), 1, "{style} with{mode}: {hits:?}");
        assert_eq!(hits[0].path, "/a.svg");
        if mode == MODIFIERS[3] { assert!(hits[0].referer.is_none(), "{style}"); }
        assert_eq!(page.background_images.len(), usize::from(mode != MODIFIERS[2]), "{style} with{mode}");
    }
}

#[test]
fn css_image_destinations_apply_modifiers_to_the_selected_resource() {
    for declaration in [
        "background: url('a.svg' M)",
        "background-image: linear-gradient(red, red), url('a.svg' M)",
        "background-image: image-set(url('a.svg' M) 1x)",
        "background-image: cross-fade(url('a.svg' M), red)",
        "background-image: var(--i); --i: url('a.svg' M)",
        "border: 3px solid; border-image: url('a.svg' M) 1",
        "mask-image: url('a.svg' M)",
        "mask-border-source: url('a.svg' M)",
        "cursor: url('a.svg' M) 2 3, pointer",
        "content: url('a.svg' M)",
        "float: left; width: 9px; height: 9px; shape-outside: url('a.svg' M)",
    ] {
        check_css_image(&format!("#t {{ {declaration} }}"));
    }
    check_css_image("li { list-style-image: url('a.svg' M) }");
    check_css_image("#t::before { content: url('a.svg' M) }");
}

#[test]
fn image_variants_do_not_share_pixels_or_expose_internal_keys() {
    let (own, _own_server) = serve();
    let (other, _other_server) = serve();
    let hash = rabbithole_script::digest_base64("sha384", SVG.as_bytes()).unwrap();
    let style = format!("#t {{ background-image:
        url('a.svg'), url('a.svg'{}), url('a.svg' integrity('sha384-{hash}')),
        url('{other}/anonymous/a.svg' cross-origin(anonymous) integrity('sha384-{hash}')),
        url('{other}/anonymous/a.svg' integrity('sha384-{hash}')),
        url('{other}/anonymous/a.svg' cross-origin(use-credentials)),
        url('{other}/credentials/a.svg' cross-origin(use-credentials)),
        url('{other}/deny/a.svg' cross-origin(anonymous)); }}", MODIFIERS[2]);
    let (engine, mut page) = open(&own, &style);
    let keys: Vec<_> = page.background_images.keys().collect();
    assert_eq!(keys.len(), 4, "{keys:?}");
    assert!(page.background_images.contains_key(&format!("{own}/a.svg")));
    assert_eq!(keys.iter().filter(|k| k.ends_with("/anonymous/a.svg")).count(), 1);
    assert_eq!(keys.iter().filter(|k| k.ends_with("/credentials/a.svg")).count(), 1);
    let got = engine.eval_in_page(&mut page, "getComputedStyle(document.getElementById('t')).backgroundImage");
    assert!(got.contains(&hash) && got.contains("cross-origin(anonymous) integrity(") && !got.contains('\u{1}'), "{got}");
}

#[test]
fn image_policies_use_the_document_as_referrer_even_with_an_external_base() {
    let (own, here) = serve();
    let (other, there) = serve();
    let document = format!("{own}/page.html");
    let source = format!("{own}/");
    let full = Some(document.as_str());
    let origin = Some(source.as_str());
    let policies = [
        ("no-referrer", None, None),
        ("no-referrer-when-downgrade", full, full),
        ("same-origin", full, None),
        ("origin", origin, origin),
        ("strict-origin", origin, origin),
        ("origin-when-cross-origin", full, origin),
        ("strict-origin-when-cross-origin", full, origin),
        ("unsafe-url", full, full),
    ];
    let mut images = Vec::new();
    for (policy, ..) in policies {
        images.push(format!("url('{own}/{policy}.svg' referrer-policy({policy}))"));
        images.push(format!("url('{policy}.svg' referrer-policy({policy}))"));
    }
    let html = format!("<!doctype html><base href='{other}/sub/'><style>body {{ background-image:{} }}</style><body>x", images.join(","));
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = engine.load_html(&html, Url::parse_absolute(&format!("{document}#fragment")).unwrap(), VIEW);
    engine.settle_for_snapshot(&mut page, Duration::from_secs(1));
    for (policy, same, cross) in policies {
        for (hits, prefix, expected) in [(&here, "", same), (&there, "/sub", cross)] {
            let path = format!("{prefix}/{policy}.svg");
            let hits = hits.rows.lock().unwrap();
            let hit = hits.iter().find(|h| h.path == path).unwrap_or_else(|| panic!("missing {path}: {hits:?}"));
            assert_eq!(hit.referer.as_deref(), expected, "{path}");
        }
    }
}

#[test]
fn a_rejected_image_does_not_fall_back_to_a_local_mask_of_the_same_name() {
    let (origin, hits) = serve();
    let html = format!("<!doctype html><style>
        html {{ background:white }}
        div {{ position:absolute; top:0; width:20px; height:20px; background:red }}
        #a {{ left:0; mask-image:url('#m' cross-origin(anonymous)) }}
        #b {{ left:30px; mask-image:url('a.svg#m'{}) }}
        </style><div id=a></div><div id=b></div>
        <svg width=0 height=0><mask id=m maskContentUnits=objectBoundingBox>
        <rect width=1 height=1 fill=white /></mask></svg>", MODIFIERS[2]);
    let mut engine = Engine::new_bundled_fonts_only();
    let page = engine.load_html(&html, Url::parse_absolute(&format!("{origin}/page")).unwrap(), VIEW);
    let frame = engine.snapshot(&page);
    let i = ((10 * frame.width + 10) * 4) as usize;
    assert_eq!(&frame.rgba[i..i+3], &[255, 0, 0]);
    let i = i + 30 * 4;
    assert_eq!(&frame.rgba[i..i+3], &[255, 255, 255]);
    assert!(hits.rows.lock().unwrap().iter().any(|h| h.path == "/a.svg"));
}

#[test]
fn a_restyle_keeps_modifiers_in_the_deferred_queue() {
    let (origin, hits) = serve();
    let (engine, mut page) = open(&origin, "#t { background-image: url('a.svg') }");
    let node = page.doc.element_by_id("t").unwrap();
    for (mode, count) in [(MODIFIERS[2], 0), (MODIFIERS[3], 1), ("", 1)] {
        page.doc.set_attr(node, "style", Some(&format!("background-image: url('a.svg'{mode})")));
        engine.restyle(&mut page);
        engine.settle_for_snapshot(&mut page, Duration::from_millis(500));
        assert_eq!(page.background_images.len(), count, "{mode}");
    }
    assert!(hits.rows.lock().unwrap().iter().any(|h| h.path == "/a.svg" && h.referer.is_none()));
}

#[test]
fn computed_cursor_keeps_candidates_hotspots_and_local_references() {
    let (origin, hits) = serve();
    let (engine, mut page) = open(&origin, "body { cursor: url('a.svg' referrer-policy(no-referrer) cross-origin(anonymous)) 2 3, url(#here), url(''), pointer }
        #t { background-image: url('#local'); }");
    let got = engine.eval_in_page(&mut page, "var cs = getComputedStyle(document.getElementById('t'));
        [cs.cursor.includes('cross-origin(anonymous) referrer-policy(no-referrer)) 2 3,'),
         cs.cursor.endsWith('url(\"#here\"), url(\"\"), pointer'), cs.backgroundImage == 'url(\"#local\")'].join()");
    assert!(got.contains("true,true,true"), "{got}");
    let hits = hits.rows.lock().unwrap();
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert!(hits[0].referer.is_none());
}

#[test]
fn svg_filter_requests_check_credential_mode_integrity_and_referrer() {
    let (own, _own_server) = serve();
    let (other, hits) = serve();
    let hash = rabbithole_script::digest_base64("sha256", SVG.as_bytes()).unwrap();
    let valid = format!(" cross-origin(anonymous) integrity('sha256-{hash}') referrer-policy(no-referrer)");
    for (url, modifiers, expected) in [
        ("a.svg".to_owned(), "", true),
        ("a.svg".to_owned(), MODIFIERS[2], false),
        (format!("{other}/anonymous/a.svg"), valid.as_str(), true),
        (format!("{other}/anonymous/b.svg"), MODIFIERS[1], false),
        (format!("{other}/credentials/c.svg"), MODIFIERS[1], true),
        (format!("{other}/deny/d.svg"), MODIFIERS[0], false),
        (format!("{other}/anonymous/e.svg"), "", false),
    ] {
        let style = format!("#t {{ position: absolute; top: 0; left: 0; width: 20px; height: 20px;
            color: transparent; background: red; filter: url('{url}#f'{modifiers}) }}");
        let (engine, page) = open(&own, &style);
        let frame = engine.snapshot(&page);
        let i = ((10 * frame.width + 10) * 4) as usize;
        assert_eq!(&frame.rgba[i..i+3], if expected { &[0, 255, 0] } else { &[255, 0, 0] }, "{style}");
    }
    let hits = hits.rows.lock().unwrap();
    assert!(hits.iter().any(|h| h.path == "/anonymous/a.svg" && h.referer.is_none()));
    assert!(!hits.iter().any(|h| h.path == "/anonymous/e.svg"));
}

#[test]
fn filter_variants_are_separate_and_restricted_by_image_policy() {
    let (origin, hits) = serve();
    let html = format!("<!doctype html><meta http-equiv=Content-Security-Policy content=\"img-src 'self'\">
        <style>div {{ position: absolute; top: 0; width: 20px; height: 20px; background: red }}
        #a {{ left: 0; filter: url('a.svg#f') }}
        #b {{ left: 30px; filter: url('a.svg#f'{}) }}</style><div id=a></div><div id=b></div>", MODIFIERS[2]);
    let mut engine = Engine::new_bundled_fonts_only();
    let page = engine.load_html(&html, Url::parse_absolute(&format!("{origin}/page")).unwrap(), VIEW);
    let frame = engine.snapshot(&page);
    let i = ((10 * frame.width + 10) * 4) as usize;
    assert_eq!(&frame.rgba[i..i+3], &[0, 255, 0]);
    let i = i + 30 * 4;
    assert_eq!(&frame.rgba[i..i+3], &[255, 0, 0]);

    let blocked = html.replace("img-src 'self'", "img-src 'none'").replace("a.svg#f", "blocked.svg#f");
    let page = engine.load_html(&blocked, Url::parse_absolute(&format!("{origin}/page")).unwrap(), VIEW);
    let _ = engine.snapshot(&page);
    assert!(!hits.rows.lock().unwrap().iter().any(|h| h.path == "/blocked.svg"));
}

// Hash of the test sheet "#a{margin-left:5px}".
const GOOD: &str = " integrity('sha256-hCcWF+6IARHcyvDT/MbbhQia3cOy+lVv5Yb01U/c2pA=')";

#[test]
fn import_modifiers_gate_both_style_and_access_to_the_rules() {
    for (mode, applied) in [("", true), (MODIFIERS[0], true), (MODIFIERS[1], true),
                            (MODIFIERS[2], false), (MODIFIERS[3], true), (GOOD, true)] {
        let (origin, seen) = serve();
        let (engine, mut page) = open(&origin, &format!("@import url('a.css'{mode}) layer(x) screen;"));
        let got = engine.eval_in_page(&mut page, "getComputedStyle(document.getElementById('a')).marginLeft + '/' +
            document.getElementById('s').sheet.cssRules[0].styleSheet.cssRules.length");
        assert!(got.contains(if applied { "5px/1" } else { "0px/0" }), "{mode}: {got}");
        let hits = seen.rows.lock().unwrap();
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].path, "/a.css");
        if mode == MODIFIERS[3] { assert!(hits[0].referer.is_none()); }
    }
}

#[test]
fn an_import_that_does_not_load_still_makes_its_layer() {
    let (own, _own_server) = serve();
    let (other, _other_server) = serve();
    // A port nobody listens on.
    let closed = format!("http://{}", TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap());
    let color = |style: &str| {
        let html = format!("<!doctype html><style>{style}</style><div id=t>text</div><div id=a></div>");
        let mut engine = Engine::new_bundled_fonts_only();
        engine.scripting = true;
        engine.loader.load_scripts = true;
        let mut page = engine.load_html(&html, Url::parse_absolute(&format!("{own}/page.html")).unwrap(), VIEW);
        engine.settle_for_snapshot(&mut page, Duration::from_millis(200));
        engine.eval_in_page(&mut page, "getComputedStyle(document.getElementById('t')).color + '/' + getComputedStyle(document.getElementById('a')).marginLeft")
    };
    const GREEN: &str = "rgb(0, 128, 0)/0px";
    for import in [
        format!("url('{closed}/a.css')"),
        format!("url('a.css'{})", MODIFIERS[2]),
        format!("url('{other}/deny/a.css'{})", MODIFIERS[0]),
        "'none.txt'".to_string(),
        "''".to_string(),
    ] {
        // Layer x comes first, so y wins.
        let got = color(&format!("@import {import} layer(x); @layer y {{ #t {{ color: green }} }} @layer x {{ #t {{ color: red }} }}"));
        assert!(got.contains(GREEN), "{import}: {got}");
        // Its other conditions decide as for a sheet that loads: here x is not made, and comes last.
        let got = color(&format!("@import {import} layer(x) supports(foo: bar); @layer y {{ #t {{ color: red }} }} @layer x {{ #t {{ color: green }} }}"));
        assert!(got.contains(GREEN), "{import} without support: {got}");
        // One without a name is nobody else's, and one without a layer makes none.
        let got = color(&format!("@import {import} layer; @import {import}; @layer y {{ #t {{ color: red }} }} @layer x {{ #t {{ color: green }} }}"));
        assert!(got.contains(GREEN), "{import} without a name: {got}");
    }
    // One in a sheet that loads, in a layer: `out.in` comes before `out.last`.
    let got = color("@import 'broken.css' layer(out); @layer out { @layer last { #t { color: green } } @layer in { #t { color: red } } }");
    assert!(got.contains(GREEN), "nested: {got}");
}

#[test]
fn a_cursor_loads_the_image_of_the_color_scheme() {
    for (scheme, path) in [("light", "/a.svg"), ("dark", "/b.svg")] {
        for value in [
            "light-dark(url('a.svg'), url('b.svg')) 2 3, pointer",
            "light-dark(image-set(url('a.svg') 1x), url('b.svg' referrer-policy(no-referrer))) 2 3, pointer",
        ] {
            let (origin, hits) = serve();
            let (engine, mut page) = open(&origin, &format!("#t {{ color-scheme: {scheme}; cursor: {value} }}"));
            let got = engine.eval_in_page(&mut page, "getComputedStyle(document.getElementById('t')).cursor");
            assert!(got.contains(path) && got.contains(" 2 3, pointer"), "{scheme}: {value}: {got}");
            let hits = hits.rows.lock().unwrap();
            assert!(hits.len() == 1 && hits[0].path == path, "{scheme}: {value}: {hits:?}");
        }
    }
}

#[test]
fn cors_imports_require_matching_grants_even_with_a_matching_digest() {
    let (own, _own_server) = serve();
    let (other, _other_server) = serve();
    for (dir, mode, ok) in [
        ("anonymous", "", false), ("anonymous", MODIFIERS[0], true),
        ("deny", MODIFIERS[0], false), ("anonymous", MODIFIERS[1], false),
        ("credentials", MODIFIERS[1], true),
    ] {
        let style = format!("@import url('{other}/{dir}/a.css'{mode}{GOOD});");
        let (engine, mut page) = open(&own, &style);
        let got = engine.eval_in_page(&mut page, "getComputedStyle(document.getElementById('a')).marginLeft");
        assert!(got.contains(if ok { "5px" } else { "0px" }), "{style}: {got}");
        if ok {
            let got = engine.eval_in_page(&mut page, "String(document.getElementById('s').sheet.cssRules[0].styleSheet.cssRules.length)");
            assert!(got.contains('1'), "{style}: {got}");
        }
    }
}

#[test]
fn imports_retain_the_declaring_sheet_and_a_separate_integrity_verdict() {
    let (origin, hits) = serve();
    let style = format!("@import 'parent.css'; @import url('nested.css'{}); @import url('x.css' integrity('a') integrity('b'));", MODIFIERS[2]);
    let (engine, mut page) = open(&origin, &style);
    let nested = format!("{origin}/parent.css");
    assert!(hits.rows.lock().unwrap().iter().any(|h| h.path == "/nested.css" && h.referer.as_ref() == Some(&nested)));
    let got = engine.eval_in_page(&mut page, "var rules = document.getElementById('s').sheet.cssRules;
        [rules.length, rules[0].styleSheet.cssRules[0].styleSheet.cssRules.length, rules[1].styleSheet.cssRules.length].join()");
    assert!(got.contains("2,1,0"), "{got}");
}

#[test]
fn a_dynamic_import_resolves_against_base_but_refers_from_the_document() {
    let (own, server) = serve();
    let document = format!("{own}/page.html");
    let html = format!("<!doctype html><base href='{own}/sub/'><style id=s></style><div id=a></div>");
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let mut page = engine.load_html(&html, Url::parse_absolute(&document).unwrap(), VIEW);
    engine.eval_in_page(&mut page, r#"document.getElementById('s').textContent =
        "@import url('a.css' referrer-policy(unsafe-url));";"#);
    engine.restyle(&mut page);
    engine.settle_for_snapshot(&mut page, Duration::from_secs(1));
    let got = engine.eval_in_page(&mut page, "getComputedStyle(document.getElementById('a')).marginLeft + '/' +
        document.getElementById('s').sheet.cssRules[0].styleSheet.cssRules.length");
    assert!(got.contains("5px/1"), "{got}");
    let hits = server.rows.lock().unwrap();
    let imports: Vec<_> = hits.iter().filter(|h| h.path == "/sub/a.css").collect();
    assert_eq!(imports.len(), 1, "{hits:?}");
    assert_eq!(imports[0].referer.as_deref(), Some(document.as_str()));
}

#[test]
fn nested_declarations_use_the_inner_sheet_for_resolution_and_referrer() {
    let (origin, hits) = serve();
    let (_, page) = open(&origin, "@import 'top.css';");
    let hits = hits.rows.lock().unwrap();
    let image = hits.iter().find(|h| h.path == "/sub/a.svg").expect("image relative to inner.css");
    assert_eq!(image.referer.as_deref(), Some(format!("{origin}/sub/inner.css").as_str()));
    assert_eq!(page.background_images.len(), 1);
}

#[test]
fn import_cssom_serializes_modifiers_before_conditions() {
    let (origin, _origin_server) = serve();
    let (engine, mut page) = open(&origin, "@import url('a.css' referrer-policy(no-referrer) cross-origin(anonymous)) layer(x) screen;");
    let got = engine.eval_in_page(&mut page, "document.getElementById('s').sheet.cssRules[0].cssText");
    assert!(got.contains("cross-origin(anonymous) referrer-policy(no-referrer)) layer(x) screen;"), "{got}");
}

#[test]
fn fonts_load_with_the_modifiers_they_apply() {
    let font = "@font-face { font-family: f; src: url('a.woff' M) } #t { font-family: f }";
    for (modifiers, count) in [("", 1), (MODIFIERS[0], 1), (MODIFIERS[1], 1), (MODIFIERS[2], 1), (MODIFIERS[3], 1), (" other(x)", 0)] {
        assert_eq!(asked(font, modifiers).len(), count, "{modifiers}");
    }
}

#[test]
fn font_variants_keep_their_own_credentials_digest_and_referrer() {
    // The loader returns bytes before the font decoder sees them.
    let engine = Engine::new_bundled_fonts_only();
    let (own, _own_server) = serve();
    let (other, hits) = serve();
    let hash = rabbithole_script::digest_base64("sha256", b"fixture").unwrap();
    let html = format!("<!doctype html><style>
        @font-face {{ font-family: A; src: url('{other}/anonymous/a.woff' referrer-policy(no-referrer) cross-origin(anonymous) integrity('sha256-{hash}')) }}
        @font-face {{ font-family: B; src: url('{other}/anonymous/a.woff' cross-origin(use-credentials)) }}
        @font-face {{ font-family: C; src: url('{other}/anonymous/a.woff' cross-origin(anonymous){}) }}
        @font-face {{ font-family: D; src: url('{other}/credentials/d.woff' cross-origin(use-credentials)) }}
        </style><p style='font-family:A'>a<p style='font-family:B'>b<p style='font-family:C'>c<p style='font-family:D'>d", MODIFIERS[2]);
    let loaded = engine.loader.load_html(&html, Url::parse_absolute(&format!("{own}/page")).unwrap(), VIEW);
    let mut families: Vec<_> = loaded.fonts.iter().map(|font| font.face.family.to_ascii_lowercase()).collect();
    families.sort();
    assert_eq!(families, ["a", "d"]);
    assert!(hits.rows.lock().unwrap().iter().any(|h| h.path == "/anonymous/a.woff" && h.referer.is_none()));
}

#[test]
fn a_reference_into_the_document_keeps_its_modifiers_harmless() {
    let (origin, _origin_server) = serve();
    let (engine, mut page) = open(&origin, "#t { filter: url('#f' cross-origin(anonymous)) }");
    let filter = engine.eval_in_page(&mut page, "getComputedStyle(document.getElementById('t')).filter");
    assert!(filter.contains("#f") && filter.contains("cross-origin(anonymous)"), "{filter}");
}

#[test]
fn unselected_and_unsupported_sources_are_skipped() {
    for style in [
        "#t { background-image: image-set(url('a.svg') 1x, url('b.svg' cross-origin(anonymous)) 3x) }",
        "@import url('b.svg' cross-origin(anonymous)) supports(not (display: grid)); @import url('a.svg');",
    ] {
        assert_eq!(asked(style, ""), ["/a.svg"], "{style}");
    }
    let font = "@font-face { font-family: f; src: url('b.woff' referrer-policy(origin) referrer-policy(no-referrer)), url('a.woff') } #t { font-family: f }";
    assert_eq!(asked(font, ""), ["/a.woff"]);
}

#[test]
fn a_url_with_modifiers_stays_a_valid_value() {
    let (origin, _origin_server) = serve();
    let (engine, mut page) = open(&origin, "");
    let js = "['background-image', 'mask-image', 'list-style-image', 'content', 'filter'].map(p => CSS.supports(p, 'url(\"a.svg#f\" cross-origin(anonymous))')).join() + ';'
        + CSS.supports('background-image', 'url(\"a.svg\" integrity(\"x\")), url(\"b.svg\")')";
    let got = engine.eval_in_page(&mut page, js);
    assert!(got.contains("true,true,true,true,true;true"), "{got}");
}
