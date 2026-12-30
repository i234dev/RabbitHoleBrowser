//! A progressive loader (`Loader::defer_scripts`, the app) paints without
//! waiting for slow web fonts: they load on as the page's own (`font-display`
//! periods, `document.fonts`), delay its `load` event and are asked for once.
//! Over loopback HTTP, with answers held until the test releases them.

use rabbithole_engine::layout::DisplayItem;
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const FONT: &[u8] = include_bytes!("../../../assets/fonts/DejaVuSerif-Bold.ttf");
const VIEWPORT: Viewport = Viewport { width: 800.0, height: 600.0 };

#[derive(Default)]
struct State {
    released: HashSet<String>,
    requests: HashMap<String, usize>,
}

/// A server holding the answer for every `.ttf` until its path is released.
/// `missing.ttf` is answered with 404.
#[derive(Clone, Default)]
struct Server(Arc<(Mutex<State>, Condvar)>);

impl Server {
    fn start(html: String) -> (Server, String) {
        let server = Server::default();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let held = server.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let server = held.clone();
                let html = html.clone();
                std::thread::spawn(move || {
                    stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut first = String::new();
                    if reader.read_line(&mut first).is_err() {
                        return;
                    }
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                            break;
                        }
                    }
                    let path = first.split_whitespace().nth(1).unwrap_or("/").to_string();
                    let (status, mime, body): (u16, &str, &[u8]) = if path == "/" {
                        (200, "text/html", html.as_bytes())
                    } else if path.ends_with(".ttf") && path != "/missing.ttf" {
                        (200, "font/ttf", FONT)
                    } else {
                        (404, "text/plain", b"not found")
                    };
                    if path.ends_with(".ttf") && !server.hold(&path) {
                        return;
                    }
                    let _ = write!(stream, "HTTP/1.1 {status} OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                    let _ = stream.write_all(body);
                });
            }
        });
        (server, origin)
    }

    /// Count the request and wait for its release.
    fn hold(&self, path: &str) -> bool {
        let (state, changed) = self.0.as_ref();
        let mut state = state.lock().unwrap();
        *state.requests.entry(path.to_string()).or_default() += 1;
        changed.notify_all();
        let (state, _) = changed.wait_timeout_while(state, Duration::from_secs(30), |s| !s.released.contains(path)).unwrap();
        state.released.contains(path)
    }

    fn release(&self, path: &str) {
        let (state, changed) = self.0.as_ref();
        state.lock().unwrap().released.insert(path.to_string());
        changed.notify_all();
    }

    fn requests(&self, path: &str) -> usize {
        self.0 .0.lock().unwrap().requests.get(path).copied().unwrap_or(0)
    }

    fn wait_for_request(&self, path: &str) {
        let (state, changed) = self.0.as_ref();
        let state = state.lock().unwrap();
        let (state, _) = changed.wait_timeout_while(state, Duration::from_secs(30), |s| !s.requests.contains_key(path)).unwrap();
        assert!(state.requests.contains_key(path), "{path} was not asked for");
    }
}

fn engine(progressive: bool) -> Engine {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.loader.load_images = false;
    engine.loader.defer_scripts = progressive;
    engine
}

/// Load and paint the page, scripts not yet run.
fn paint(engine: &mut Engine, origin: &str) -> Page {
    let url = Url::parse(&format!("{origin}/")).unwrap();
    let loaded = engine.loader.load(&url.to_string(), VIEWPORT).expect("page loads");
    engine.build_page_unscripted(loaded, VIEWPORT)
}

fn eval(engine: &Engine, page: &mut Page, js: &str) -> String {
    engine.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

fn painted(page: &Page, needle: &str) -> bool {
    page.display_list.items.iter().any(|i| matches!(i, DisplayItem::Text { text, .. } if text.contains(needle)))
}

fn width(engine: &Engine, page: &mut Page, id: &str) -> String {
    eval(engine, page, &format!("String(document.getElementById('{id}').getBoundingClientRect().width)"))
}

/// Run the page's tasks until `done` holds.
fn run_until(engine: &Engine, page: &mut Page, mut done: impl FnMut(&Engine, &mut Page) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done(engine, page) {
        assert!(Instant::now() < deadline, "timed out waiting for the page");
        let _ = engine.tick(page);
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// One paragraph in `late.ttf`, one in a local font, and a script that
/// notes `load` and `document.fonts.ready`.
fn html(file: &str, display: &str) -> String {
    format!(
        "<!doctype html><style>@font-face {{ font-family: 'Late Font'; src: url({file}); font-display: {display} }}</style>\
         <body><p><span id=p style=\"font: 20px 'Late Font', sans-serif\">Hello wide world</span></p>\
         <p>Other text</p><p><span id=q style='font: 20px sans-serif'>More words here</span></p>\
         <script>window.loaded = 0; window.ready = 0; window.addEventListener('load', () => window.loaded++); \
         window.statusAtStart = document.fonts.status + ' ' + [...document.fonts][0].status; \
         document.fonts.ready.then(() => window.ready++);</script></body>"
    )
}

#[test]
fn painted_with_the_fallback_then_swapped_and_load_waits() {
    let (server, origin) = Server::start(html("late.ttf", "block"));
    let mut engine = engine(true);
    // Returns although the font is held back.
    let mut page = paint(&mut engine, &origin);
    assert!(page.resources_in_flight(), "the first paint waited for the font");
    assert!(!painted(&page, "Hello"), "text in its block period is invisible");
    assert!(painted(&page, "Other"));
    let fallback = width(&engine, &mut page, "p");
    engine.finish_page_load(&mut page);
    assert_eq!(eval(&engine, &mut page, "window.statusAtStart"), "loading loading");
    // Asking for the family during loading neither waits nor asks again.
    eval(&engine, &mut page, "document.getElementById('q').style.fontFamily = \"'Late Font', sans-serif\"; document.getElementById('q').offsetWidth; document.fonts.load('20px \"Late Font\"'); ''");
    for _ in 0..3 {
        let _ = engine.tick(&mut page);
    }
    assert!(page.resources_in_flight());
    assert!(!page.document_load_complete(), "load did not wait for the font");
    assert_eq!(eval(&engine, &mut page, "window.loaded + ' ' + window.ready"), "0 0");
    server.release("/late.ttf");
    run_until(&engine, &mut page, |e, p| eval(e, p, "window.loaded + ' ' + window.ready") == "1 1");
    assert!(page.document_load_complete());
    assert!(painted(&page, "Hello"));
    assert_ne!(width(&engine, &mut page, "p"), fallback, "the web font replaced the fallback");
    assert_eq!(eval(&engine, &mut page, "document.fonts.status + ' ' + [...document.fonts][0].status"), "loaded loaded");
    assert_eq!(server.requests("/late.ttf"), 1);
    if let Err(e) = engine.check_incremental(&mut page) {
        panic!("{e}");
    }
    // Again, with the font at hand: painted with it straight away.
    let page = paint(&mut engine, &origin);
    assert!(!page.resources_in_flight());
    assert!(painted(&page, "Hello"));
    assert_eq!(server.requests("/late.ttf"), 1);
}

/// A font whose server never answers holds neither the page nor, after its
/// block period, its own text, and the fonts that are here are used.
#[test]
fn a_font_that_never_answers_holds_nothing_for_long() {
    let (server, origin) = Server::start(
        "<!doctype html><style>@font-face { font-family: Icons; src: url(never.ttf) } @font-face { font-family: Text; src: url(here.ttf) } @font-face { font-family: Text; font-weight: 700; src: url(never-bold.ttf) }</style>\
         <body><p>Other text</p><p style='font: 20px Icons, sans-serif'>Icon label</p><p><span id=t style='font: 20px Text, sans-serif'>Plain words</span></p><p style='font: 700 20px Text, sans-serif'>Heavy words</p></body>"
            .into(),
    );
    let mut engine = engine(true);
    let start = Instant::now();
    let mut page = paint(&mut engine, &origin);
    assert!(start.elapsed() < Duration::from_secs(5) && painted(&page, "Other"), "the first paint waited");
    let fallback = width(&engine, &mut page, "t");
    server.release("/here.ttf");
    run_until(&engine, &mut page, |e, p| ["Icon label", "Plain words", "Heavy words"].iter().all(|t| painted(p, t)) && width(e, p, "t") != fallback);
    assert!(start.elapsed() < Duration::from_secs(20));
    assert!(page.resources_in_flight(), "the others never came");
}

#[test]
fn swap_shows_the_fallback_at_once() {
    let (server, origin) = Server::start(html("late.ttf", "swap"));
    let mut engine = engine(true);
    let mut page = paint(&mut engine, &origin);
    assert!(page.resources_in_flight());
    assert!(painted(&page, "Hello"));
    let fallback = width(&engine, &mut page, "p");
    server.release("/late.ttf");
    run_until(&engine, &mut page, |_, p| !p.resources_in_flight());
    assert_ne!(width(&engine, &mut page, "p"), fallback);
    assert_eq!(server.requests("/late.ttf"), 1);
}

#[test]
fn optional_font_arriving_late_is_not_used() {
    let (server, origin) = Server::start(html("late.ttf", "optional"));
    let mut engine = engine(true);
    let mut page = paint(&mut engine, &origin);
    let fallback = width(&engine, &mut page, "p");
    engine.finish_page_load(&mut page);
    // The block and swap periods end before the font arrives.
    run_until(&engine, &mut page, |_, p| painted(p, "Hello"));
    server.release("/late.ttf");
    run_until(&engine, &mut page, |e, p| eval(e, p, "window.loaded + ' ' + window.ready") == "1 1");
    assert_eq!(width(&engine, &mut page, "p"), fallback, "no swap after the swap period");
    assert_eq!(eval(&engine, &mut page, "[...document.fonts][0].status"), "loaded");
    assert_eq!(server.requests("/late.ttf"), 1);
}

#[test]
fn failed_font_releases_load() {
    let (server, origin) = Server::start(html("missing.ttf", "block"));
    let mut engine = engine(true);
    let mut page = paint(&mut engine, &origin);
    let fallback = width(&engine, &mut page, "p");
    engine.finish_page_load(&mut page);
    assert!(!page.document_load_complete());
    server.release("/missing.ttf");
    run_until(&engine, &mut page, |e, p| eval(e, p, "window.loaded + ' ' + window.ready") == "1 1");
    assert!(painted(&page, "Hello"), "no font to wait for: the fallback shows");
    assert_eq!(width(&engine, &mut page, "p"), fallback);
    assert_eq!(eval(&engine, &mut page, "[...document.fonts][0].status"), "error");
    assert_eq!(server.requests("/missing.ttf"), 1);
}

#[test]
fn a_slow_font_does_not_hold_back_another() {
    let (server, origin) = Server::start(
        "<!doctype html><style>@font-face { font-family: A; src: url(a.ttf); font-display: swap } @font-face { font-family: B; src: url(b.ttf); font-display: swap }</style>\
         <body><p><span id=a style='font: 20px A, sans-serif'>Hello wide world</span></p><p><span id=b style='font: 20px B, sans-serif'>Hello wide world</span></p></body>"
            .into(),
    );
    let mut engine = engine(true);
    let mut page = paint(&mut engine, &origin);
    let (a, b) = (width(&engine, &mut page, "a"), width(&engine, &mut page, "b"));
    server.release("/a.ttf");
    run_until(&engine, &mut page, |e, p| width(e, p, "a") != a);
    assert!(page.resources_in_flight(), "b is still held");
    assert_eq!(width(&engine, &mut page, "b"), b);
    server.release("/b.ttf");
    run_until(&engine, &mut page, |_, p| !p.resources_in_flight());
    assert_ne!(width(&engine, &mut page, "b"), b);
}

#[test]
fn other_loaders_still_wait_for_fonts() {
    let (server, origin) = Server::start(html("late.ttf", "swap"));
    let releaser = server.clone();
    std::thread::spawn(move || {
        releaser.wait_for_request("/late.ttf");
        // Well past the wait of a progressive loader.
        std::thread::sleep(Duration::from_millis(500));
        releaser.release("/late.ttf");
    });
    let mut engine = engine(false);
    let mut page = paint(&mut engine, &origin);
    assert!(!page.resources_in_flight());
    assert_eq!(eval(&engine, &mut page, "[...document.fonts][0].status"), "loaded");
    assert_eq!(server.requests("/late.ttf"), 1);
}

/// The shared caches let go of what no page shares with them; a sheet added
/// after that asks for its own faces, not again for those in use.
#[test]
fn faces_in_use_are_not_fetched_again() {
    for progressive in [false, true] {
        let (server, origin) = Server::start(
            "<!doctype html><style>@font-face { font-family: Fam; src: url(here.ttf) } @font-face { font-family: Fam; font-weight: 700; src: url(bold.ttf) }</style>\
             <body><p style='font-family: Fam'>Hello</p><p style='font: 700 20px Fam'>Heavy</p><p style='font-family: Other'>Else</p></body>"
                .into(),
        );
        for f in ["/here.ttf", "/bold.ttf"] {
            server.release(f);
        }
        let mut engine = engine(progressive);
        let mut page = paint(&mut engine, &origin);
        engine.finish_page_load(&mut page);
        run_until(&engine, &mut page, |_, p| !p.resources_in_flight() && p.document_load_complete());
        engine.loader.trim_caches(true);
        eval(&engine, &mut page, "const s = document.createElement('style'); s.textContent = '@font-face { font-family: Other; src: url(other.ttf) }'; document.head.append(s); ''");
        engine.relayout_only(&mut page);
        server.wait_for_request("/other.ttf");
        assert!(painted(&page, "Hello") && painted(&page, "Heavy") && !painted(&page, "Else"));
        server.release("/other.ttf");
        run_until(&engine, &mut page, |_, p| !p.resources_in_flight());
        assert_eq!(["/here.ttf", "/bold.ttf", "/other.ttf"].map(|f| server.requests(f)), [1, 1, 1], "progressive: {progressive}");
    }
}
