//! The images of inline boxes, which are in the lines of their block only,
//! are asked for when the page is not loaded with them.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};
use std::io::{BufRead, BufReader, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const VIEW: Viewport = Viewport { width: 400.0, height: 300.0 };
const SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' width='30' height='9'><rect width='30' height='9'/></svg>";

struct Server {
    origin: String,
    asked: Arc<Mutex<Vec<String>>>,
}

impl Server {
    fn count(&self, path: &str) -> usize {
        self.asked.lock().unwrap().iter().filter(|p| *p == path).count()
    }
}

/// `frame` is the content of `/frame`; anything else is an image.
fn serve(frame: &str) -> Server {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let server = Server { origin: format!("http://{}", listener.local_addr().unwrap()), asked: Arc::default() };
    let (asked, frame) = (server.asked.clone(), frame.to_string());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let Some(Ok(first)) = lines.next() else { continue };
            while lines.next().is_some_and(|line| line.is_ok_and(|line| !line.is_empty())) {}
            let path = first.split(' ').nth(1).unwrap_or("").to_string();
            asked.lock().unwrap().push(path.clone());
            let (kind, body) = if path == "/frame" { ("text/html", frame.as_str()) } else { ("image/svg+xml", SVG) };
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    server
}

/// A page loaded as the application does: its images come after the layout.
fn open(server: &Server, html: &str) -> (Engine, Page) {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    e.loader.prefetch_images = false;
    let page = e.load_html(html, Url::parse_absolute(&format!("{}/page", server.origin)).unwrap(), VIEW);
    (e, page)
}

/// Runs the page until `path` was asked for, or for a while.
fn asks(e: &Engine, page: &mut Page, server: &Server, path: &str, wait: u64) -> bool {
    let end = Instant::now() + Duration::from_millis(wait);
    while Instant::now() < end && server.count(path) == 0 {
        e.settle_for_snapshot(page, Duration::from_millis(50));
        e.snapshot(page);
    }
    server.count(path) > 0
}

const STYLES: [&str; 9] = [
    "#a::before { content: url(/i.svg) }",
    "#a::after { content: url(/i.svg) }",
    "#a::before { content: 'q' url(/i.svg) }",
    "#a::before { content: image-set(url(/i.svg) 1x) }",
    "#a::before { content: ''; padding: 5px; background: url(/i.svg) }",
    "#a { background: url(/i.svg) }",
    "#a { background: red; mask-image: url(/i.svg) }",
    "#a { border: 3px solid; border-image: url(/i.svg) 3 }",
    "#a { background: red; cursor: url(/i.svg), pointer }",
];

#[test]
fn the_images_of_an_inline_box_load_after_the_first_layout() {
    for style in STYLES {
        for body in ["<p>text <span id=a>x</span> text", "<span id=a>x</span>", "<p>text <b><i id=a></i></b> text"] {
            if body.contains("<i ") && style.starts_with("#a {") {
                continue; // (Nothing to show.)
            }
            let server = serve("");
            let (e, mut page) = open(&server, &format!("<!doctype html><style>{style}</style><body>{body}"));
            assert!(asks(&e, &mut page, &server, "/i.svg", 5000), "{style}: {body}");
        }
    }
}

#[test]
fn an_image_that_is_all_of_a_pseudo_element_takes_its_place() {
    let server = serve("");
    let (e, mut page) = open(&server, "<!doctype html><style>#a::before { content: url(/i.svg) }</style><body><span id=a>x</span><b id=b>y</b>");
    let place = |e: &Engine, page: &mut Page| e.eval_in_page(page, "document.getElementById('b').getBoundingClientRect().left").parse::<f32>().unwrap();
    let before = place(&e, &mut page);
    assert!(asks(&e, &mut page, &server, "/i.svg", 5000));
    let end = Instant::now() + Duration::from_secs(5);
    while place(&e, &mut page) < before + 29.0 && Instant::now() < end {
        e.settle_for_snapshot(&mut page, Duration::from_millis(50));
    }
    assert_eq!((place(&e, &mut page) - before).round(), 30.0);
    // Once is enough.
    e.settle_for_snapshot(&mut page, Duration::from_millis(100));
    assert_eq!(server.count("/i.svg"), 1);
}

#[test]
fn what_appears_later_loads_too() {
    let server = serve("<!doctype html><style>#a::before { content: url(/frame.svg) }</style><span id=a>x</span>");
    let (e, mut page) = open(&server, "<!doctype html><style>.b::before { content: url(/class.svg) } .c::after { content: url(/added.svg) } .d::before { content: url(/changed.svg) }</style>\
        <body><p>text <span id=a>x</span><p id=p>text");
    for (script, path) in [
        ("document.getElementById('a').className = 'b'", "/class.svg"),
        ("document.getElementById('a').className = 'd'", "/changed.svg"),
        ("document.getElementById('p').insertAdjacentHTML('beforeend', '<span class=c>x</span>')", "/added.svg"),
        ("document.body.insertAdjacentHTML('beforeend', '<iframe src=/frame></iframe>')", "/frame.svg"),
    ] {
        assert_eq!(server.count(path), 0, "{path}");
        e.eval_in_page(&mut page, script);
        assert!(asks(&e, &mut page, &server, path, 5000), "{path}");
    }
}

#[test]
fn an_inline_box_far_from_the_window_waits_until_it_is_near() {
    let server = serve("");
    let (e, mut page) = open(&server, "<!doctype html><style>#a::before { content: url(/i.svg) }</style><body><div style='height: 20000px'></div><p>text <span id=a>x</span>");
    assert!(!asks(&e, &mut page, &server, "/i.svg", 500));
    e.eval_in_page(&mut page, "scrollTo(0, 1e6)");
    assert!(asks(&e, &mut page, &server, "/i.svg", 5000));
}

#[test]
fn an_inline_box_asks_only_for_what_the_policy_of_the_document_allows() {
    for (policy, allowed) in [("img-src 'none'", false), ("img-src 'self'", true)] {
        for style in STYLES {
            let server = serve("");
            let (e, mut page) = open(&server, &format!(
                "<!doctype html><meta http-equiv=Content-Security-Policy content=\"{policy}\"><style>{style}</style><body><p>text <span id=a>x</span> text"));
            assert_eq!(asks(&e, &mut page, &server, "/i.svg", if allowed { 5000 } else { 400 }), allowed, "{policy}: {style}");
        }
    }
}

#[test]
fn an_inline_box_that_a_transform_brings_to_the_window_does_not_wait() {
    for (moved, seen) in [("transform: translateY(-20000px)", true), ("transform: translateX(1px)", false)] {
        let server = serve("");
        let (e, mut page) = open(&server, &format!("<!doctype html><style>#a::before {{ content: url(/i.svg) }}</style><body>\
            <div style='{moved}'><div style='height: 20000px'></div><p>text <span id=a>x</span></div>"));
        assert_eq!(asks(&e, &mut page, &server, "/i.svg", if seen { 5000 } else { 500 }), seen, "{moved}");
    }
}

/// Nothing is asked for until an animation, with no layout, brings it there at once.
#[test]
fn an_inline_box_that_an_animation_brings_to_the_window_loads_then() {
    let server = serve("");
    let (e, mut page) = open(&server, "<!doctype html><style>#a::before { content: url(/i.svg) }\
        @keyframes k { to { transform: translateY(-20000px) } } #s { animation: k 1ms 1500ms forwards }</style><body>\
        <div id=s><div style='height: 20000px'></div><p>text <span id=a>x</span></div>");
    assert!(!asks(&e, &mut page, &server, "/i.svg", 500));
    assert!(asks(&e, &mut page, &server, "/i.svg", 8000));
}
