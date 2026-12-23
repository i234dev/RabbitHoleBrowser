//! `document.styleSheets` is cached between reads; the cache must follow
//! every change that is visible in rendering.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn load(html: &str) -> (Engine, Page) {
    load_at(html, "https://example.test/")
}

/// Load with `base` as the page URL (same-origin sheets from a local server).
fn load_at(html: &str, base: &str) -> (Engine, Page) {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    let page = e.load_html(html, Url::parse(base).unwrap(), Viewport { width: 800.0, height: 600.0 });
    (e, page)
}

fn eval(e: &Engine, page: &mut Page, js: &str) -> String {
    e.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

#[test]
fn cached_style_sheet_list_follows_edits_and_rendering() {
    let (e, mut page) = load("<!doctype html><style id=s>#p { color: rgb(255, 0, 0) }</style><p id=p>x</p>");
    let r = eval(
        &e,
        &mut page,
        "const col = () => getComputedStyle(document.getElementById('p')).color; \
         const out = [document.styleSheets.length, col()]; \
         for (let i = 0; i < 50; i++) document.styleSheets[0].cssRules.length; \
         document.styleSheets[0].insertRule('#p { color: rgb(0, 0, 255) }', 1); out.push(col()); \
         document.styleSheets[0].disabled = true; out.push(col()); \
         document.styleSheets[0].disabled = false; out.push(col()); \
         const n = document.createElement('style'); n.textContent = '#p { color: rgb(0, 128, 0) }'; document.head.appendChild(n); \
         out.push(document.styleSheets.length, col()); \
         n.remove(); out.push(document.styleSheets.length, col()); \
         out.join('|')",
    );
    assert_eq!(r, "1|rgb(255, 0, 0)|rgb(0, 0, 255)|rgb(0, 0, 0)|rgb(0, 0, 255)|2|rgb(0, 128, 0)|1|rgb(0, 0, 255)");
}

/// Serve `routes` (path -> (delay in ms, status, body)) on a loopback port.
fn serve(routes: Vec<(&'static str, u64, u16, &'static str)>) -> u16 {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let routes = routes.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 2048];
                let n = s.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                let (delay, status, body) = routes.iter().find(|r| r.0 == path).map(|r| (r.1, r.2, r.3)).unwrap_or((0, 404, ""));
                std::thread::sleep(std::time::Duration::from_millis(delay));
                let _ = write!(s, "HTTP/1.1 {status} X\r\nContent-Type: text/css\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            });
        }
    });
    port
}

#[test]
fn style_sheet_list_sees_a_link_that_loads_after_the_first_read() {
    let port = serve(vec![
        ("/slow.css", 400, 200, "#p { margin-left: 7px } #q { margin-left: 3px }"),
        ("/gone.css", 0, 404, "nope"),
        ("/imp.css", 100, 200, "@import url(\"/inner.css\"); #p { padding-left: 2px }"),
        ("/inner.css", 200, 200, "#p { border-left: 5px solid red }"),
    ]);
    let (e, mut page) = load_at("<!doctype html><p id=p>x</p>", &format!("http://127.0.0.1:{port}/"));
    // Run the page until `condition` holds.
    let until = |page: &mut Page, condition: &str| {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while eval(&e, page, &format!("String(!!({condition}))")) != "true" {
            assert!(std::time::Instant::now() < end, "timed out waiting for {condition}");
            let _ = e.tick(page);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    };
    // Read the (empty) list first, then add a link whose response is slow.
    // It has no sheet before it has loaded.
    let r = eval(
        &e,
        &mut page,
        &format!(
            "const n0 = document.styleSheets.length; \
             const l = document.createElement('link'); l.rel = 'stylesheet'; l.href = 'http://127.0.0.1:{port}/slow.css'; document.head.appendChild(l); \
             window.l = l; [n0, document.styleSheets.length, l.sheet === null].join('|')"
        ),
    );
    assert_eq!(r, "0|0|true");
    until(&mut page, "l.sheet");
    let r = eval(&e, &mut page, "const s = document.styleSheets[0]; [document.styleSheets.length, s === l.sheet, s.cssRules.length, s.cssRules[0].selectorText].join('|')");
    assert_eq!(r, "1|true|2|#p");
    // A 404 link is still a sheet, with no rules, now and later.
    let r = eval(
        &e,
        &mut page,
        &format!(
            "window.g = document.createElement('link'); g.rel = 'stylesheet'; g.href = 'http://127.0.0.1:{port}/gone.css'; document.head.appendChild(g); 'ok'"
        ),
    );
    assert_eq!(r, "ok");
    until(&mut page, "g.sheet");
    let r = eval(&e, &mut page, "[document.styleSheets.length, g.sheet === document.styleSheets[1], g.sheet.cssRules.length, document.styleSheets.length].join('|')");
    assert_eq!(r, "2|true|0|2");
    // An @import that arrives late: the importing sheet is the same object before and after.
    let r = eval(
        &e,
        &mut page,
        &format!(
            "window.m = document.createElement('link'); m.rel = 'stylesheet'; m.href = 'http://127.0.0.1:{port}/imp.css'; document.head.appendChild(m); 'ok'"
        ),
    );
    assert_eq!(r, "ok");
    until(&mut page, "m.sheet");
    let r = eval(&e, &mut page, "const before = document.styleSheets[2]; const rules = before.cssRules.length; [document.styleSheets.length, before === m.sheet, rules, before.cssRules[0] instanceof CSSImportRule, before.cssRules[1].selectorText].join('|')");
    assert_eq!(r, "3|true|2|true|#p");
}

#[test]
fn style_sheet_list_follows_disabled_set_through_the_property() {
    let port = serve(vec![("/a.css", 0, 200, "#p { margin-left: 9px }")]);
    let (e, mut page) = load_at(&format!("<!doctype html><link rel=stylesheet href='http://127.0.0.1:{port}/a.css'><style>#p{{padding-left:4px}}</style><p id=p>x</p>"), &format!("http://127.0.0.1:{port}/"));
    let r = eval(
        &e,
        &mut page,
        "const cs = () => { const c = getComputedStyle(document.getElementById('p')); return c.marginLeft + '/' + c.paddingLeft; }; \
         document.styleSheets[0].cssRules.length; \
         const out = [document.styleSheets.length, cs()]; \
         document.styleSheets[0].disabled = true; out.push(document.styleSheets.length, document.styleSheets[0].disabled, cs()); \
         document.styleSheets[0].disabled = false; out.push(document.styleSheets[0].disabled, cs()); \
         document.querySelector('style').disabled = true; out.push(document.styleSheets[1].disabled, cs()); \
         document.querySelector('style').disabled = false; out.push(document.styleSheets[1].disabled, cs()); out.join('|')",
    );
    assert_eq!(r, "2|9px/4px|2|true|0px/4px|false|9px/4px|true|9px/0px|false|9px/4px");
}

#[test]
fn style_sheet_list_drops_sheets_the_content_security_policy_refuses() {
    let (e, mut page) = load("<!doctype html><meta http-equiv=Content-Security-Policy content=\"style-src 'self'\"><style>#a{margin-left:2px}</style><div id=a>x</div>");
    // The inline style is refused at load: it has no sheet. Reading never resurrects it.
    assert_eq!(eval(&e, &mut page, "[document.styleSheets.length, document.querySelector('style').sheet === null, document.styleSheets.length].join('|')"), "0|true|0");
    // A style added by script is refused once rendering looks at it; reads after that no longer list it.
    eval(&e, &mut page, "const s = document.createElement('style'); s.textContent = '#a{padding-left:9px}'; document.head.appendChild(s); document.styleSheets.length");
    assert_eq!(eval(&e, &mut page, "getComputedStyle(document.getElementById('a')).paddingLeft"), "0px");
    assert_eq!(eval(&e, &mut page, "[document.styleSheets.length, document.styleSheets.length].join('|')"), "0|0");
}

#[test]
fn cross_origin_link_sheet_hides_its_rules() {
    let port = serve(vec![("/x.css", 0, 200, "#p { margin-left: 7px }")]);
    let (e, mut page) = load(&format!("<!doctype html><link rel=stylesheet href='http://127.0.0.1:{port}/x.css'><p id=p>x</p>"));
    let r = eval(&e, &mut page, "const s = document.styleSheets[0]; let n = 'none'; try { s.cssRules; } catch (x) { n = x.name; } n");
    assert_eq!(r, "SecurityError");
}
