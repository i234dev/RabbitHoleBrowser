//! A busy page while it loads (web fonts arriving one after another, CSSOM
//! and constructed sheets, `<style>` and `<link>` elements appended and
//! edited, observers reading layout, a steady stream of DOM mutations) must
//! keep its style engine: a dropped engine makes the next flush restyle the
//! whole document.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// path → (content type, body, gated: answered only once the gate opens)
type Routes = HashMap<String, (String, Vec<u8>, bool)>;

/// Holds back the answers of gated routes until opened (so tests check
/// what happens while a request is pending without relying on timing).
#[derive(Clone, Default)]
#[allow(dead_code)]
struct Gate(Arc<(Mutex<bool>, Condvar)>);

impl Gate {
    fn open(&self) {
        let (open, changed) = self.0.as_ref();
        *open.lock().unwrap() = true;
        changed.notify_all();
    }

    fn wait(&self) -> bool {
        let (open, changed) = self.0.as_ref();
        let (open, _) = changed
            .wait_timeout_while(open.lock().unwrap(), Duration::from_secs(30), |open| !*open)
            .unwrap();
        *open
    }
}

/// A loopback HTTP server answering each request on its own thread.
fn serve(routes: Routes) -> (String, Gate) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let routes = Arc::new(routes);
    let gate = Gate::default();
    let held = gate.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let routes = routes.clone();
            let gate = held.clone();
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
                let path = first.split_whitespace().nth(1).unwrap_or("/").split('?').next().unwrap().to_string();
                let (status, mime, body, gated) = match routes.get(&path) {
                    Some((m, b, g)) => (200, m.as_str(), b.as_slice(), *g),
                    None => (404, "text/plain", &b"not found"[..], false),
                };
                if gated && !gate.wait() {
                    return;
                }
                let _ = write!(stream, "HTTP/1.1 {status} OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(body);
            });
        }
    });
    (origin, gate)
}

fn route(routes: &mut Routes, path: &str, mime: &str, body: impl Into<Vec<u8>>, gated: bool) {
    routes.insert(path.into(), (mime.into(), body.into(), gated));
}

fn open(origin: &str) -> (Engine, Page) {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.loader.load_images = false;
    let vp = Viewport { width: 800.0, height: 600.0 };
    let url = Url::parse(&format!("{origin}/")).unwrap();
    let loaded = engine.loader.load(&url.to_string(), vp).expect("page loads");
    let page = engine.build_page(loaded, vp);
    (engine, page)
}

fn eval(engine: &Engine, page: &mut Page, js: &str) -> String {
    engine.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

fn busy_site() -> String {
    let mut routes = Routes::new();
    route(&mut routes, "/", "text/html", include_str!("../../../tests/pages/style-keep/busy-load.html"), false);
    route(&mut routes, "/link.css", "text/css", include_str!("../../../tests/pages/style-keep/link.css"), false);
    route(&mut routes, "/font.ttf", "font/ttf", include_bytes!("../../../assets/fonts/DejaVuSerif-Bold.ttf").to_vec(), false);
    serve(routes).0
}

/// Run the whole scripted load of the synthetic page; returns the counters.
fn run_busy_page() -> (Engine, Page) {
    let origin = busy_site();
    let (engine, mut page) = open(&origin);
    let deadline = Instant::now() + Duration::from_secs(60);
    while eval(&engine, &mut page, "String(window.__sk.done)") != "true" {
        assert!(Instant::now() < deadline, "page did not finish");
        let _ = engine.tick(&mut page);
        engine.restyle(&mut page);
        std::thread::sleep(Duration::from_millis(5));
    }
    for _ in 0..40 {
        let _ = engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(5));
    }
    engine.restyle(&mut page);
    (engine, page)
}

fn verify_every_flush() {
    // Every incremental flush is compared with a fresh full restyle.
    std::env::set_var("RH_VERIFY_INCREMENTAL", "1");
}

#[test]
fn busy_page_keeps_its_style_engine() {
    verify_every_flush();
    let (engine, mut page) = run_busy_page();
    let s = page.incr.stats.clone();
    eprintln!("SK stats: {s:?}");
    eprintln!("SK page: {}", eval(&engine, &mut page, "JSON.stringify(window.__sk)"));
    let sk = eval(&engine, &mut page, "JSON.stringify(window.__sk)");
    assert!(sk.contains("\"done\":true") && sk.contains("\"fonts\":8"), "the page ran its whole script: {sk}");
    assert_eq!(s.engine_drops_sheets + s.engine_drops_fonts + s.engine_drops_color, 0, "no style engine dropped: {s:?}");
    assert!(s.style_full_no_engine <= 2, "only the first pass builds an engine: {s:?}");
    if let Err(e) = engine.check_incremental(&mut page) {
        panic!("{e}");
    }
}

fn load(html: &str) -> (Engine, Page) {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = false;
    engine.loader.load_scripts = false;
    engine.loader.load_images = false;
    engine.loader.load_fonts = false;
    let url = Url::parse("https://example.test/").unwrap();
    let page = engine.load_html(html, url, Viewport { width: 800.0, height: 600.0 });
    (engine, page)
}

fn check(engine: &Engine, page: &mut Page, what: &str) {
    engine.restyle(page);
    if let Err(e) = engine.check_incremental(page) {
        panic!("{what}: {e}");
    }
}

fn add_style(page: &mut Page, css: &str) -> rabbithole_engine::dom::NodeId {
    let head = page.doc.head().unwrap();
    let st = page.doc.create_element("style", vec![]);
    let t = page.doc.create_text(css);
    page.doc.append_child(st, t);
    page.doc.append_child(head, st);
    st
}

fn set_style_text(page: &mut Page, st: rabbithole_engine::dom::NodeId, css: &str) {
    let t = page.doc.first_child(st).unwrap();
    page.doc.set_char_data(t, css);
}

/// Sheets that change, appear and disappear keep the style engine; each
/// result equals a fresh full restyle.
#[test]
fn sheet_changes_keep_the_engine_and_match_a_full_restyle() {
    verify_every_flush();
    let (engine, mut page) = load(
        r#"<html><head><style id="s1">.a { color: red } .b { margin-left: 3px } #c { padding: 1px }</style></head><body>
        <p class="a" id="p1">one</p><p class="b" id="p2">two</p><p class="a b" id="c">three</p><div id="anim" style="animation: kf 1s infinite">four</div>
        </body></html>"#,
    );
    check(&engine, &mut page, "initial");
    let s1 = page.doc.element_by_id("s1").unwrap();
    let full0 = page.incr.stats.style_full;

    // Text grows (CSS-in-JS appends rules to one <style>).
    set_style_text(&mut page, s1, ".a { color: red } .b { margin-left: 3px } #c { padding: 1px } .d { margin-top: 9px } p { font-size: 20px }");
    check(&engine, &mut page, "grown text");
    set_style_text(&mut page, s1, ".a { color: red } .b { margin-left: 3px } #c { padding: 1px } .d { margin-top: 9px } p { font-size: 20px } .a { color: blue }");
    check(&engine, &mut page, "grown again");
    // A declaration of an existing rule changes.
    set_style_text(&mut page, s1, ".a { color: green } .b { margin-left: 3px } #c { padding: 1px } .d { margin-top: 9px } p { font-size: 20px } .a { color: blue }");
    check(&engine, &mut page, "changed declaration");
    // Two rules swap places (cascade order).
    set_style_text(&mut page, s1, ".a { color: blue } .b { margin-left: 3px } #c { padding: 1px } .d { margin-top: 9px } p { font-size: 20px } .a { color: green }");
    check(&engine, &mut page, "swapped rules");
    // A rule disappears.
    set_style_text(&mut page, s1, ".a { color: blue } #c { padding: 1px } p { font-size: 20px } .a { color: green }");
    check(&engine, &mut page, "removed rules");
    let c = page.doc.element_by_id("c").unwrap();
    assert_eq!(page.styles.get(c).unwrap().padding.top, rabbithole_engine::style::Length::Px(1.0));

    // Identical sheets twice, then one of them removed.
    let d1 = add_style(&mut page, ".e { margin-bottom: 4px } p { text-indent: 5px }");
    check(&engine, &mut page, "first copy");
    let d2 = add_style(&mut page, ".e { margin-bottom: 4px } p { text-indent: 5px }");
    check(&engine, &mut page, "identical copy");
    page.doc.detach(d1);
    check(&engine, &mut page, "first copy removed");
    page.doc.detach(d2);
    check(&engine, &mut page, "both removed");

    // @font-face sheets (fonts are not fetched here).
    let f = add_style(&mut page, "@font-face { font-family: 'Late A'; src: url(a.ttf) } .a { font-family: 'Late A', sans-serif }");
    check(&engine, &mut page, "font-face sheet");
    set_style_text(&mut page, f, "@font-face { font-family: 'Late A'; src: url(a.ttf) } @font-face { font-family: 'Late B'; src: url(b.ttf) } .a { font-family: 'Late A', sans-serif }");
    check(&engine, &mut page, "second font-face");
    // @media inside a new sheet.
    add_style(&mut page, "@media (min-width: 100px) { .b { outline-width: 2px } } @media (max-width: 10px) { .b { outline-width: 9px } }");
    check(&engine, &mut page, "media sheet");
    assert_eq!(page.incr.stats.engine_drops_sheets, 0, "{:?}", page.incr.stats);
    assert_eq!(page.incr.stats.style_full, full0, "{:?}", page.incr.stats);

    // @keyframes a running element names: every element is checked again.
    let k = add_style(&mut page, "@keyframes kf { from { opacity: 1 } to { opacity: 0.5 } }");
    check(&engine, &mut page, "keyframes of a used name");
    set_style_text(&mut page, k, "@keyframes kf { from { opacity: 0.2 } to { opacity: 0.4 } } @keyframes other { to { opacity: 0 } }");
    check(&engine, &mut page, "keyframes changed");
    assert_eq!(page.incr.stats.engine_drops_sheets, 0, "{:?}", page.incr.stats);

    // @keyframes inside an inactive @media group still count for lookups: an
    // element naming them must be styled again (a full pass).
    let sp = page.doc.create_element("div", vec![]);
    page.doc.set_attr(sp, "style", Some("animation: spin2 1s infinite; width: 3ch"));
    let body_el = page.doc.element_by_id("p1").unwrap();
    let parent = page.doc.parent(body_el).unwrap();
    page.doc.insert_before(parent, sp, None);
    check(&engine, &mut page, "animated element");
    let full_before = page.incr.stats.style_full;
    let ik = add_style(&mut page, "@media print { @keyframes spin2 { from { opacity: 1 } to { opacity: 0.3 } } }");
    check(&engine, &mut page, "keyframes in an inactive group");
    assert!(page.incr.stats.style_full > full_before, "keyframes of a used name in an inactive group restyle everything: {:?}", page.incr.stats);
    let full_before = page.incr.stats.style_full;
    set_style_text(&mut page, ik, "@media print { @keyframes spin2 { from { opacity: 1 } to { opacity: 0.6 } } }");
    check(&engine, &mut page, "inactive keyframes edited");
    assert!(page.incr.stats.style_full > full_before, "{:?}", page.incr.stats);
    page.doc.detach(sp);
    check(&engine, &mut page, "animated element removed");

    // A descriptor change of an existing @font-face (unicode-range only)
    // leaves styles equal to a full computation (`ch` units follow the font).
    let ur = add_style(&mut page, "@font-face { font-family: 'Late C'; src: url(c.ttf); unicode-range: U+0-7F } .ur { font-family: 'Late C', monospace; width: 5ch }");
    let urel = page.doc.create_element("div", vec![]);
    page.doc.set_attr(urel, "class", Some("ur"));
    page.doc.insert_before(parent, urel, None);
    check(&engine, &mut page, "face with unicode-range");
    set_style_text(&mut page, ur, "@font-face { font-family: 'Late C'; src: url(c.ttf); unicode-range: U+400-4FF } .ur { font-family: 'Late C', monospace; width: 5ch }");
    check(&engine, &mut page, "unicode-range changed");
    assert_eq!(page.incr.stats.engine_drops_sheets, 0, "{:?}", page.incr.stats);

    // Rules inside @container (CSS-in-JS emits them), added and changed.
    let cq = add_style(&mut page, ".box { container-type: inline-size; width: 300px } .in { color: olive }");
    check(&engine, &mut page, "container sheet");
    set_style_text(&mut page, cq, ".box { container-type: inline-size; width: 300px } .in { color: olive } @container (min-width: 100px) { .in { margin-left: 11px } .p1 { padding-left: 2px } }");
    let body = page.doc.element_by_id("p1").unwrap();
    let box_ = page.doc.create_element("div", vec![]);
    page.doc.set_attr(box_, "class", Some("box"));
    let inner = page.doc.create_element("span", vec![]);
    page.doc.set_attr(inner, "class", Some("in"));
    page.doc.append_child(box_, inner);
    let parent = page.doc.parent(body).unwrap();
    page.doc.insert_before(parent, box_, None);
    check(&engine, &mut page, "container rule added");
    set_style_text(&mut page, cq, ".box { container-type: inline-size; width: 300px } .in { color: olive } @container (min-width: 500px) { .in { margin-left: 11px } .p1 { padding-left: 2px } }");
    check(&engine, &mut page, "container query changed");
    page.doc.set_attr(box_, "style", Some("width: 600px"));
    check(&engine, &mut page, "container resized");
    assert_eq!(page.incr.stats.engine_drops_sheets, 0, "{:?}", page.incr.stats);

    // What the patch cannot follow falls back to a full restyle, still right.
    add_style(&mut page, "@layer base { .a { color: purple } } .b { color: teal }");
    check(&engine, &mut page, "layers");
    add_style(&mut page, "* { outline-width: 1px }");
    check(&engine, &mut page, "universal");
    assert!(page.incr.stats.engine_drops_sheets >= 1);
}

/// A sheet whose rules name common tags under a class nobody has (a chat or consent widget that
/// brings its own reset): what it does not match is not restyled.
#[test]
fn a_new_sheet_restyles_only_what_its_rules_match() {
    verify_every_flush();
    let rows: String = (0..400).map(|i| format!("<div class=row><p>text {i}</p><span class='c{}'>x</span></div>", i % 7)).collect();
    let (engine, mut page) = load(&format!("<html><head><style>.row {{ padding: 1px }}</style></head><body>{rows}<div class=chat id=chat><div><p id=in>chat</p></div></div></body></html>"));
    check(&engine, &mut page, "initial");
    let (full, restyled) = (page.incr.stats.style_full, page.incr.stats.elements_restyled);
    let st = add_style(&mut page, ".chat div, .chat p { color: teal } .gone *, .gone :not(b) { margin: 0 } :root { outline-offset: 3px } *:not(html):not(head):not(body):empty { outline-width: 2px } #in::before { content: 'x'; padding: 3px }");
    engine.restyle(&mut page);
    let few = page.incr.stats.elements_restyled - restyled;
    if let Err(e) = engine.check_incremental(&mut page) { panic!("{e}"); }
    assert_eq!((page.incr.stats.style_full, page.incr.stats.engine_drops_sheets), (full, 0), "{:?}", page.incr.stats);
    assert!(few < 30, "{few} elements restyled for a sheet that matches five");
    // An element the rules match later is found like for any other rule.
    let row = page.doc.element_by_id("chat").and_then(|c| page.doc.prev_sibling(c)).unwrap();
    page.doc.set_attr(row, "class", Some("row chat"));
    check(&engine, &mut page, "a row becomes a chat");
    page.doc.detach(st);
    check(&engine, &mut page, "the sheet went");
}

/// Sheets that come, change and go in the same flush as changes of the document they style, in
/// any order: always what a full restyle gives.
#[test]
fn random_sheets_and_document_changes_match_a_full_restyle() {
    verify_every_flush();
    const SELECTORS: &[&str] = &["*", ":root", "html", "body > *", ".a", ".b .a", ".a ~ .b", "div:not(.a)", "p:first-child", "p:nth-child(2n+1)", ":is(.a, .b) > span", ".a:has(> .b)", "div:has(p.b)", "[data-x]", "[data-x='1'] p",
        "#k", "#k *", ".a::before", "*::after", "span:empty", ":root:not(.dark) p", ".dark .a", ":where(div) :where(p)", "p:last-of-type", ".a + *", "ul li", ":hover", "p:only-child", "body:has(.dark) span"];
    const DECLARATIONS: &[&str] = &["color: red", "margin-left: 3px", "font-size: 1.2em", "--v: 4px", "padding: var(--v, 1px)", "display: inline-block", "content: 'z'", "border: 1px solid", "color: inherit", "font-size: 18px", "all: unset", "opacity: 0.5"];
    for seed in 1..=12u64 {
        let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mut r = move |n: usize| { state ^= state << 13; state ^= state >> 7; state ^= state << 17; (state % n as u64) as usize };
        let (engine, mut page) = load("<html><head><style>.a { color: blue }</style></head><body><div id=k class=a><p>1</p><p class=b>2<span></span></p></div><div data-x=1><p>3</p><span class=a>4</span><ul><li>5</li></ul></div><p class='a b'>6</p></body></html>");
        check(&engine, &mut page, "initial");
        let mut sheets = Vec::new();
        for step in 0..40 {
            for _ in 0..1 + r(3) {
                let rule = format!("{} {{ {}; {} }}", SELECTORS[r(SELECTORS.len())], DECLARATIONS[r(DECLARATIONS.len())], DECLARATIONS[r(DECLARATIONS.len())]);
                let rule = if r(6) == 0 { format!("@media (min-width: {}px) {{ {rule} }}", [100, 9000][r(2)]) } else { rule };
                let nodes: Vec<_> = page.doc.descendants(page.doc.body().unwrap()).skip(1).filter(|&n| page.doc.element(n).is_some()).collect();
                let node = nodes.get(r(nodes.len().max(1))).copied();
                match (r(8), node) {
                    (0 | 1, _) => sheets.push(add_style(&mut page, &rule)),
                    (2, _) if !sheets.is_empty() => {
                        let s = sheets[r(sheets.len())];
                        let old = page.doc.text_content(s);
                        set_style_text(&mut page, s, &if r(2) == 0 { format!("{old} {rule}") } else { format!("{rule} {old}") });
                    }
                    (3, _) if !sheets.is_empty() => { let s = sheets.swap_remove(r(sheets.len())); page.doc.detach(s); }
                    (4, Some(n)) => page.doc.set_attr(n, "class", [None, Some("a"), Some("b"), Some("a b"), Some("dark")][r(5)]),
                    (5, Some(n)) => page.doc.set_attr(n, "data-x", [None, Some("1"), Some("2")][r(3)]),
                    (6, Some(n)) => {
                        let e = page.doc.create_element(["p", "span", "div", "li"][r(4)], vec![]);
                        page.doc.set_attr(e, "class", [None, Some("a"), Some("b")][r(3)]);
                        page.doc.append_child(n, e);
                    }
                    (7, Some(n)) if nodes.len() > 8 => page.doc.detach(n),
                    _ => {}
                }
            }
            check(&engine, &mut page, &format!("seed {seed} step {step}"));
        }
    }
}

/// While a linked sheet is on its way, the flushes of a page that changes all the time do not
/// look for link events in the whole document each time; the sheet's `load` still fires.
#[test]
fn a_sheet_on_its_way_is_not_looked_for_at_every_flush() {
    let mut routes = Routes::new();
    route(&mut routes, "/", "text/html", "<html><head></head><body><p id=p>x</p><script>var loads = 0; function late(href) { var l = document.createElement('link'); l.rel = 'stylesheet'; l.href = href; l.onload = function () { loads++ }; document.head.appendChild(l); return l }</script></body></html>", false);
    route(&mut routes, "/late.css", "text/css", "p { color: rgb(1, 2, 3) }", true);
    let (origin, gate) = serve(routes);
    let (engine, mut page) = open(&origin);
    eval(&engine, &mut page, "var link = late('/late.css')");
    for _ in 0..5 { let _ = engine.tick(&mut page); engine.restyle(&mut page); }
    let before = page.script.link_scans;
    for i in 0..50 {
        eval(&engine, &mut page, &format!("p.title = '{i}'; p.style.marginLeft = '{i}px'; p.offsetLeft"));
        let _ = engine.tick(&mut page);
        engine.restyle(&mut page);
    }
    assert!(page.script.link_scans - before <= 2, "{} scans in 50 flushes", page.script.link_scans - before);
    assert_eq!(eval(&engine, &mut page, "String(loads)"), "0");
    gate.open();
    let wait = |page: &mut Page, n: &str| {
        let deadline = Instant::now() + Duration::from_secs(30);
        while eval(&engine, page, "String(loads)") != n {
            assert!(Instant::now() < deadline, "load {n} did not fire");
            let _ = engine.tick(page);
            engine.restyle(page);
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    wait(&mut page, "1");
    assert_eq!(eval(&engine, &mut page, "getComputedStyle(p).color"), "rgb(1, 2, 3)");
    // The same address again, by another element and by the same one after another address.
    eval(&engine, &mut page, "late('/late.css')");
    wait(&mut page, "2");
    eval(&engine, &mut page, "link.href = '/late.css?2'");
    wait(&mut page, "3");
    eval(&engine, &mut page, "link.href = '/late.css'");
    wait(&mut page, "4");
}

/// A page whose `body` has a `:has()` that relates to all it holds, and a script that adds rules
/// to a sheet in the middle of the others (CSS-in-JS): the next small change of the document is
/// not taken for a flip of the `:has()`, and a real flip still is found.
#[test]
fn has_answers_survive_a_sheet_that_changes() {
    verify_every_flush();
    let rows: String = (0..300).map(|i| format!("<p class=r{}>text</p>", i % 5)).collect();
    let (engine, mut page) = load(&format!("<html><head><style id=s1>.w {{ color: red }}</style><style>body:has(.sel.open) p {{ color: green }} html:has(.dark) * {{ background-color: black }}</style></head><body>{rows}<div id=w class=w></div></body></html>"));
    check(&engine, &mut page, "initial");
    let w = page.doc.element_by_id("w").unwrap();
    let s1 = page.doc.element_by_id("s1").unwrap();
    // (The first change finds no known answer.)
    page.doc.set_attr(w, "class", Some("w sel"));
    check(&engine, &mut page, "first change");
    let mut css = String::from(".w { color: red }");
    for i in 0..10 {
        css += &format!(" .k{i} {{ margin-top: {i}px }}");
        if i == 5 { css += " .w:has(.k9) p { color: blue }"; }
        set_style_text(&mut page, s1, &css);
        let before = page.incr.stats.elements_restyled;
        page.doc.set_attr(w, "class", Some(&format!("w k{i}{}", if i % 2 == 0 { "" } else { " sel" })));
        engine.restyle(&mut page);
        let few = page.incr.stats.elements_restyled - before;
        if let Err(e) = engine.check_incremental(&mut page) { panic!("rule {i}: {e}"); }
        assert!(few < 20, "rule {i}: {few} elements restyled for one");
    }
    set_style_text(&mut page, s1, ".w { color: blue }");
    page.doc.set_attr(w, "class", Some("w sel open"));
    check(&engine, &mut page, "opened");
    page.doc.set_attr(w, "class", Some("dark"));
    check(&engine, &mut page, "dark");
    set_style_text(&mut page, s1, "");
    page.doc.set_attr(w, "class", None);
    check(&engine, &mut page, "neither");
}

/// Thousands of changes in one flush below a `body` with a `:has()`: it is asked once, and the
/// page is not restyled whole because of the many questions.
#[test]
fn many_changes_ask_each_has_once() {
    verify_every_flush();
    let rows: String = (0..3000).map(|i| format!("<div class=r{}><i></i></div>", i % 3)).collect();
    let (engine, mut page) = load(&format!("<html><head><style>body:has(.open) p {{ color: green }} html:has(.mark) p {{ margin: 0 }} main:has(+ .mark) p {{ padding: 1px }} .r1:has(.on) i {{ color: red }}</style></head><body><main id=m><p id=p>text</p>{rows}</main><aside id=s></aside></body></html>"));
    check(&engine, &mut page, "initial");
    let m = page.doc.element_by_id("m").unwrap();
    let (p, s) = (page.doc.element_by_id("p").unwrap(), page.doc.element_by_id("s").unwrap());
    let rows: Vec<_> = page.doc.children(m).skip(1).collect();
    page.doc.set_attr(p, "class", Some("on"));
    check(&engine, &mut page, "first change");
    let full = page.incr.stats.style_full;
    for &r in &rows {
        let inner = page.doc.first_child(r).unwrap();
        page.doc.set_attr(inner, "class", Some("on"));
    }
    check(&engine, &mut page, "every row");
    assert_eq!(page.incr.stats.style_full, full, "{:?}", page.incr.stats);
    // Flips of the ancestors and of a preceding sibling among many other changes.
    for (i, &r) in rows.iter().enumerate() {
        let inner = page.doc.first_child(r).unwrap();
        page.doc.set_attr(inner, "class", Some(if i == 1500 { "open" } else if i % 5 == 0 { "on" } else { "off" }));
    }
    page.doc.set_attr(s, "class", Some("mark"));
    check(&engine, &mut page, "opened and marked");
    page.doc.set_attr(s, "class", None);
    for &r in &rows { let inner = page.doc.first_child(r).unwrap(); page.doc.set_attr(inner, "class", None); }
    check(&engine, &mut page, "all off");
}

/// A custom property set on the root restyles the elements that read it, directly, through
/// another one or in a container query, and not the thousands that do not.
#[test]
fn a_custom_property_restyles_the_elements_that_read_it() {
    verify_every_flush();
    let rows: String = (0..3000).map(|i| format!("<div class=r{}><i>x</i></div>", i % 3)).collect();
    let (engine, mut page) = load(&format!("<html><head><style>:root {{ --far: var(--near); --other: 1px; --near: 0px }} .r0 {{ padding: var(--other) }} #a {{ margin: var(--near) }} #b {{ margin: var(--none, var(--far)) }} #c::before {{ content: 'x'; padding: var(--far) }} #d {{ --own: 1 }} @container style(--asked: 1) {{ #e {{ color: red }} }}</style></head><body>{rows}<p id=a>a</p><p id=b>b</p><p id=c>c</p><div id=d><p id=e>e</p></div></body></html>"));
    check(&engine, &mut page, "initial");
    let html = page.doc.html_element().unwrap();
    for (i, value) in ["--near: 1px", "--near: 2px", "--near: 2px; --unread: 3", "--near: 5px; --unread: 4"].iter().enumerate() {
        let before = page.incr.stats.elements_restyled;
        page.doc.set_attr(html, "style", Some(value));
        check(&engine, &mut page, value);
        let restyled = page.incr.stats.elements_restyled - before;
        assert!(restyled < 20, "{restyled} elements restyled for {value} ({i})");
    }
    for value in ["--other: 7px", "--asked: 1", "--asked: 2", ""] {
        page.doc.set_attr(html, "style", Some(value));
        check(&engine, &mut page, value);
    }
}

/// Custom properties that change anywhere, read in every way there is: always the styles and the
/// custom properties a full restyle gives.
#[test]
fn random_custom_property_changes_match_a_full_restyle() {
    verify_every_flush();
    const SELECTORS: &[&str] = &["*", ":root", "body", ".a", ".b", ".a .b", "p", "span", "div > *", ".a::before", "*::after", "p::first-letter", "p::first-line", "li::marker", "input::placeholder", "#k", "#k *"];
    const DECLARATIONS: &[&str] = &[
        "--v0: 4px", "--v1: var(--v0)", "--v2: var(--none, var(--v1))", "--v3: calc(var(--v2) + 1px)", "--v0: inherit", "--v1: initial", "--v2: unset", "--v0: var(--v3)", "--v3: 1em",
        "padding: var(--v0, 1px)", "margin-left: var(--v1)", "font-size: calc(10px + var(--v2, 2px))", "border-top: var(--v3) solid", "width: var(--none, var(--v1))", "content: 'z'", "display: inline-block", "color: inherit", "padding: inherit", "all: unset",
        "--in: var(--v0)", "--out: var(--v1)", "--out: 9px", "--in: 2em", "margin-top: var(--in)", "margin-bottom: var(--out)", "--out: inherit",
        "padding-left: if(style(--v0: 4px): 7px; else: var(--v1, 3px))", "margin-right: --twice(var(--v0))", "text-indent: --reads()", "margin-right: attr(data-x type(<length>), var(--v2))", "--v1: attr(data-x type(<length>))",
        "container-type: inline-size", "container-name: --box", "display: none",
    ];
    const WRAPS: &[&str] = &["", "", "", "", "@container style(--v0: 4px)", "@container style(--v2)", "@container style(--out: 9px)", "@container style(--v1 > 3px)", "@container not style(--in: 4px)", "@container (width > var(--v0))"];
    const VALUES: &[&str] = &["--v0: 4px", "--v0: 5px", "--v0: 5px; --v1: 6px", "--v1: 4px", "--v2: 0px", "--v3: 2px; --v0: 4px", "--in: 4px", "--out: 9px", "--out: 3px; --in: 1em", "--unread: 1", "--v0: var(--v1)", "--v1: var(--v0); --v0: var(--v1)", "font-size: 21px", "color: red", "padding: var(--v3)", ""];
    let mut few = 0;
    for seed in 1..=60u64 {
        let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mut r = move |n: usize| { state ^= state << 13; state ^= state >> 7; state ^= state << 17; (state % n as u64) as usize };
        let mut css = String::from("@property --in { syntax: '<length>'; inherits: true; initial-value: 1px } @property --out { syntax: '<length>'; inherits: false; initial-value: 3px } @function --twice(--n <length>) returns <length> { result: calc(var(--n) * 2) } @function --reads() { result: var(--v1) }");
        if seed % 3 == 0 { css.clear(); }
        for _ in 0..10 {
            let rule = format!("{} {{ {}; {} }}", SELECTORS[r(SELECTORS.len())], DECLARATIONS[r(DECLARATIONS.len())], DECLARATIONS[r(DECLARATIONS.len())]);
            let wrap = WRAPS[r(WRAPS.len())];
            css.push_str(&if wrap.is_empty() { rule } else { format!("{wrap} {{ {rule} }}") });
        }
        let (engine, mut page) = load(&format!("<html><head><style>{css}</style></head><body><div id=k class=a><p>1</p><p class=b>2<span>t</span></p><div class=h><template shadowrootmode=open><style>:host {{ --v2: var(--v0) }} p {{ margin: var(--v1) }} ::slotted(*) {{ padding: var(--v2) }}</style><p>s</p><slot></slot></template><span>slotted</span></div></div><div data-x=8px><p>3</p><span class=a>4</span><ul><li>5</li></ul><input placeholder=x></div><p class='a b'>6</p></body></html>"));
        check(&engine, &mut page, &format!("seed {seed}: {css}"));
        for step in 0..25 {
            for _ in 0..1 + r(2) {
                let nodes: Vec<_> = page.doc.descendants(page.doc.html_element().unwrap()).filter(|&n| page.doc.element(n).is_some() && page.doc.tag(n) != Some("style")).collect();
                let n = if r(2) == 0 { [page.doc.html_element(), page.doc.body()][r(2)].unwrap() } else { nodes[r(nodes.len())] };
                match r(10) {
                    0 => page.doc.set_attr(n, "class", [None, Some("a"), Some("b"), Some("a b")][r(4)]),
                    1 => page.doc.set_attr(n, "data-x", [None, Some("4px"), Some("5px")][r(3)]),
                    _ => page.doc.set_attr(n, "style", Some(VALUES[r(VALUES.len())])),
                }
            }
            let before = page.incr.stats.elements_restyled;
            check(&engine, &mut page, &format!("seed {seed} step {step}: {css}"));
            few += (page.incr.stats.elements_restyled - before < 8) as u32;
        }
    }
    assert!(few > 100, "only {few} of the flushes left most elements alone");
}

/// The container a pseudo-element asks first is its own element, as it is now: from the first
/// style on, and after each change of what the query asks about.
#[test]
fn a_pseudo_element_queries_its_own_element() {
    verify_every_flush();
    let (engine, mut page) = load("<html><head><style>#a, #b, #c { --s: 1 } #a { --s: 2 } #b { container-name: box } #d { font-size: 20px; --n: 2em } @property --n { syntax: '<length>'; inherits: false; initial-value: 0px }\
        @container style(--s: 2) { p::before { content: 'x'; width: 11px } } @container box style(--s: 1) { p::after { content: 'y'; width: 12px } }\
        @container style(--n: 40px) { p::before { content: 'z'; width: 13px } } #a.on { --s: 3 } #c.on { --s: 2 } #b.on { container-name: none }</style></head>\
        <body><p id=a>a</p><p id=b>b</p><p id=c>c</p><p id=d>d</p></body></html>");
    let mut widths = |page: &mut Page, on: bool, what: &str| {
        for id in ["a", "b", "c"] {
            let n = page.doc.element_by_id(id).unwrap();
            page.doc.set_attr(n, "class", on.then_some("on"));
        }
        check(&engine, page, what);
        eval(&engine, page, "['a::before','b::after','c::before','d::before','c::after'].map(function (s) { s = s.split('::'); var g = getComputedStyle(document.getElementById(s[0]), '::' + s[1]); return g.content == 'none' ? '-' : g.width }).join()")
    };
    assert_eq!(widths(&mut page, false, "initial"), "11px,12px,-,13px,-");
    assert_eq!(widths(&mut page, true, "changed"), "-,-,11px,13px,-");
    assert_eq!(widths(&mut page, false, "back"), "11px,12px,-,13px,-");
}
