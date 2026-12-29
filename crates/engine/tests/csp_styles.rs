//! Content Security Policy `style-src` for `<style>` elements and `style`
//! attributes, and Subresource Integrity for stylesheet links.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn load(html: &str) -> (Engine, Page) {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    let page = e.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 1000.0, height: 600.0 });
    (e, page)
}

fn eval(e: &Engine, page: &mut Page, js: &str) -> String {
    e.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

const READ: &str = "var cs = getComputedStyle(document.getElementById('a')); cs.marginLeft + '|' + cs.color";

#[test]
fn style_src_self_refuses_inline_styles_and_attributes() {
    let (e, mut page) = load(
        "<!doctype html><meta http-equiv=Content-Security-Policy content=\"style-src 'self'\"><style>#a{margin-left:2px}</style><div id=a style=\"color:red\">x</div>",
    );
    assert_eq!(eval(&e, &mut page, READ), "0px|rgb(0, 0, 0)");
    // The attribute stays in the DOM; CSSOM writes unblock it.
    assert_eq!(eval(&e, &mut page, "var a = document.getElementById('a'); a.getAttribute('style') + '|' + a.style.length"), "color:red|0");
    assert_eq!(eval(&e, &mut page, "a.style.color = 'blue'; getComputedStyle(a).color"), "rgb(0, 0, 255)");
}

#[test]
fn style_src_unsafe_inline_applies_inline_styles_and_attributes() {
    let (e, mut page) = load(
        "<!doctype html><meta http-equiv=Content-Security-Policy content=\"style-src 'unsafe-inline'\"><style>#a{margin-left:2px}</style><div id=a style=\"color:red\">x</div>",
    );
    assert_eq!(eval(&e, &mut page, READ), "2px|rgb(255, 0, 0)");
}

#[test]
fn style_element_nonce_and_stylesheet_integrity() {
    let (e, mut page) = load(
        "<!doctype html><meta http-equiv=Content-Security-Policy content=\"style-src 'nonce-n1'\"><style nonce=n1>#a{margin-left:2px}</style><style nonce=zz>#a{padding-left:9px}</style><div id=a>x</div>",
    );
    assert_eq!(eval(&e, &mut page, "var cs = getComputedStyle(document.getElementById('a')); cs.marginLeft + '|' + cs.paddingLeft"), "2px|0px");

    let css = "data:text/css,%23a%7Bmargin-left%3A5px%7D";
    let good = "sha256-hCcWF+6IARHcyvDT/MbbhQia3cOy+lVv5Yb01U/c2pA=";
    for (integrity, expected) in [(good, "5px"), ("sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=", "0px"), ("", "5px"), ("unknown-abc", "5px")] {
        let (e, mut page) = load(&format!("<!doctype html><link rel=stylesheet href=\"{css}\" integrity=\"{integrity}\"><div id=a>x</div>"));
        assert_eq!(eval(&e, &mut page, "getComputedStyle(document.getElementById('a')).marginLeft"), expected, "integrity={integrity:?}");
    }
}

/// The paths a server was asked for.
type Asked = std::sync::Arc<std::sync::Mutex<Vec<String>>>;

/// Serves `body(path)` as (header lines, content), and says what it was asked for.
fn serve(body: impl Fn(&str) -> (String, String) + Send + Sync + 'static) -> (String, Asked) {
    use std::io::{BufRead, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (asked, body) = (Asked::default(), std::sync::Arc::new(body));
    let seen = asked.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let (seen, body) = (seen.clone(), body.clone());
            std::thread::spawn(move || {
                let mut lines = std::io::BufReader::new(stream.try_clone().unwrap()).lines();
                let Some(Ok(first)) = lines.next() else { return };
                while lines.next().is_some_and(|line| line.is_ok_and(|line| !line.is_empty())) {}
                let path = first.split(' ').nth(1).unwrap_or("").to_string();
                seen.lock().unwrap().push(path.clone());
                let (head, content) = body(&path);
                let status = if head.contains("Location:") { "302 Found" } else { "200 OK" };
                let _ = write!(stream, "HTTP/1.1 {status}\r\n{head}Content-Length: {}\r\nConnection: close\r\n\r\n{content}", content.len());
            });
        }
    });
    (origin, asked)
}

/// A server of sheets, another one, and what that one was asked for. All of
/// the sheets lead to `/leaf.css` of the other one.
fn two_servers() -> (String, String, Asked) {
    const CSS: &str = "Content-Type: text/css\r\n";
    let (other, asked) = serve(|_| (CSS.into(), "#a{margin-left:5px}".into()));
    let leaf = format!("{other}/leaf.css");
    let first = format!("<!doctype html><style>@import '{leaf}';</style><link rel=stylesheet href=outer.css><link rel=stylesheet href='{leaf}'><img src='{other}/a.png'><div id=a>x</div>");
    let (own, _) = serve(move |path| match path {
        "/free.html" => ("Content-Type: text/html\r\n".into(), first.clone()),
        "/header.html" => ("Content-Type: text/html\r\nContent-Security-Policy: style-src 'self' 'unsafe-inline'; img-src 'self'\r\n".into(), first.clone()),
        "/far.css" => (format!("Location: {leaf}\r\n"), String::new()),
        "/middle.css" => (CSS.into(), format!("@import '{leaf}';")),
        "/outer.css" => (CSS.into(), "@import 'middle.css';".into()),
        "/report.html" => ("Content-Type: text/html\r\nContent-Security-Policy-Report-Only: style-src 'self' 'unsafe-inline'\r\n".into(), "<!doctype html><div id=a>x</div>".into()),
        _ => (CSS.into(), String::new()),
    });
    (own, other, asked)
}

fn engine() -> Engine {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    e
}

fn open(e: &mut Engine, own: &str, policy: &str, head: &str) -> Page {
    let meta = if policy.is_empty() { String::new() } else { format!("<meta http-equiv=Content-Security-Policy content=\"{policy}\">") };
    let url = Url::parse_absolute(&format!("{own}/page.html")).unwrap();
    e.load_html(&format!("<!doctype html>{meta}{head}<div id=a>x</div>"), url, Viewport { width: 1000.0, height: 600.0 })
}

const LEFT: &str = "getComputedStyle(document.getElementById('a')).marginLeft";

/// The ways to `/leaf.css` of `other`, and whether a redirect is the last step.
fn ways(other: &str) -> [(String, bool); 6] {
    [
        (format!("<style nonce=n>@import '{other}/leaf.css';</style>"), false),
        ("<style nonce=n>@import 'outer.css';</style>".into(), false),
        ("<link rel=stylesheet href=middle.css>".into(), false),
        ("<link rel=stylesheet href=outer.css>".into(), false),
        ("<style nonce=n>@import 'far.css';</style>".into(), true),
        ("<link rel=stylesheet href=far.css>".into(), true),
    ]
}

#[test]
fn imported_sheets_come_from_the_style_sources_of_the_document() {
    let (own, other, _) = two_servers();
    for (head, redirected) in ways(&other) {
        // The same engine: what a page may use does not depend on what another one kept.
        let mut e = engine();
        for (policy, applies) in [
            (String::new(), true),
            ("style-src 'self' 'unsafe-inline'".into(), false),
            ("style-src 'self' 'nonce-n'".into(), false),
            (format!("style-src 'self' 'unsafe-inline' {other}"), true),
            // A path counts, but not after a redirect.
            (format!("style-src 'self' 'unsafe-inline' {other}/leaf.css"), true),
            (format!("style-src 'self' 'unsafe-inline' {other}/none.css"), redirected),
            ("default-src 'self' 'unsafe-inline'".into(), false),
        ] {
            let mut page = open(&mut e, &own, &policy, &head);
            assert_eq!(eval(&e, &mut page, LEFT), if applies { "5px" } else { "0px" }, "{policy}: {head}");
        }
    }
}

#[test]
fn a_sheet_added_later_imports_from_the_style_sources_only() {
    let (own, other, asked) = two_servers();
    for progressive in [false, true] {
        for (head, _) in ways(&other).into_iter().filter(|(_, redirected)| !redirected) {
            for (policy, applies) in [("style-src 'self' 'unsafe-inline'", false), ("", true)] {
                let mut e = engine();
                e.loader.defer_scripts = progressive;
                let mut page = open(&mut e, &own, policy, "");
                asked.lock().unwrap().clear();
                eval(&e, &mut page, &format!("document.head.insertAdjacentHTML('beforeend', `{head}`)"));
                let name = format!("progressive {progressive}: {policy}: {head}");
                // Until the last sheet applies, or its last parent has been here for a while.
                let end = std::time::Instant::now() + std::time::Duration::from_millis(if applies { 10_000 } else { 300 });
                while std::time::Instant::now() < end && !(applies && eval(&e, &mut page, LEFT) == "5px") {
                    e.tick(&mut page);
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                assert_eq!(eval(&e, &mut page, LEFT), if applies { "5px" } else { "0px" }, "{name}");
                assert_eq!(!asked.lock().unwrap().is_empty(), applies, "{name}: asked for");
            }
        }
    }
}

#[test]
fn an_import_out_of_the_style_sources_is_reported_at_its_element() {
    let (own, other, _) = two_servers();
    for report_only in [false, true] {
        for (head, redirected) in ways(&other) {
            let mut e = engine();
            let mut page = if report_only {
                e.load(&format!("{own}/report.html"), Viewport { width: 1000.0, height: 600.0 }).unwrap()
            } else {
                open(&mut e, &own, "style-src 'self' 'unsafe-inline'", "")
            };
            eval(&e, &mut page, &format!(
                "window.told = []; document.addEventListener('securitypolicyviolation', v => told.push([v.target.localName, v.effectiveDirective, v.disposition, v.blockedURI].join(' '))); document.head.insertAdjacentHTML('beforeend', `{head}`)"
            ));
            e.settle_for_snapshot(&mut page, std::time::Duration::from_millis(300));
            // A redirected request is named by where it started.
            let blocked = if redirected { format!("{own}/far.css") } else { format!("{other}/leaf.css") };
            let element = if head.starts_with("<link") { "link" } else { "style" };
            let disposition = if report_only { "report" } else { "enforce" };
            assert_eq!(eval(&e, &mut page, "told.join()"), format!("{element} style-src-elem {disposition} {blocked}"), "{head}");
            assert_eq!(eval(&e, &mut page, LEFT), if report_only { "5px" } else { "0px" }, "report only {report_only}: {head}");
        }
    }
}

#[test]
fn the_first_load_asks_for_nothing_out_of_the_sources_of_the_document() {
    let (own, other, asked) = two_servers();
    // What the other server is asked for: until all of `wanted` was, or for a while.
    let count = |e: &Engine, page: &mut Page, wanted: &[&str]| {
        for _ in 0..if wanted.is_empty() { 2 } else { 100 } {
            e.settle_for_snapshot(page, std::time::Duration::from_millis(100));
            let asked = asked.lock().unwrap();
            if !wanted.is_empty() && wanted.iter().all(|w| asked.iter().any(|p| p == w)) {
                break;
            }
        }
        std::mem::take(&mut *asked.lock().unwrap())
    };
    for progressive in [false, true] {
        let engine = || {
            let mut e = engine();
            e.loader.defer_scripts = progressive;
            e
        };
        // The policy of the response.
        for (path, free) in [("free", true), ("header", false)] {
            let mut e = engine();
            let mut page = e.load(&format!("{own}/{path}.html"), Viewport { width: 1000.0, height: 600.0 }).unwrap();
            let seen = count(&e, &mut page, if free { &["/leaf.css", "/a.png"] } else { &[] });
            assert_eq!((seen.iter().any(|p| p == "/leaf.css"), seen.iter().any(|p| p == "/a.png")), (free, free), "progressive {progressive}: {path}: {seen:?}");
            assert_eq!(eval(&e, &mut page, LEFT), if free { "5px" } else { "0px" }, "{path}");
        }
        for (policy, free) in [("", true), ("style-src 'self' 'unsafe-inline'; img-src 'self'", false)] {
            for (head, _) in ways(&other).into_iter().filter(|(_, redirected)| !redirected) {
                // That of the document itself, and that of the page a frame's document is part of.
                let frame = format!("<iframe srcdoc=\"{head}<div id=a>x</div>\"></iframe>");
                for head in [&head, &frame] {
                    let mut e = engine();
                    let mut page = open(&mut e, &own, policy, head);
                    let seen = count(&e, &mut page, if free { &["/leaf.css"] } else { &[] });
                    assert_eq!(!seen.is_empty(), free, "progressive {progressive}: {policy}: {head}: {seen:?}");
                }
            }
        }
    }
}
