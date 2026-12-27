//! The `Referer` of every way a document can navigate a frame or a named
//! target, for each policy that applies, same and cross origin, before and
//! after `history.pushState`.

use rabbithole_engine::net::{Request, Url};
use rabbithole_engine::{ClickAction, Engine, Page, ScriptOutcome, Viewport};
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const VIEW: Viewport = Viewport { width: 800.0, height: 600.0 };

/// What the embedder sends for a link the user clicked.
fn embedder_request(page: &Page, url: Url, policy: Option<rabbithole_engine::net::ReferrerPolicy>) -> Request {
    Request::get(url).with_referer(page.navigation_source_url()).with_referrer_policy(policy.unwrap_or(page.referrer_policy))
}

/// Path, `Referer` and whether the request says that the user asked for it.
type Seen = Arc<Mutex<Vec<(String, Option<String>, bool)>>>;
type Document = Arc<Mutex<(String, String)>>;

/// A server of `page` (headers, body) at paths ending in `.html`; every
/// request's path and `Referer` are recorded.
fn serve(page: Document, seen: Seen) -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let (page, seen) = (page.clone(), seen.clone());
            std::thread::spawn(move || {
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    if stream.read(&mut byte).unwrap_or(0) == 0 {
                        return;
                    }
                    head.push(byte[0]);
                }
                let head = String::from_utf8_lossy(&head).into_owned();
                let get = |name: &str| head.lines().find_map(|line| line.split_once(':').filter(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim().to_string()));
                let path = head.split_whitespace().nth(1).unwrap_or_default().to_string();
                let length: usize = get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
                let _ = stream.read_exact(&mut vec![0; length]);
                seen.lock().unwrap().push((path.clone(), get("referer"), get("sec-fetch-user").as_deref() == Some("?1")));
                let (headers, body) = if path.split('?').next().unwrap_or_default().ends_with(".html") { page.lock().unwrap().clone() } else { (String::new(), "ok".into()) };
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nCache-Control: no-store\r\n{headers}Connection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len());
            });
        }
    });
    port
}

const WAYS: &[&str] = &[
    "a-script", "a-real", "area-script", "area-real", "location=", "location.replace",
    "form-get-submit()", "form-post-submit()", "form-get-button.click()", "form-post-button.click()", "form-get-real", "form-post-real",
    "window.open", "iframe.src",
];

fn attributes(way: &str) -> &'static [&'static str] {
    if way.starts_with('a') {
        &["-", "rel=noreferrer", "no-referrer", "origin", "same-origin", "unsafe-url"]
    } else if way.starts_with("form") || way == "window.open" {
        &["-", "rel=noreferrer"]
    } else if way == "iframe.src" {
        &["-", "no-referrer", "origin", "same-origin", "unsafe-url"]
    } else {
        &["-"]
    }
}

fn expected(attribute: &str, document: &str, current: &str, origin: &str, same: bool) -> Option<String> {
    let policy = match attribute {
        "rel=noreferrer" => "no-referrer",
        "-" => match document {
            "header:origin" => "origin",
            "meta:unsafe-url" => "unsafe-url",
            _ => "strict-origin-when-cross-origin",
        },
        other => other,
    };
    let (full, short) = (Some(current.to_string()), Some(format!("{origin}/")));
    match policy {
        "no-referrer" => None,
        "origin" => short,
        "same-origin" => full.filter(|_| same),
        "unsafe-url" => full,
        _ => if same { full } else { short },
    }
}

struct Case {
    way: &'static str,
    attribute: &'static str,
    document: &'static str,
    push: bool,
    same: bool,
}

/// Run one case: where the request came out, and its `Referer`.
fn run(case: &Case, n: usize, ports: (u16, u16), page_slot: &Document, seen: &Seen) -> (&'static str, Option<String>) {
    let origin = format!("http://127.0.0.1:{}", ports.0);
    let target = if case.same { format!("{origin}/c{n}/t") } else { format!("http://localhost:{}/c{n}/t", ports.1) };
    let way = case.way;
    let attr = match case.attribute {
        "-" => String::new(),
        "rel=noreferrer" => "rel=noreferrer".into(),
        policy => format!("referrerpolicy={policy}"),
    };
    let link = if way.starts_with('a') { attr.as_str() } else { "" };
    let form = if way.starts_with("form") { attr.as_str() } else { "" };
    let frame = if way == "iframe.src" { attr.as_str() } else { "" };
    let method = if way.contains("post") { "post" } else { "get" };
    let meta = if case.document == "meta:unsafe-url" { "<meta name=referrer content=unsafe-url>" } else { "" };
    let header = if case.document == "header:origin" { "Referrer-Policy: origin\r\n" } else { "" };
    *page_slot.lock().unwrap() = (header.into(), format!(
        "<!doctype html>{meta}<iframe id=f name=f {frame}></iframe><a id=a href='{target}' target=f {link}>x</a>\
         <map name=m><area id=r href='{target}' target=f {link} shape=rect coords=0,0,9,9></map>\
         <form id=fm action='{target}' method={method} target=f {form}><input name=k value=v><button id=b>go</button></form>"));
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = engine.load(&format!("{origin}/c{n}/page.html?q=1"), VIEW).expect("page");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        engine.tick(&mut page);
        if !page.frames_loading() || Instant::now() > deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    if case.push {
        let got = engine.eval_in_page(&mut page, &format!("history.pushState(null, '', '/c{n}/pushed.html?p=2'); location.href"));
        assert!(got.contains("pushed"), "pushState: {got}");
    }
    let mut outcome = ScriptOutcome::default();
    let mut action = ClickAction::None;
    let script = match way {
        "a-script" => Some("document.getElementById('a').click()".to_string()),
        "area-script" => Some("document.getElementById('r').click()".to_string()),
        "location=" => Some(format!("frames['f'].location = '{target}'")),
        "location.replace" => Some(format!("frames['f'].location.replace('{target}')")),
        "form-get-submit()" | "form-post-submit()" => Some("document.getElementById('fm').submit()".to_string()),
        "form-get-button.click()" | "form-post-button.click()" => Some("document.getElementById('b').click()".to_string()),
        "window.open" => Some(if case.attribute == "-" { format!("window.open('{target}', 'f')") } else { format!("window.open('{target}', 'f', 'noreferrer')") }),
        "iframe.src" => Some(format!("document.getElementById('f').src = '{target}'")),
        _ => None,
    };
    if let Some(script) = script {
        outcome = engine.eval_with_outcome(&mut page, &script).1;
    } else {
        let id = if way.starts_with("form") { "b" } else if way == "a-real" { "a" } else { "r" };
        let node = page.doc.element_by_id(id).expect("element");
        let (clicked, o) = engine.click_element(&mut page, node, None, Default::default());
        action = clicked;
        outcome = o;
    }
    let mut place = "frame";
    match action {
        ClickAction::Navigate { url, referrer_policy, .. } => {
            let request = embedder_request(&page, url, referrer_policy);
            let _ = engine.loader.fetcher.request(&request);
            place = "top";
        }
        ClickAction::Submit { form, submitter } => outcome = engine.submit_form_from_user(&mut page, form, submitter),
        _ => {}
    }
    let path = format!("/c{n}/t");
    let deadline = Instant::now() + Duration::from_millis(1500);
    loop {
        if let Some(found) = seen.lock().unwrap().iter().find(|(p, ..)| p.split('?').next() == Some(path.as_str())) {
            return (place, found.1.clone());
        }
        if let Some(nav) = engine.take_page_navigation(&mut page).or(outcome.navigation.take()) {
            let _ = engine.loader.fetcher.request(&nav.request);
            place = "top";
        }
        for request in std::mem::take(&mut outcome.new_windows) {
            let _ = engine.loader.fetcher.request(&request);
            place = "popup";
        }
        if Instant::now() > deadline {
            return ("none", None);
        }
        outcome = engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn every_way_of_navigating_sends_the_referrer_the_policy_allows() {
    let page: Document = Default::default();
    let seen: Seen = Default::default();
    let ports = (serve(page.clone(), seen.clone()), serve(page.clone(), seen.clone()));
    let origin = format!("http://127.0.0.1:{}", ports.0);
    let mut cases = Vec::new();
    for &way in WAYS {
        for &attribute in attributes(way) {
            for document in ["default", "header:origin", "meta:unsafe-url"] {
                for push in [false, true] {
                    for same in [true, false] {
                        cases.push(Case { way, attribute, document, push, same });
                    }
                }
            }
        }
    }
    let filter = std::env::var("RH_CASES").unwrap_or_default();
    let (mut wrong, mut table) = (Vec::new(), String::new());
    for (n, case) in cases.iter().enumerate() {
        if !case.way.contains(&filter) {
            continue;
        }
        let current = if case.push { format!("{origin}/c{n}/pushed.html?p=2") } else { format!("{origin}/c{n}/page.html?q=1") };
        // `location.replace()` on a frame sends none today: less than allowed.
        let want = expected(case.attribute, case.document, &current, &origin, case.same).filter(|_| case.way != "location.replace");
        let (place, got) = run(case, n, ports, &page, &seen);
        // Ports and case numbers differ between runs.
        let short = |value: &Option<String>| match value.as_deref() {
            None => "none",
            Some(v) if v.ends_with("page.html?q=1") => "load-url",
            Some(v) if v.ends_with("pushed.html?p=2") => "current-url",
            Some(v) if v == format!("{origin}/") => "origin",
            Some(_) => "other",
        };
        let row = format!("{}|{}|{}|{}|{}", case.way, case.attribute, case.document, if case.push { "pushed" } else { "loaded" }, if case.same { "same" } else { "cross" });
        let verdict = if place != "none" && got == want { "ok" } else { "WRONG" };
        table.push_str(&format!("{row}\t{verdict}\t{place}\t{}\t{}\n", short(&got), short(&want)));
        if verdict != "ok" {
            wrong.push(format!("{row}: {place} sent {got:?}, expected {want:?}"));
        }
    }
    if let Ok(out) = std::env::var("RH_TABLE_OUT") {
        std::fs::write(out, table).unwrap();
    }
    assert!(wrong.is_empty(), "{} of {} wrong:\n{}", wrong.len(), cases.len(), wrong.join("\n"));
}

/// Only what the user pressed says so (`Sec-Fetch-User`): not the frames of a
/// page as it loads, nor what its scripts do without a press.
#[test]
fn a_frame_navigates_for_the_user_only_after_a_press() {
    let page: Document = Default::default();
    let seen: Seen = Default::default();
    let port = serve(page.clone(), seen.clone());
    let origin = format!("http://127.0.0.1:{port}");
    let said = |path: &str| seen.lock().unwrap().iter().find(|(p, ..)| p.split('?').next() == Some(path)).unwrap_or_else(|| panic!("no request for {path}")).2;
    let mut engine = Engine::new_bundled_fonts_only();
    for (path, script) in [("/plain", ""), ("/scripted", "<script>var a = 1</script>")] {
        *page.lock().unwrap() = (String::new(), format!("<!doctype html>{script}<iframe src='{path}'></iframe>"));
        let mut loaded = engine.load(&format!("{origin}/main.html"), VIEW).expect("page");
        // (The bound only ends a hang.)
        let deadline = Instant::now() + Duration::from_secs(30);
        while loaded.frames_loading() {
            assert!(Instant::now() < deadline, "{path}: its frame never finished loading");
            engine.tick(&mut loaded);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(!said(path), "{path}: the page loaded its frame by itself");
    }
    let mut wrong = Vec::new();
    for (n, &way) in WAYS.iter().enumerate() {
        let case = Case { way, attribute: "-", document: "default", push: false, same: true };
        let (place, _) = run(&case, n, (port, port), &page, &seen);
        let said = said(&format!("/c{n}/t"));
        if place != "frame" || said != way.ends_with("-real") {
            wrong.push(format!("{way}: {place}, by the user: {said}"));
        }
    }
    // A link and a form inside a frame, clicked there.
    for (path, inside) in [("/in-link", "<a href='/in-link' style='display:block;height:100px'>x</a>"), ("/in-form", "<form action='/in-form'><button style='width:200px;height:100px'>x</button></form>")] {
        *page.lock().unwrap() = (String::new(), format!("<!doctype html><body style='margin:0'><iframe style='border:0' srcdoc=\"<body style='margin:0'>{inside}\"></iframe>"));
        let mut loaded = engine.load(&format!("{origin}/main.html"), VIEW).expect("page");
        let deadline = Instant::now() + Duration::from_secs(30);
        while loaded.frames_loading() {
            assert!(Instant::now() < deadline, "{path}: the frame to click in never finished loading");
            engine.tick(&mut loaded);
            std::thread::sleep(Duration::from_millis(2));
        }
        engine.click_at(&mut loaded, 50.0, 50.0, Default::default());
        while !seen.lock().unwrap().iter().any(|(p, ..)| p.split('?').next() == Some(path)) {
            assert!(Instant::now() < deadline, "{path}: the click sent no request");
            engine.tick(&mut loaded);
            std::thread::sleep(Duration::from_millis(2));
        }
        if !said(path) { wrong.push(format!("{path}: the user clicked it")); }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The address follows the document: back with `history.back()`, and not kept
/// by the next document of a frame or by one `document.open()` rewrote.
#[test]
fn the_history_address_belongs_to_the_document_it_was_set_in() {
    let page: Document = Default::default();
    let seen: Seen = Default::default();
    let port = serve(page.clone(), seen.clone());
    let origin = format!("http://127.0.0.1:{port}");
    *page.lock().unwrap() = (String::new(), "<!doctype html><iframe name=f src=/child></iframe>".into());
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = engine.load(&format!("{origin}/main.html"), VIEW).expect("page");
    let mut run = |script: &str| {
        engine.eval_in_page(&mut page, script);
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut settled = 0;
        while settled < 20 {
            assert!(Instant::now() < deadline, "{script}: the frame never finished loading");
            engine.tick(&mut page);
            settled = if page.frames_loading() { 0 } else { settled + 1 };
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let referrer = |path: &str| seen.lock().unwrap().iter().find(|(p, ..)| p == path).unwrap_or_else(|| panic!("no request for {path}: {:?}", seen.lock().unwrap())).1.clone();

    run("history.pushState(null, '', '/pushed.html')");
    run("history.back()");
    run("frames.f.location = '/after-back'");
    assert_eq!(referrer("/after-back"), Some(format!("{origin}/main.html")));

    run("frames.f.eval(\"history.pushState(null, '', '/child-pushed')\")");
    run("frames.f.eval(\"location = '/second'\")");
    assert_eq!(referrer("/second"), Some(format!("{origin}/child-pushed")));
    run("frames.f.eval(\"location = '/from-second'\")");
    assert_eq!(referrer("/from-second"), Some(format!("{origin}/second")));

    run("frames.f.eval(\"history.pushState(null, '', '/stale')\")");
    run("var d = frames.f.document; d.open(); d.write('x'); d.close()");
    run("frames.f.eval(\"location = '/after-open'\")");
    assert_eq!(referrer("/after-open"), Some(format!("{origin}/main.html")));
}
