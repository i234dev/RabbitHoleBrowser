//! Which documents a gesture activates: the frames of the same origin with
//! each other, a frame of another origin on its own, and no later document.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

use rabbithole_engine::{Engine, Loaded, Modifiers, Page, Request, Viewport};
use rabbithole_net::Url;

const VIEW: Viewport = Viewport { width: 800.0, height: 600.0 };
// (A script from the start: activation is noticed by the document's realm.)
const BUTTON: &str = r#"<style>body{margin:0}button{display:block;width:100px;height:40px}</style><button>Go</button><script></script>"#;

/// A parent with a button above a frame that has one too.
fn parent(frame: &str) -> String {
    format!(r#"<!doctype html>{BUTTON}<iframe {frame} allow="fullscreen; autoplay" style="display:block;border:0;width:300px;height:200px"></iframe>"#)
}

fn inner() -> String {
    format!("srcdoc='{BUTTON}'")
}

fn srcdoc() -> String {
    parent(&inner())
}

fn engine() -> Engine {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    engine
}

fn settle(engine: &Engine, page: &mut Page) {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut quiet = 0;
    while Instant::now() < deadline && quiet < 5 {
        let busy = page.frames_loading();
        engine.tick(page);
        std::thread::sleep(Duration::from_millis(10));
        quiet = if busy { 0 } else { quiet + 1 };
    }
}

fn load(engine: &mut Engine, html: &str) -> Page {
    let mut page = engine.load_html(html, Url::parse("https://example.test/").unwrap(), VIEW);
    settle(engine, &mut page);
    page
}

fn child(page: &mut Page) -> &mut Page {
    page.frames.children[0].page.as_mut().expect("frame loaded")
}

fn eval(engine: &Engine, page: &mut Page, js: &str) -> String {
    engine.eval_in_page(page, js).trim_matches(['\'', '"']).to_string()
}

fn click(engine: &Engine, page: &mut Page, y: f32) {
    engine.click_at(page, 50.0, y, Modifiers::default());
    settle(engine, page);
}

const IN_PARENT: f32 = 20.0;
const IN_FRAME: f32 = 60.0;

const PLAY: &str = "var played = 'pending'; document.createElement('video').play().then(() => played = 'played', e => played = e.name)";
const FULLSCREEN: &str = "var full = 'pending'; document.body.requestFullscreen().then(() => full = 'entered', e => full = e.name)";

/// Whether `play()` and `requestFullscreen()` are allowed in `page` (the
/// frame's document with `in_frame`) now.
fn allowed(engine: &Engine, page: &mut Page, in_frame: bool) -> (bool, bool) {
    let target = |page: &mut Page, js: &str| if in_frame { eval(engine, child(page), js) } else { eval(engine, page, js) };
    target(page, PLAY);
    settle(engine, page);
    let play = target(page, "played") != "NotAllowedError";
    target(page, FULLSCREEN);
    settle(engine, page);
    let full = target(page, "full");
    assert!(full == "entered" || full == "TypeError", "{full}");
    (play, full == "entered")
}

#[test]
fn nothing_is_allowed_without_a_gesture() {
    let mut engine = engine();
    let mut page = load(&mut engine, &srcdoc());
    assert_eq!(allowed(&engine, &mut page, false), (false, false));
    assert_eq!(allowed(&engine, &mut page, true), (false, false));
}

#[test]
fn a_click_counts_in_its_own_document() {
    let mut engine = engine();
    let mut page = load(&mut engine, &srcdoc());
    click(&engine, &mut page, IN_PARENT);
    assert_eq!(allowed(&engine, &mut page, false), (true, true));
    click(&engine, &mut page, IN_FRAME);
    assert_eq!(allowed(&engine, &mut page, true), (true, true));
}

// Fullscreen takes the transient activation, which same-origin documents
// share; `play()` also asks that the document itself has been interacted with.
#[test]
fn a_click_in_a_same_origin_frame_counts_in_the_parent() {
    let mut engine = engine();
    let mut page = load(&mut engine, &srcdoc());
    click(&engine, &mut page, IN_FRAME);
    assert_eq!(allowed(&engine, &mut page, false), (false, true));
}

#[test]
fn a_click_in_the_parent_counts_in_a_same_origin_frame() {
    let mut engine = engine();
    let mut page = load(&mut engine, &srcdoc());
    click(&engine, &mut page, IN_PARENT);
    assert_eq!(allowed(&engine, &mut page, true), (false, true));
}

/// A server of `page` at `/` and `/next`.
fn serve(page: String) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap_or(0) > 0 && !line.ends_with("\r\n\r\n") {}
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}", page.len());
        }
    });
    origin
}

fn open(engine: &mut Engine, request: &Request) -> Page {
    let Ok(Loaded::Page(loaded)) = engine.loader.load_request(request, VIEW) else { panic!("page load failed") };
    let mut page = engine.build_page(loaded, VIEW);
    engine.run_page_scripts(&mut page);
    settle(engine, &mut page);
    page
}

#[test]
fn a_click_in_a_frame_of_another_origin_allows_its_fullscreen() {
    let mut engine = engine();
    let handler = "var full = 'pending'; document.querySelector('button').onclick = () => document.body.requestFullscreen().then(() => full = 'entered', e => full = e.name)";
    let inner = serve(format!("<!doctype html>{BUTTON}<script>{handler}</script>"));
    let outer = serve(parent(&format!("src='{inner}/'")));
    let mut page = open(&mut engine, &Request::get(Url::parse_absolute(&format!("{outer}/")).unwrap()));
    assert_eq!(allowed(&engine, &mut page, true), (false, false));
    click(&engine, &mut page, IN_FRAME);
    assert_eq!(eval(&engine, child(&mut page), "full"), "entered");
}

#[test]
fn a_navigation_starts_without_the_earlier_documents_activation() {
    let mut engine = engine();
    let origin = serve(srcdoc());
    let mut first = open(&mut engine, &Request::get(Url::parse_absolute(&format!("{origin}/")).unwrap()));
    click(&engine, &mut first, IN_PARENT);
    // (The host builds a new page for a navigation.)
    let mut next = open(&mut engine, &Request::get(Url::parse_absolute(&format!("{origin}/next")).unwrap()));
    assert_eq!(allowed(&engine, &mut next, false), (false, false));
    assert_eq!(allowed(&engine, &mut next, true), (false, false));
}

#[test]
fn a_frame_navigation_leaves_the_parents_activation() {
    let mut engine = engine();
    let mut page = load(&mut engine, &srcdoc());
    click(&engine, &mut page, IN_PARENT);
    eval(&engine, &mut page, "document.querySelector('iframe').srcdoc = '<p>next</p>'");
    settle(&engine, &mut page);
    assert_eq!(allowed(&engine, &mut page, false), (true, true));
}

#[test]
fn a_click_does_not_activate_a_sibling_frame() {
    let mut engine = engine();
    let frame = format!("<iframe srcdoc='{BUTTON}' style=\"display:block;border:0;width:300px;height:200px\"></iframe>");
    let mut page = load(&mut engine, &format!("<!doctype html>{BUTTON}{frame}{frame}"));
    click(&engine, &mut page, IN_FRAME);
    let sibling = "String(navigator.userActivation.isActive)";
    let second = page.frames.children[1].page.as_mut().expect("frame loaded");
    assert_eq!(eval(&engine, second, sibling), "false");
    eval(&engine, second, FULLSCREEN);
    settle(&engine, &mut page);
    let second = page.frames.children[1].page.as_mut().expect("frame loaded");
    assert_eq!(eval(&engine, second, "full"), "TypeError");
    // The clicked frame and its parent still have it, until one of them
    // spends it.
    assert_eq!(eval(&engine, child(&mut page), sibling), "true");
    assert_eq!(allowed(&engine, &mut page, false), (false, true));
    assert_eq!(eval(&engine, child(&mut page), sibling), "false");
}
