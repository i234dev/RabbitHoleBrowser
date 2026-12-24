//! A link's `target` selects the same browsing context when the user clicks
//! the link as when a script does.

use rabbithole_engine::{ClickAction, Engine, Modifiers, Page, Viewport};
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// What the server was asked for: (path, `Referer`).
type Seen = Arc<Mutex<Vec<(String, String)>>>;

struct Site {
    engine: Engine,
    page: Page,
    origin: String,
    seen: Seen,
    /// Navigations of the page itself, and requests for new tabs.
    top: Vec<String>,
    tabs: Vec<(String, Option<String>)>,
}

const STYLE: &str = "<!doctype html><style>body{margin:0}a{display:block;height:20px}iframe{display:block;border:0;width:300px;height:200px}</style>";

/// Links in rows of 20 px, so a click can name one by its row.
fn links(list: &[&str]) -> String {
    list.iter().map(|attributes| format!("<a {attributes}>x</a>")).collect()
}

/// Serve `pages` (path, body) and load the first one.
fn site(pages: Vec<(&'static str, String)>, aux: bool) -> Site {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let first = pages[0].0;
    let seen: Seen = Default::default();
    let log = seen.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut head = [0u8; 4096];
            let n = stream.read(&mut head).unwrap_or(0);
            let head = String::from_utf8_lossy(&head[..n]).into_owned();
            let path = head.split_whitespace().nth(1).unwrap_or_default().to_string();
            let referer = head.lines().filter_map(|l| l.split_once(':')).find(|(k, _)| k.eq_ignore_ascii_case("referer")).map_or(String::new(), |(_, v)| v.trim().to_string());
            log.lock().unwrap().push((path.clone(), referer));
            let body = pages.iter().find(|p| p.0 == path).map_or_else(|| "done".into(), |p| format!("{STYLE}{}", p.1));
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len());
        }
    });
    let mut engine = Engine::new_bundled_fonts_only();
    engine.aux_windows = aux;
    let page = engine.load(&format!("{origin}{first}"), Viewport { width: 800.0, height: 600.0 }).unwrap();
    let mut site = Site { engine, page, origin, seen, top: Vec::new(), tabs: Vec::new() };
    site.settle();
    site
}

impl Site {
    fn note(&mut self, outcome: rabbithole_engine::ScriptOutcome) {
        self.top.extend(outcome.navigation.map(|n| n.request.url.to_string()));
        self.tabs.extend(outcome.new_windows.into_iter().map(|r| (r.url.to_string(), r.referer.map(|u| u.to_string()))));
    }

    fn settle(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        let (mut quiet, mut requests) = (0, 0);
        while Instant::now() < deadline && quiet < 20 {
            let loading = self.page.frames_loading();
            let outcome = self.engine.tick(&mut self.page);
            self.engine.flush_display_list(&mut self.page);
            self.note(outcome);
            let now = self.seen.lock().unwrap().len();
            quiet = if loading || now != requests { 0 } else { quiet + 1 };
            requests = now;
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// A real click at (x, y) of the page.
    fn click(&mut self, x: f32, y: f32, m: Modifiers) {
        self.engine.pointer_down(&mut self.page, x, y, 0, m);
        let up = self.engine.pointer_up(&mut self.page, x, y, 0, m);
        match up.action {
            ClickAction::Navigate { url, new_tab: false, .. } => self.top.push(url.to_string()),
            ClickAction::Navigate { url, new_tab: true, .. } => self.tabs.push((url.to_string(), None)),
            _ => {}
        }
        self.note(up.outcome);
        self.settle();
    }

    fn row(&mut self, row: u32) {
        self.click(5.0, row as f32 * 20.0 + 10.0, Modifiers::default());
    }

    /// The `Referer` of the request for `path`, a path asked for once.
    fn loaded(&self, path: &str) -> Option<String> {
        self.seen.lock().unwrap().iter().find(|s| s.0 == path).map(|s| s.1.clone())
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.origin)
    }

    fn assert_stayed(&self) {
        assert!(self.top.is_empty() && self.tabs.is_empty(), "page: {:?}, tabs: {:?}", self.top, self.tabs);
    }
}

#[test]
fn a_link_naming_a_frame_navigates_the_frame() {
    for aux in [false, true] {
        let mut s = site(vec![("/page", format!("{}<iframe name=f></iframe>", links(&[
            "href=/hit target=f",
            "href=/quiet target=f referrerpolicy=no-referrer",
        ])))], aux);
        s.row(0);
        s.assert_stayed();
        assert_eq!(s.loaded("/hit"), Some(s.url("/page")));
        s.row(1);
        s.assert_stayed();
        assert_eq!(s.loaded("/quiet"), Some(String::new()));
    }
}

#[test]
fn a_base_target_names_the_frame_too() {
    let mut s = site(vec![("/page", format!("<base target=f>{}<iframe name=f></iframe>", links(&["href=/hit"])))], false);
    s.row(0);
    s.assert_stayed();
    assert_eq!(s.loaded("/hit"), Some(s.url("/page")));
}

#[test]
fn a_link_that_asks_for_no_opener_does_not_take_the_page_or_the_frame() {
    for rel in ["noreferrer", "noopener"] {
        let mut s = site(vec![("/page", format!("{}<iframe name=f></iframe>", links(&[&format!("href=/hit target=f rel={rel}")])))], false);
        s.row(0);
        assert_eq!((s.top.clone(), s.tabs.clone()), (Vec::new(), vec![(s.url("/hit"), None)]), "{rel}");
        assert_eq!(s.loaded("/hit"), None, "{rel}");
    }
}

#[test]
fn an_unknown_name_and_blank_ask_for_a_new_tab_and_self_does_not() {
    let mut s = site(vec![("/page", format!("{}<iframe name=f></iframe>", links(&[
        "href=/unknown target=nobody",
        "href=/blank target=_blank",
        "href=/self target=_self",
        "href=/top target=_top",
        "href=/parent target=_PARENT",
    ])))], false);
    s.row(0);
    s.row(1);
    assert_eq!(s.tabs, [(s.url("/unknown"), None), (s.url("/blank"), None)]);
    assert!(s.top.is_empty(), "{:?}", s.top);
    s.row(2);
    s.row(3);
    s.row(4);
    assert_eq!(s.top, [s.url("/self"), s.url("/top"), s.url("/parent")]);
}

#[test]
fn the_users_new_tab_takes_no_notice_of_the_target() {
    let mut s = site(vec![("/page", format!("{}<iframe name=f></iframe>", links(&["href=/hit target=f"])))], false);
    s.click(5.0, 10.0, Modifiers { ctrl: true, ..Default::default() });
    assert_eq!(s.tabs, [(s.url("/hit"), None)]);
    assert_eq!(s.loaded("/hit"), None);
}

/// The page holds `mid` at (0, 0), which holds `leaf` at (0, 0) below its own
/// links: rows 0 to 2 are the leaf's when clicked at y >= 100.
fn nested() -> Site {
    site(vec![
        ("/page", "<iframe name=mid src=/mid style='height:400px'></iframe>".into()),
        ("/mid", format!("<div style='height:100px'>{}</div><iframe name=leaf src=/leaf></iframe>", links(&["href=/to-leaf target=leaf", "href=/mid-blank target=_blank"]))),
        ("/leaf", links(&["href=/to-mid target=_parent", "href=/to-top target=_top", "href=/leaf-unknown target=nobody"])),
    ], false)
}

#[test]
fn links_in_nested_frames_reach_their_own_frames_and_ancestors() {
    let mut s = nested();
    // A frame's link naming its own child frame.
    s.row(0);
    s.assert_stayed();
    assert_eq!(s.loaded("/to-leaf"), Some(s.url("/mid")));

    let mut s = nested();
    s.click(5.0, 110.0, Modifiers::default());
    s.assert_stayed();
    assert_eq!(s.loaded("/to-mid"), Some(s.url("/leaf")));

    let mut s = nested();
    s.click(5.0, 130.0, Modifiers::default());
    assert_eq!((s.top.clone(), s.tabs.clone()), (vec![s.url("/to-top")], Vec::new()));
}

#[test]
fn a_frames_link_to_a_new_context_asks_for_a_tab_from_that_frame() {
    let mut s = nested();
    s.row(1);
    s.click(5.0, 150.0, Modifiers::default());
    assert_eq!(s.tabs, [(s.url("/mid-blank"), Some(s.url("/mid"))), (s.url("/leaf-unknown"), Some(s.url("/leaf")))]);
    assert!(s.top.is_empty(), "{:?}", s.top);
}

#[test]
fn a_sandboxed_frame_keeps_its_limits() {
    for (sandbox, top) in [("allow-same-origin", false), ("allow-same-origin allow-top-navigation", true)] {
        let mut s = site(vec![
            ("/page", format!("<iframe sandbox='{sandbox}' src=/inner></iframe>")),
            ("/inner", links(&["href=/to-top target=_top", "href=/unknown target=nobody", "href=/blank target=_blank"])),
        ], false);
        s.row(0);
        s.row(1);
        s.row(2);
        assert_eq!(s.top, if top { vec![s.url("/to-top")] } else { Vec::new() }, "{sandbox}");
        assert!(s.tabs.is_empty(), "{sandbox}: {:?}", s.tabs);
        assert_eq!((s.loaded("/to-top"), s.loaded("/unknown")), (None, None), "{sandbox}");
    }
}

#[test]
fn a_link_followed_with_scripting_off_reaches_the_named_frame() {
    let mut s = site(vec![("/page", format!("{}<iframe name=f></iframe>", links(&["href=/hit target=f"])))], false);
    s.engine.scripting = false;
    s.page = s.engine.load(&s.url("/page"), Viewport { width: 800.0, height: 600.0 }).unwrap();
    s.settle();
    s.row(0);
    s.assert_stayed();
    assert_eq!(s.loaded("/hit"), Some(s.url("/page")));
}
