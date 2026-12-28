//! `url()` with request modifiers (CSS Values 5): `@font-face` applies
//! `cross-origin()` and `integrity()`; everywhere else nothing is loaded.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rabbithole_engine::{net::Url, Engine, Page, Viewport};

const VIEW: Viewport = Viewport { width: 400.0, height: 300.0 };

/// A server that answers every path, and the paths it was asked for.
fn serve() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let paths = Arc::new(Mutex::new(Vec::new()));
    let seen = paths.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut lines = BufReader::new(&mut stream).lines();
            let Some(Ok(first)) = lines.next() else { continue };
            for line in lines {
                if line.map_or(true, |s| s.is_empty()) {
                    break;
                }
            }
            let path = first.split_whitespace().nth(1).unwrap_or_default().to_string();
            let (mime, body) = match path.rsplit('.').next() {
                Some("css") => ("text/css", "#t { margin-left: 7px }".to_string()),
                Some("svg") => ("image/svg+xml", "<svg xmlns='http://www.w3.org/2000/svg' width='9' height='9'><filter id='f'><feFlood/></filter></svg>".to_string()),
                _ => ("text/plain", String::new()),
            };
            if path != "/favicon.ico" {
                seen.lock().unwrap().push(path);
            }
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    (origin, paths)
}

fn open(origin: &str, style: &str) -> (Engine, Page) {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let html = format!("<!doctype html><style id=s>{style}</style><ul><li>x</ul><div id=t>text</div>");
    let mut page = engine.load_html(&html, Url::parse_absolute(&format!("{origin}/page.html")).unwrap(), VIEW);
    engine.settle_for_snapshot(&mut page, Duration::from_millis(200));
    (engine, page)
}

/// What the server was asked for by a page with the sheet `style`, where `M`
/// stands for the modifiers.
fn asked(style: &str, modifiers: &str) -> Vec<String> {
    let (origin, seen) = serve();
    let _page = open(&origin, &style.replace(" M", modifiers));
    let seen = seen.lock().unwrap().clone();
    seen
}

const MODIFIERS: [&str; 4] = [
    " cross-origin(anonymous)",
    " cross-origin(use-credentials)",
    " integrity(\"sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\")",
    " referrer-policy(no-referrer)",
];

fn only_without_modifiers(style: &str) {
    assert_eq!(asked(style, ""), ["/a.svg"], "{style}");
    for modifiers in MODIFIERS {
        assert!(asked(style, modifiers).is_empty(), "{style} with{modifiers}");
    }
}

#[test]
fn images_with_modifiers_are_not_loaded() {
    for declaration in [
        "background: url('a.svg' M)",
        "background-image: linear-gradient(red, red), url('a.svg' M)",
        "background-image: image-set(url('a.svg' M) 1x)",
        "background-image: cross-fade(url('a.svg' M), red)",
        "background-image: var(--i); --i: url('a.svg' M)",
        "border: 3px solid; border-image: url('a.svg' M) 1",
        "mask-image: url('a.svg' M)",
        "content: url('a.svg' M)",
        "float: left; width: 9px; height: 9px; shape-outside: url('a.svg' M)",
    ] {
        only_without_modifiers(&format!("#t {{ {declaration} }}"));
    }
    only_without_modifiers("li { list-style-image: url('a.svg' M) }");
    only_without_modifiers("#t::before { content: url('a.svg' M) }");
}

#[test]
fn filters_of_other_files_with_modifiers_are_not_loaded() {
    only_without_modifiers("#t { filter: url('a.svg#f' M) }");
}

#[test]
fn imports_with_modifiers_are_not_loaded_but_stay_rules() {
    let margin = |engine: &Engine, page: &mut Page| engine.eval_in_page(page, "getComputedStyle(document.getElementById('t')).marginLeft + document.getElementById('s').sheet.cssRules.length");
    let (origin, seen) = serve();
    let (engine, mut page) = open(&origin, "@import url('a.css');");
    assert!(margin(&engine, &mut page).contains("7px1"));
    assert_eq!(*seen.lock().unwrap(), ["/a.css"]);
    for modifiers in MODIFIERS {
        let (origin, seen) = serve();
        let (engine, mut page) = open(&origin, &format!("@import url('a.css'{modifiers});"));
        let got = margin(&engine, &mut page);
        assert!(got.contains("0px1"), "{modifiers}: {got}");
        assert!(seen.lock().unwrap().is_empty(), "{modifiers}");
    }
}

#[test]
fn fonts_load_with_the_modifiers_they_apply() {
    let font = "@font-face { font-family: f; src: url('a.woff' M) } #t { font-family: f }";
    for (modifiers, count) in [("", 1), (MODIFIERS[0], 1), (MODIFIERS[1], 1), (MODIFIERS[2], 1), (MODIFIERS[3], 0), (" other(x)", 0)] {
        assert_eq!(asked(font, modifiers).len(), count, "{modifiers}");
    }
}

#[test]
fn a_reference_into_the_document_keeps_its_modifiers_harmless() {
    let (origin, _) = serve();
    let (engine, mut page) = open(&origin, "#t { filter: url('#f' cross-origin(anonymous)) }");
    let filter = engine.eval_in_page(&mut page, "getComputedStyle(document.getElementById('t')).filter");
    assert!(filter.contains("#f"), "{filter}");
}

#[test]
fn only_the_url_with_modifiers_is_left_out() {
    for style in [
        "#t { background-image: url('b.svg' cross-origin(anonymous)), url('a.svg') }",
        "#t { background-image: url('a.svg'), url('b.svg' integrity('x')) }",
        "#t { mask-image: url('b.svg' cross-origin(anonymous)), url('a.svg') }",
        "#t { background-image: image-set(url('a.svg') 1x, url('b.svg' cross-origin(anonymous)) 3x) }",
        "@import url('b.svg' cross-origin(anonymous)); @import url('a.svg');",
    ] {
        assert_eq!(asked(style, ""), ["/a.svg"], "{style}");
    }
    let font = "@font-face { font-family: f; src: url('b.woff' referrer-policy(origin)), url('a.woff') } #t { font-family: f }";
    assert_eq!(asked(font, ""), ["/a.woff"]);
}

#[test]
fn a_url_with_modifiers_stays_a_valid_value() {
    let (origin, _) = serve();
    let (engine, mut page) = open(&origin, "");
    let js = "['background-image', 'mask-image', 'list-style-image', 'content', 'filter'].map(p => CSS.supports(p, 'url(\"a.svg#f\" cross-origin(anonymous))')).join() + ';'
        + CSS.supports('background-image', 'url(\"a.svg\" integrity(\"x\")), url(\"b.svg\")')";
    let got = engine.eval_in_page(&mut page, js);
    assert!(got.contains("true,true,true,true,true;true"), "{got}");
}
