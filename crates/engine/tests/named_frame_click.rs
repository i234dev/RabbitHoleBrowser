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
    site_with(pages, aux, true)
}

fn site_with(pages: Vec<(&'static str, String)>, aux: bool, scripting: bool) -> Site {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let origin = format!("http://127.0.0.1:{port}");
    // The same server under another origin, for `{other}` in a page.
    let other = format!("http://localhost:{port}");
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
            let body = pages.iter().find(|p| p.0 == path).map_or_else(|| "done".into(), |p| format!("{STYLE}{}", p.1.replace("{other}", &other)));
            let policy = if path.ends_with("?csp") { format!("Content-Security-Policy: sandbox {ALL_TOKENS}\r\n") } else { String::new() };
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n{policy}Connection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len());
        }
    });
    let mut engine = Engine::new_bundled_fonts_only();
    engine.aux_windows = aux;
    engine.scripting = scripting;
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

/// Every `allow-*` token: the document is sandboxed all the same.
const ALL_TOKENS: &str = "allow-scripts allow-same-origin allow-forms allow-popups allow-popups-to-escape-sandbox allow-modals allow-downloads allow-top-navigation";

/// A frame whose rows name the frame `content`: a link for the user (row 0),
/// one a script clicks (rows 1 and 2), `window.open` (3) and a script's form
/// submission (4).
fn menu() -> String {
    let button = "style='display:block;width:100px;height:20px;padding:0;border:0'";
    format!("{}<button {button} onclick='document.links[1].click()'>c</button><button {button} onclick=\"window.open('/open','content')\">o</button><form action=/form target=content style='margin:0'><button type=button {button} onclick='this.form.submit()'>f</button></form>",
        links(&["href=/user target=content", "href=/script target=content"]))
}

/// The ways to ask for `content`: the row to click and the path asked for.
const WAYS: [(u32, &str); 4] = [(0, "/user"), (2, "/script"), (3, "/open"), (4, "/form?")];

fn reaches_content(pages: &[(&'static str, String)], case: &str) {
    for (row, path) in WAYS {
        let mut s = site(pages.to_vec(), false);
        s.row(row);
        s.assert_stayed();
        let menu = s.seen.lock().unwrap().iter().find(|r| r.0.starts_with("/menu")).map(|r| r.0.clone()).unwrap();
        assert_eq!(s.loaded(path), Some(s.url(&menu)), "{case} {path}: {:?}", s.seen.lock().unwrap());
    }
}

#[test]
fn a_frames_link_reaches_its_sibling_in_a_frameset() {
    reaches_content(&[
        ("/page", "<frameset cols='300,*'><frame name=menu src=/menu><frame name=content src=/blank></frameset>".into()),
        ("/menu", menu()),
    ], "frameset");
}

#[test]
fn a_frames_link_reaches_the_iframe_beside_it() {
    reaches_content(&[("/page", "<iframe src=/menu></iframe><iframe name=content src=/blank></iframe>".into()), ("/menu", menu())], "iframes");
}

#[test]
fn a_frame_two_levels_down_reaches_a_frame_of_the_top() {
    reaches_content(&[
        ("/page", "<iframe src=/mid></iframe><iframe name=content src=/blank></iframe>".into()),
        ("/mid", "<iframe src=/menu></iframe>".into()),
        ("/menu", menu()),
    ], "nested");
}

#[test]
fn a_frame_reaches_a_target_inside_its_ancestors_subtree() {
    reaches_content(&[
        ("/page", "<iframe src=/menu></iframe><iframe src=/holder></iframe>".into()),
        ("/holder", "<iframe name=content src=/blank></iframe>".into()),
        ("/menu", menu()),
    ], "subtree");
}

#[test]
fn a_page_reaches_a_frame_inside_its_frame() {
    let mut s = site(vec![
        ("/page", format!("{}<iframe src=/holder></iframe>", links(&["href=/hit target=content"]))),
        ("/holder", "<iframe name=content src=/blank></iframe>".into()),
    ], false);
    s.row(0);
    s.assert_stayed();
    assert_eq!(s.loaded("/hit"), Some(s.url("/page")));
}

#[test]
fn a_frame_of_the_targets_parents_origin_reaches_it_whatever_the_target_is() {
    reaches_content(&[("/page", "<iframe src=/menu></iframe><iframe name=content src={other}/blank></iframe>".into()), ("/menu", menu())], "cross-origin target");
}

/// Neither a click nor `window.open` nor a form gets to `content`; the user's
/// click asks for a new tab instead.
fn does_not_reach_content(pages: &[(&'static str, String)], case: &str) {
    for (row, path) in WAYS {
        let mut s = site(pages.to_vec(), false);
        s.row(row);
        assert!(s.top.is_empty(), "{case} {path}: {:?}", s.top);
        if row == 0 {
            assert!(s.tabs.len() == 1 && s.tabs[0].0.ends_with(path), "{case}: {:?}", s.tabs);
            assert_eq!(s.loaded(path), None, "{case}");
        }
        let content = s.engine.eval_in_page(&mut s.page, "document.getElementsByName('content')[0].contentDocument.location.pathname");
        assert_eq!(content, "'/blank'", "{case} {path}");
    }
}

#[test]
fn a_sandboxed_frame_does_not_reach_its_sibling_whatever_it_is_allowed() {
    let sandboxed = |src: &str| format!("<iframe sandbox='{ALL_TOKENS}' src={src}></iframe><iframe name=content src=/blank></iframe>");
    does_not_reach_content(&[("/page", sandboxed("/menu")), ("/menu", menu())], "sandbox attribute");
    does_not_reach_content(&[("/page", sandboxed("/mid")), ("/mid", "<iframe src=/menu></iframe>".into()), ("/menu", menu())], "inherited");
    does_not_reach_content(&[("/page", "<iframe src=/menu?csp></iframe><iframe name=content src=/blank></iframe>".into()), ("/menu?csp", menu())], "CSP");
}

#[test]
fn a_frame_of_another_origin_does_not_reach_its_sibling() {
    does_not_reach_content(&[("/page", "<iframe src={other}/menu></iframe><iframe name=content src=/blank></iframe>".into()), ("/menu", menu())], "cross-origin");
}

#[test]
fn a_sandboxed_frame_still_reaches_itself_and_its_own_frames() {
    let mut s = site(vec![
        ("/page", format!("<iframe name=own sandbox='{ALL_TOKENS}' src=/inner></iframe>")),
        ("/inner", format!("<div style='height:100px'>{}</div><iframe name=leaf src=/blank></iframe>", links(&["href=/to-leaf target=leaf", "href=/to-self target=own"]))),
    ], false);
    s.row(0);
    s.row(1);
    s.assert_stayed();
    assert_eq!((s.loaded("/to-leaf"), s.loaded("/to-self")), (Some(s.url("/inner")), Some(s.url("/inner"))));
}

/// A frame that asks to navigate `_top` or `_parent`, as the fragment says
/// (`way:target`): at once by itself with a trailing `!`, else when its
/// button is pressed.
const ASKS: &str = r#"<button style="display:block;width:100px;height:20px" onclick="go()">go</button>
<a href=/x>x</a><form action=/x></form><form action=/x target=_self><button></button></form>
<script>
function go() {
    const [way, target] = location.hash.slice(1).replace('!', '').split(':');
    const above = () => target === '_top' ? top : parent;
    const link = document.links[0], form = document.forms[0], other = document.forms[1];
    if (way === 'link') { link.target = target; link.click(); }
    if (way === 'open') window.open('/x', target);
    if (way === 'form') { form.target = target; form.submit(); }
    if (way === 'formtarget') { const b = other.querySelector('button'); b.formTarget = target; other.requestSubmit(b); }
    if (way === 'href') above().location.href = new URL('/x', location.href).href;
    if (way === 'location') above().location = new URL('/x', location.href).href;
    if (way === 'assign') above().location.assign(new URL('/x', location.href).href);
    if (way === 'replace') above().location.replace(new URL('/x', location.href).href);
}
if (location.hash.endsWith('!')) setTimeout(go, 30);
</script>"#;

const SAME_ORIGIN_WAYS: [&str; 8] = ["link", "open", "form", "formtarget", "href", "location", "assign", "replace"];

/// Whether `way` got to `target` from a frame with `attributes`, one level
/// down or `nested` two, asking by itself or on the user's click.
fn navigates(attributes: &str, src: &str, way: &str, target: &str, user: bool, nested: bool) -> bool {
    let frame = format!("<iframe {attributes} src={src}#{way}:{target}{}></iframe>", if user { "" } else { "!" });
    let mut s = if nested {
        site(vec![("/page", "<iframe src=/mid></iframe>".into()), ("/mid", frame), ("/child", ASKS.into())], false)
    } else {
        site(vec![("/page", frame), ("/child", ASKS.into())], false)
    };
    if user {
        s.click(5.0, 10.0, Modifiers::default());
    } else {
        std::thread::sleep(Duration::from_millis(60));
        s.settle();
    }
    let asked = s.seen.lock().unwrap().iter().any(|r| r.0.starts_with("/x"));
    !s.top.is_empty() || asked
}

#[test]
fn a_sandboxed_frame_navigates_the_top_only_as_its_sandbox_allows() {
    let base = "allow-scripts allow-forms allow-same-origin";
    for (extra, unasked, clicked) in [("", false, false), ("allow-top-navigation", true, true), ("allow-top-navigation-by-user-activation", false, true)] {
        let sandbox = format!("sandbox='{base} {extra}'");
        for way in SAME_ORIGIN_WAYS {
            for target in ["_top", "_parent"] {
                assert_eq!(navigates(&sandbox, "/child", way, target, false, false), unasked, "{extra} {way} {target} by script");
                assert_eq!(navigates(&sandbox, "/child", way, target, true, false), clicked, "{extra} {way} {target} on a click");
            }
        }
    }
}

#[test]
fn a_sandboxed_frame_does_not_navigate_a_parent_below_the_top() {
    let sandbox = "sandbox='allow-scripts allow-forms allow-same-origin allow-top-navigation'";
    for way in SAME_ORIGIN_WAYS {
        assert!(!navigates(sandbox, "/child", way, "_parent", false, true), "{way}");
        assert!(navigates(sandbox, "/child", way, "_top", false, true), "{way}");
    }
}

#[test]
fn a_frame_without_a_sandbox_navigates_above_itself_as_before() {
    for way in ["link", "open", "form", "formtarget", "href", "location", "replace"] {
        for nested in [false, true] {
            assert!(navigates("", "{other}/child", way, "_top", false, nested), "{way} {nested}");
            assert!(navigates("", "{other}/child", way, "_parent", false, nested), "{way} {nested}");
        }
    }
}

/// The user's click is a press where no script records it: in a sandbox
/// without scripts, and with scripting off altogether.
#[test]
fn a_click_is_a_press_in_a_document_without_scripts() {
    for scripting in [true, false] {
        for row in 0..2 {
            let mut s = site_with(vec![
                ("/page", "<iframe sandbox='allow-forms allow-top-navigation-by-user-activation' src=/child></iframe>".into()),
                ("/child", format!("{}<form action=/sent target=_top style='margin:0'><button style='display:block;width:100px;height:20px'>f</button></form>",
                    links(&["href=/x target=_top"]))),
            ], false, scripting);
            s.row(row);
            assert!(s.top.len() == 1, "scripting {scripting}, row {row}: {:?}", s.top);
        }
    }
}

/// Another document's script clicking is no press; the user's click is.
#[test]
fn a_click_by_a_script_is_no_press() {
    let mut s = site(vec![
        ("/page", "<iframe sandbox='allow-same-origin allow-top-navigation-by-user-activation' src=/child></iframe><script>var clicks = () => { const d = frames[0].document; d.links[0].click(); d.forms[0].requestSubmit() }</script>".into()),
        ("/child", "<a href=/x target=_top>x</a><form action=/sent target=_top></form>".into()),
    ], false);
    s.engine.eval_in_page(&mut s.page, "clicks()");
    s.settle();
    assert!(s.top.is_empty(), "{:?}", s.top);
    s.row(0);
    assert_eq!(s.top, [s.url("/x")]);
}
