//! What script may read of linked stylesheets (CSSOM "origin-clean"), how
//! `crossorigin` links are requested, and Subresource Integrity on them.
//! `127.0.0.1:A` is the document's origin, `127.0.0.1:B` another origin of
//! the same site and `localhost:C` another site.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

const VIEW: Viewport = Viewport { width: 800.0, height: 600.0 };

/// One response: status, content type, extra header lines, body.
type Reply = (u16, &'static str, String, Vec<u8>);
type Routes = Arc<dyn Fn(&str, &str) -> Reply + Send + Sync>;

#[derive(Clone)]
struct Servers {
    a: String,
    b: String,
    c: String,
    /// "server path origin-header" of every request.
    hits: Arc<Mutex<Vec<String>>>,
}

impl Servers {
    fn hits_for(&self, needle: &str) -> Vec<String> {
        self.hits.lock().unwrap().iter().filter(|h| h.contains(needle)).cloned().collect()
    }
}

fn ok(content_type: &'static str, headers: &str, body: impl Into<Vec<u8>>) -> Reply {
    (200, content_type, headers.to_string(), body.into())
}

const FONT: &[u8] = include_bytes!("../../../assets/fonts/DejaVuSerif.ttf");

/// The resources every server offers; `page` answers `/page`.
fn common(path: &str, request_origin: &str) -> Reply {
    let (route, query) = path.split_once('?').unwrap_or((path, ""));
    match route {
        "/secret.css" => ok("text/css", "", "#t{margin-left:7px}.secret-class{--token:TOKEN_CSS}"),
        "/own.css" => ok("text/css", "", ".own{color:red}"),
        "/any.css" => ok("text/css", "Access-Control-Allow-Origin: *\r\n", ".cors{color:red}"),
        "/creds.css" => ok("text/css", &format!("Access-Control-Allow-Origin: {request_origin}\r\nAccess-Control-Allow-Credentials: true\r\nVary: Origin\r\n"), ".creds{color:red}"),
        "/only.css" => ok("text/css", &format!("Access-Control-Allow-Origin: {query}\r\n"), ".only{color:red}"),
        "/private.html" => ok("text/html", "", "<html>TOKEN_HTML {}</html>"),
        "/plain.css" => ok("text/plain", "", "#t{padding-left:3px}.plain{--x:TOKEN_PLAIN}"),
        "/importer.css" => ok("text/css", "", format!("@import url('{query}');")),
        "/faces.css" => ok("text/css", "", "@font-face{font-family:Hidden;src:url(/TOKEN_FONT.ttf)}"),
        "/own-faces.css" => ok("text/css", "Access-Control-Allow-Origin: *\r\n", "@font-face{font-family:Mine;src:url(/mine.ttf)}"),
        "/TOKEN_FONT.ttf" | "/mine.ttf" => ok("font/ttf", "Access-Control-Allow-Origin: *\r\n", FONT),
        "/to" => (302, "text/plain", format!("Location: {query}\r\n"), Vec::new()),
        _ => (404, "text/plain", String::new(), Vec::new()),
    }
}

fn listen(name: &'static str, routes: Routes, hits: Arc<Mutex<Vec<String>>>) -> u16 {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in server.incoming() {
            let Ok(mut stream) = stream else { break };
            let (routes, hits) = (routes.clone(), hits.clone());
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                let path = line.split_whitespace().nth(1).unwrap_or_default().to_string();
                let mut origin = String::new();
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                    if h.to_ascii_lowercase().starts_with("origin:") {
                        origin = h[7..].trim().to_string();
                    }
                }
                hits.lock().unwrap().push(format!("{name} {path} {origin}"));
                let (status, content_type, headers, body) = routes(&path, &origin);
                let _ = write!(stream, "HTTP/1.1 {status} X\r\nContent-Type: {content_type}\r\nCache-Control: no-store\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(&body);
            });
        }
    });
    port
}

/// Three servers; `/page` of the first is `page`, with `{a}`, `{b}` and
/// `{c}` replaced by their origins.
fn serve(page: &'static str) -> Servers {
    let hits: Arc<Mutex<Vec<String>>> = Arc::default();
    let names: Arc<std::sync::OnceLock<(String, String, String)>> = Arc::default();
    let routes = |names: Arc<std::sync::OnceLock<(String, String, String)>>| -> Routes {
        Arc::new(move |path, origin| {
            let (a, b, c) = names.get().unwrap();
            let fill = |text: &str| text.replace("{a}", a).replace("{b}", b).replace("{c}", c);
            if path == "/page" {
                return ok("text/html", "", fill(page));
            }
            common(&fill(path), origin)
        })
    };
    let a = format!("http://127.0.0.1:{}", listen("a", routes(names.clone()), hits.clone()));
    let b = format!("http://127.0.0.1:{}", listen("b", routes(names.clone()), hits.clone()));
    let c = format!("http://localhost:{}", listen("c", routes(names.clone()), hits.clone()));
    names.set((a.clone(), b.clone(), c.clone())).unwrap();
    Servers { a, b, c, hits }
}

fn load(url: &str) -> (Engine, Page) {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.aux_windows = true;
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let url = Url::parse(url).unwrap();
    let Ok(rabbithole_engine::Loaded::Page(loaded)) = engine.loader.load_request(&rabbithole_engine::Request::get(url), VIEW) else { panic!("page load failed") };
    let page = engine.build_page(loaded, VIEW);
    (engine, page)
}

fn eval(e: &Engine, page: &mut Page, js: &str) -> String {
    e.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

/// Run the page until `condition` holds.
fn until(e: &Engine, page: &mut Page, condition: &str) {
    let end = Instant::now() + Duration::from_secs(20);
    while eval(e, page, &format!("String(!!({condition}))")) != "true" {
        assert!(Instant::now() < end, "timed out waiting for {condition}; {}", eval(e, page, "String(window.log)"));
        let _ = e.tick(page);
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// `rules(id)`: the rules of the link's sheet, `none` without a sheet, or
/// the exception's name. `every(sheet)`: what each rule member answers.
const HELPERS: &str = "<script>
var log = [];
function rules(id) {
  var s = document.getElementById(id).sheet;
  if (s === null) return 'none';
  try { return Array.from(s.cssRules).map(r => r.cssText).join(' ') || 'empty'; } catch (e) { return e.name; }
}
function every(s) {
  return [() => s.cssRules, () => s.rules, () => s.insertRule('x{}'), () => s.deleteRule(0), () => s.addRule('x', 'color:red'), () => s.removeRule(0)]
    .map(f => { try { f(); return 'ran'; } catch (e) { return e.name; } }).join(',');
}
</script>";

const REFUSED: &str = "SecurityError,SecurityError,SecurityError,SecurityError,SecurityError,SecurityError";

fn page_with(body: &str) -> &'static str {
    Box::leak(format!("<!doctype html><meta charset=utf-8>{HELPERS}{body}<div id=t>x</div>").into_boxed_str())
}

#[test]
fn rules_of_other_origins_stay_unreadable() {
    let s = serve(page_with(
        "<link rel=stylesheet id=samesite href='{b}/secret.css'><link rel=stylesheet id=crosssite href='{c}/secret.css'>
<link rel=stylesheet id=away href='/to?{b}/secret.css?away'><link rel=stylesheet id=back href='{b}/to?{a}/own.css?back'>
<link rel=stylesheet id=here href='/to?{a}/own.css?here'><link rel=stylesheet id=same href='/own.css'>
<link rel=stylesheet id=data href='data:text/css,.data%7B%7D'>",
    ));
    let (e, mut page) = load(&format!("{}/page", s.a));
    until(&e, &mut page, "document.readyState === 'complete'");
    let requests = s.hits.lock().unwrap().len();
    for id in ["samesite", "crosssite", "away", "back"] {
        assert_eq!(eval(&e, &mut page, &format!("rules('{id}')")), "SecurityError", "{id}");
        assert_eq!(eval(&e, &mut page, &format!("every(document.getElementById('{id}').sheet)")), REFUSED, "{id}");
    }
    assert_eq!(eval(&e, &mut page, "rules('here')"), ".own { color: red; }");
    assert_eq!(eval(&e, &mut page, "rules('same')"), ".own { color: red; }");
    assert_eq!(eval(&e, &mut page, "rules('data')"), ".data { }");
    assert_eq!(eval(&e, &mut page, "var o = document.getElementById('same').sheet; o.insertRule('.n{}', 1); o.addRule('.m', ''); o.deleteRule(0); rules('same')"), ".n { } .m { }");
    // The rules are applied all the same, and reading asks no server.
    assert_eq!(eval(&e, &mut page, "getComputedStyle(document.getElementById('t')).marginLeft"), "7px");
    assert_eq!(eval(&e, &mut page, "var x = document.getElementById('samesite').sheet; x.disabled = true; var y = document.getElementById('crosssite').sheet; y.disabled = true; var z = document.getElementById('away').sheet; z.disabled = true; getComputedStyle(document.getElementById('t')).marginLeft"), "0px");
    assert_eq!(eval(&e, &mut page, "x.disabled = false; getComputedStyle(document.getElementById('t')).marginLeft + ' ' + every(x)"), format!("7px {REFUSED}"));
    assert_eq!(s.hits.lock().unwrap().len(), requests, "{:?}", s.hits.lock().unwrap());
}

#[test]
fn page_tampering_does_not_open_a_sheet() {
    let s = serve(page_with(
        "<link rel=stylesheet id=a href='{b}/secret.css?1'><link rel=stylesheet id=b href='{c}/secret.css?2'>
<link rel=stylesheet id=c href='/to?{b}/secret.css?3'><link rel=stylesheet id=d href='{b}/secret.css?4'>
<link rel=stylesheet id=e href='/own.css?5'><link rel=stylesheet id=plain href='/own.css'>",
    ));
    let (e, mut page) = load(&format!("{}/page", s.a));
    until(&e, &mut page, "document.readyState === 'complete'");
    let sym = "var sym = s => s[Object.getOwnPropertySymbols(s)[0]];";
    assert_eq!(eval(&e, &mut page, "var h = {}; for (const id of ['a', 'b', 'c', 'd', 'e']) h[id] = document.getElementById(id).sheet; var plainSheet = document.getElementById('plain').sheet; 'ok'"), "ok");
    // Everything the engine's script could have looked at is replaced.
    let tamper = "var seen = []; (function () {
      var busy = false, see = v => { if (busy) return; busy = true; try { if (String(v).indexOf('TOKEN') >= 0) seen.push(String(v)); } finally { busy = false; } };
      for (const [p, names] of [[String.prototype, ['slice', 'charCodeAt', 'replace', 'indexOf', 'trim']], [RegExp.prototype, ['exec', 'test']], [Array.prototype, ['push', 'map', 'join', 'filter']]]) {
        for (const n of names) { const f = p[n]; if (n !== 'push' && n !== 'indexOf') p[n] = function (...a) { see(this); see(a[0]); return f.apply(this, a); }; }
      }
      const get = WeakMap.prototype.get;
      WeakMap.prototype.get = function (k) { const v = get.call(this, k); return v instanceof HTMLLinkElement ? document.getElementById('plain') : v; };
      window.URL = function () { return { protocol: 'data:', origin: location.origin }; };
      Element.prototype.getAttribute = (f => function (n) { return n === 'crossorigin' ? null : f.call(this, n); })(Element.prototype.getAttribute);
      Element.prototype.hasAttribute = () => true;
      Object.defineProperty(HTMLLinkElement.prototype, 'href', { get: () => '/own.css', configurable: true });
    })(); 'ok'";
    assert_eq!(eval(&e, &mut page, tamper), "ok");
    // Nor through any other path: disabling and enabling, the pending
    // CSSOM flush, computed style, the errors, `document.fonts`.
    assert_eq!(eval(&e, &mut page, "for (const s of Object.values(h)) { s.disabled = true; getComputedStyle(document.getElementById('t')).color; s.disabled = false; getComputedStyle(document.getElementById('t')).color; try { s.insertRule('}', 9) } catch (x) { if (x.message.indexOf('TOKEN') >= 0) seen.push(x.message) } } Array.from(document.fonts); 'ok'"), "ok");
    assert_eq!(eval(&e, &mut page, "seen.length + ''"), "0", "{}", eval(&e, &mut page, "String(seen)"));
    // The object behind the symbol is not where the decision is taken.
    assert_eq!(eval(&e, &mut page, &format!("{sym} var sa = h.a; sym(sa).owner = {{ localName: 'link', hasAttribute: () => true }}; sym(sa).href = 'data:,'; sym(sa).loaded = false; every(sa)")), REFUSED);
    assert_eq!(eval(&e, &mut page, "var sa2 = h.d; sym(sa2).owner = document.getElementById('plain'); sym(sa2).constructed = true; sym(sa2).loaded = true; every(sa2).split(',')[0]"), "SecurityError");
    assert_eq!(eval(&e, &mut page, "var f = Object.create(CSSStyleSheet.prototype); f[Object.getOwnPropertySymbols(sa)[0]] = sym(sa); try { Array.from(f.cssRules).length + '' } catch (x) { x.name }"), "0");
    // Attributes and URLs changed after the load change what is asked for,
    // never what was loaded.
    for (id, change) in [("a", "setAttribute('crossorigin', '')"), ("b", "setAttribute('href', '/own.css?b')"), ("c", "setAttribute('crossorigin', 'use-credentials')")] {
        let got = eval(&e, &mut page, &format!("var el = document.getElementById('{id}'); var held = h['{id}']; el.{change}; try {{ Array.from(held.cssRules).map(r => r.cssText).join() || 'empty' }} catch (x) {{ x.name }}"));
        assert!(got == "empty" || got == "SecurityError", "{id}: {got}");
    }
}

#[test]
fn crossorigin_links_are_cors_requests() {
    let s = serve(page_with(
        "<link rel=stylesheet id=any crossorigin href='{c}/any.css' onload='log.push(this.id)' onerror='log.push(this.id+\"!\")'>
<link rel=stylesheet id=creds crossorigin=use-credentials href='{c}/creds.css' onload='log.push(this.id)' onerror='log.push(this.id+\"!\")'>
<link rel=stylesheet id=star crossorigin=use-credentials href='{c}/any.css?star' onload='log.push(this.id)' onerror='log.push(this.id+\"!\")'>
<link rel=stylesheet id=refused crossorigin href='{b}/secret.css' onload='log.push(this.id)' onerror='log.push(this.id+\"!\")'>
<link rel=stylesheet id=hop crossorigin href='{b}/to?{c}/any.css?hop' onload='log.push(this.id)' onerror='log.push(this.id+\"!\")'>
<link rel=stylesheet id=mine crossorigin href='/own.css' onload='log.push(this.id)' onerror='log.push(this.id+\"!\")'>",
    ));
    let (e, mut page) = load(&format!("{}/page", s.a));
    until(&e, &mut page, "document.readyState === 'complete' && log.length === 6");
    // `hop`: the redirect itself answers without permission.
    assert_eq!(eval(&e, &mut page, "log.slice().sort().join()"), "any,creds,hop!,mine,refused!,star!");
    assert_eq!(eval(&e, &mut page, "['any', 'creds', 'mine', 'refused', 'star', 'hop'].map(rules).join('|')"), ".cors { color: red; }|.creds { color: red; }|.own { color: red; }|SecurityError|SecurityError|SecurityError");
    // A refused sheet does not apply.
    assert_eq!(eval(&e, &mut page, "getComputedStyle(document.getElementById('t')).marginLeft"), "0px");
    assert_eq!(s.hits_for("c /any.css ")[0], format!("c /any.css {}", s.a));
    // Asking again without CORS is another request, and still opaque.
    assert_eq!(eval(&e, &mut page, "var el = document.getElementById('any'); el.removeAttribute('crossorigin'); log = []; 'ok'"), "ok");
    until(&e, &mut page, "log.length === 1");
    assert_eq!(eval(&e, &mut page, "rules('any')"), "SecurityError");
}

#[test]
fn a_link_has_no_sheet_before_it_loads() {
    let s = serve(page_with(""));
    let (e, mut page) = load(&format!("{}/page", s.a));
    until(&e, &mut page, "document.readyState === 'complete'");
    let got = eval(&e, &mut page, "var l = document.createElement('link'); l.rel = 'stylesheet'; l.href = '/own.css?late'; l.onload = () => log.push('load'); document.head.append(l); String(l.sheet) + ' ' + document.styleSheets.length");
    assert_eq!(got, "null 0");
    until(&e, &mut page, "log.length === 1");
    assert_eq!(eval(&e, &mut page, "l.sheet.cssRules[0].cssText + ' ' + document.styleSheets.length + ' ' + (l.sheet === document.styleSheets[0])"), ".own { color: red; } 1 true");
}

#[test]
fn bodies_that_are_not_stylesheets_never_reach_script() {
    let s = serve(page_with(
        "<link rel=stylesheet id=other href='{b}/private.html'><link rel=stylesheet id=site href='{c}/private.html?2'>
<link rel=stylesheet id=own href='/private.html?3'><link rel=stylesheet id=plain href='/plain.css'>
<style>@import url('{b}/plain.css?import');</style>",
    ));
    let (e, mut page) = load(&format!("{}/page", s.a));
    until(&e, &mut page, "document.readyState === 'complete'");
    assert_eq!(eval(&e, &mut page, "['other', 'site', 'own', 'plain'].map(rules).join('|')"), "SecurityError|SecurityError|empty|empty");
    assert_eq!(eval(&e, &mut page, "getComputedStyle(document.getElementById('t')).paddingLeft"), "0px");
}

#[test]
fn quirks_mode_takes_a_wrong_type_from_its_own_origin_only() {
    for (href, padding, read) in [("/plain.css", "3px", "#t { padding-left: 3px; } .plain { --x: TOKEN_PLAIN; }"), ("{b}/plain.css", "0px", "SecurityError"), ("/to?{b}/plain.css?hop", "0px", "SecurityError"), ("{b}/to?{a}/plain.css?back", "0px", "SecurityError")] {
        let s = serve(Box::leak(format!("{HELPERS}<link rel=stylesheet id=l href='{href}'><div id=t>x</div>").into_boxed_str()));
        let (e, mut page) = load(&format!("{}/page", s.a));
        until(&e, &mut page, "document.readyState === 'complete'");
        assert_eq!(eval(&e, &mut page, "getComputedStyle(document.getElementById('t')).paddingLeft + ' ' + rules('l')"), format!("{padding} {read}"), "{href}");
    }
}

#[test]
fn sandboxed_documents_have_an_origin_of_their_own() {
    let s = serve(page_with(
        "<script>onmessage = e => log.push(e.data)</script><iframe sandbox=allow-scripts srcdoc=\"<link rel=stylesheet id=plain href='{a}/secret.css'>
<link rel=stylesheet id=any crossorigin href='{a}/any.css'><link rel=stylesheet id=named crossorigin href='{a}/only.css?{a}'>
<script>onload = () => { var r = id => { var s = document.getElementById(id).sheet; if (!s) return 'none'; try { return s.cssRules.length + '' } catch (e) { return e.name } };
parent.postMessage([r('plain'), r('any'), r('named')].join(), '*') }</script>\"></iframe>",
    ));
    let (e, mut page) = load(&format!("{}/page", s.a));
    until(&e, &mut page, "log.length === 1");
    assert_eq!(eval(&e, &mut page, "log[0]"), "SecurityError,1,SecurityError");
    assert!(!s.hits_for("only.css").is_empty());
    for hit in s.hits_for("only.css") {
        assert!(hit.ends_with(" null"), "{hit}");
    }
}

#[test]
fn child_documents_are_read_under_their_own_origin() {
    let s = serve(page_with(
        "<iframe id=doc srcdoc=\"<link rel=stylesheet id=o href='/own.css'><link rel=stylesheet id=x href='{b}/secret.css'>\"></iframe><iframe id=blank></iframe>",
    ));
    let (e, mut page) = load(&format!("{}/page", s.a));
    until(&e, &mut page, "document.readyState === 'complete'");
    let read = "var d = id => document.getElementById(id).contentDocument; var r = l => { if (!l.sheet) return 'none'; try { return l.sheet.cssRules[0].cssText } catch (x) { return x.name } };";
    assert_eq!(eval(&e, &mut page, &format!("{read} r(d('doc').getElementById('o')) + '|' + r(d('doc').getElementById('x'))")), ".own { color: red; }|SecurityError");
    eval(&e, &mut page, &format!("var b = d('blank'); var l = b.createElement('link'); l.rel = 'stylesheet'; l.href = '{}/secret.css?blank'; var m = b.createElement('link'); m.rel = 'stylesheet'; m.href = '{}/own.css?blank'; b.head.append(l, m); 'ok'", s.b, s.a));
    until(&e, &mut page, "l.sheet && m.sheet");
    assert_eq!(eval(&e, &mut page, "r(l) + '|' + r(m)"), "SecurityError|.own { color: red; }");
}

#[test]
fn a_local_document_reads_its_file_sheets() {
    let dir = std::env::temp_dir().join(format!("rh-cssom-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.css"), ".file{color:red}").unwrap();
    std::fs::write(dir.join("p.html"), format!("<!doctype html>{HELPERS}<link rel=stylesheet id=l href=a.css><link rel=stylesheet id=i href=a.css integrity=sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=>")).unwrap();
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let mut page = engine.load(&format!("file://{}/p.html", dir.display()), VIEW).unwrap();
    assert_eq!(eval(&engine, &mut page, "rules('l') + '|' + rules('i')"), ".file { color: red; }|none");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn faces_of_a_sheet_do_not_give_script_its_urls() {
    let s = serve(page_with(
        "<link rel=stylesheet href='{b}/faces.css'><link rel=stylesheet href='/own-faces.css'><style>body{font-family:Hidden}</style>",
    ));
    let (e, mut page) = load(&format!("{}/page", s.a));
    until(&e, &mut page, "document.readyState === 'complete'");
    let look = "var seen = []; var realUrl = URL; var real = fetch; window.fetch = (u, ...a) => { seen.push(String(u)); return real(u, ...a); };
    window.URL = function (u) { seen.push(String(u)); };
    var faces = Array.from(document.fonts);
    var dump = f => Object.getOwnPropertySymbols(f).map(k => JSON.stringify(f[k])).join();
    faces.forEach(f => seen.push(dump(f)));
    faces.forEach(f => f.load().then(() => log.push(f.family + ':ok'), () => log.push(f.family + ':fail')));
    faces.map(f => f.family).sort().join()";
    assert_eq!(eval(&e, &mut page, look), "Hidden,Mine");
    until(&e, &mut page, "log.length === 2");
    assert_eq!(eval(&e, &mut page, "faces.forEach(f => seen.push(dump(f))); String(seen.filter(x => /TOKEN|\\.ttf/.test(x)).length)"), "0");
    assert_eq!(eval(&e, &mut page, "log.slice().sort().join()"), "Hidden:ok,Mine:ok");
    // A face added by script is listed once.
    assert_eq!(eval(&e, &mut page, "window.URL = realUrl; var own = new FontFace('Added', 'url(/mine.ttf)'); document.fonts.add(own); getComputedStyle(document.body).color; String(Array.from(document.fonts).filter(f => f.family === 'Added').length)"), "1");
}

#[test]
fn integrity_needs_a_readable_response_that_matches() {
    const HASH: &str = "sha256-hCcWF+6IARHcyvDT/MbbhQia3cOy+lVv5Yb01U/c2pA=";
    let hits: Arc<Mutex<Vec<String>>> = Arc::default();
    // The query is the response's CORS headers.
    let other: Routes = Arc::new(|path, _| {
        let headers = path.split_once('?').map_or(String::new(), |(_, q)| q.split('&').filter(|h| !h.is_empty()).map(|h| format!("{}\r\n", h.replace('=', ": "))).collect());
        ok("text/css", &headers, "#a{margin-left:5px}")
    });
    let other = format!("http://127.0.0.1:{}", listen("o", other, hits.clone()));
    let document: Arc<std::sync::OnceLock<String>> = Arc::default();
    let own: Routes = {
        let (document, other) = (document.clone(), other.clone());
        Arc::new(move |path, _| {
            let Some((_, query)) = path.split_once('?') else { return ok("text/css", "", "#a{margin-left:5px}") };
            // `/page?crossorigin,allowed origin,allow credentials,target`
            let mut parts = query.split(',');
            let (mode, allow, credentials, target) = (parts.next().unwrap(), parts.next().unwrap(), parts.next().unwrap(), parts.next().unwrap());
            let allow = if allow == "self" { document.get().unwrap().as_str() } else { allow };
            let mut headers = Vec::new();
            if !allow.is_empty() {
                headers.push(format!("Access-Control-Allow-Origin={allow}"));
            }
            if !credentials.is_empty() {
                headers.push(format!("Access-Control-Allow-Credentials={credentials}"));
            }
            let base = if target == "own" { "/own.css".to_string() } else { format!("{other}/a.css?{}", headers.join("&")) };
            let crossorigin = if mode == "none" { String::new() } else { format!("crossorigin='{mode}'") };
            let meta = if target == "bad" { "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=" } else if target == "nometa" { "unknown-abc" } else { HASH };
            ok("text/html", "", format!("<!doctype html><link rel=stylesheet href='{base}' integrity='{meta}' {crossorigin}><div id=a>x</div>"))
        })
    };
    let own = format!("http://127.0.0.1:{}", listen("d", own, hits.clone()));
    document.set(own.clone()).unwrap();
    for (case, expected) in [
        ("none,*,,other", "0px"),
        (",*,,other", "5px"),
        (",self,,other", "5px"),
        (",https://other.test,,other", "0px"),
        ("use-credentials,self,,other", "0px"),
        ("use-credentials,self,true,other", "5px"),
        ("none,,,own", "5px"),
        (",*,,bad", "0px"),
        ("none,,,nometa", "5px"),
    ] {
        let (e, mut page) = load(&format!("{own}/page?{case}"));
        assert_eq!(eval(&e, &mut page, "getComputedStyle(document.getElementById('a')).marginLeft"), expected, "{case}");
    }
}

#[test]
fn a_crossorigin_link_is_requested_once_with_its_documents_origin() {
    // The sheet is on a third origin: only cross-origin requests carry `Origin`.
    const SHEET: &str = "<!doctype html><link rel=stylesheet id=l crossorigin href='{c}/any.css?{n}'><div id=t>x</div>";
    let hits: Arc<Mutex<Vec<String>>> = Arc::default();
    let c = format!("http://localhost:{}", listen("c", Arc::new(common), hits.clone()));
    let b: Routes = {
        let c = c.clone();
        Arc::new(move |path, origin| match path.split_once('?') {
            Some(("/doc", n)) => ok("text/html", "", SHEET.replace("{c}", &c).replace("{n}", n)),
            _ => common(path, origin),
        })
    };
    let b = format!("http://127.0.0.1:{}", listen("b", b, hits.clone()));
    let a: Routes = {
        let (b, c) = (b.clone(), c.clone());
        Arc::new(move |path, origin| match path {
            "/page" => ok("text/html", "", format!("<!doctype html><link rel=stylesheet crossorigin href='{c}/any.css?top'><iframe id=f src='{b}/doc?frame'></iframe><iframe sandbox='allow-scripts' src='{b}/doc?sandboxed'></iframe>")),
            "/moved" => (302, "text/plain", format!("Location: {b}/doc?moved\r\n"), Vec::new()),
            _ => common(path, origin),
        })
    };
    let a = format!("http://127.0.0.1:{}", listen("a", a, hits.clone()));
    let sent = |query: &str| hits.lock().unwrap().iter().filter(|h| h.contains(&format!("/any.css?{query} "))).cloned().collect::<Vec<_>>();
    let (e, mut page) = load(&format!("{a}/page"));
    until(&e, &mut page, "document.readyState === 'complete'");
    assert_eq!(sent("top"), [format!("c /any.css?top {a}")]);
    assert_eq!(sent("frame"), [format!("c /any.css?frame {b}")]);
    assert_eq!(sent("sandboxed"), ["c /any.css?sandboxed null"]);
    // A redirected navigation requests under the final document's origin.
    let (e2, mut moved) = load(&format!("{a}/moved"));
    until(&e2, &mut moved, "document.readyState === 'complete'");
    assert_eq!(eval(&e2, &mut moved, "document.getElementById('l').sheet.cssRules.length + ''"), "1");
    assert_eq!(sent("moved"), [format!("c /any.css?moved {b}")]);
    // A popup.
    eval(&e, &mut page, &format!("var w = window.open('{b}/doc?popup'); 'ok'"));
    let end = Instant::now() + Duration::from_secs(20);
    while sent("popup").is_empty() && Instant::now() < end {
        let _ = e.tick(&mut page);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(sent("popup"), [format!("c /any.css?popup {b}")]);
}

#[test]
fn a_sandboxed_document_asks_for_each_sheet_once() {
    let s = serve(page_with(
        "<script>onmessage = e => log.push(e.data)</script><iframe sandbox=allow-scripts srcdoc=\"<link rel=stylesheet href='{a}/own.css?plain'><link rel=stylesheet crossorigin href='{a}/any.css?cors'>
<script>onload = () => parent.postMessage('loaded', '*')</script>\"></iframe>",
    ));
    let (e, mut page) = load(&format!("{}/page", s.a));
    until(&e, &mut page, "log.length === 1");
    assert_eq!(s.hits_for("?plain").len(), 1, "{:?}", s.hits_for("?plain"));
    assert_eq!(s.hits_for("?cors"), ["a /any.css?cors null"]);
}

#[test]
fn faces_that_differ_in_their_source_stay_apart() {
    let s = serve(page_with(
        "<style>@font-face{font-family:Two;src:url(/mine.ttf?1)} @font-face{font-family:Two;src:url(/mine.ttf?2)}</style>",
    ));
    let (e, mut page) = load(&format!("{}/page", s.a));
    until(&e, &mut page, "document.readyState === 'complete'");
    assert_eq!(eval(&e, &mut page, "var a = Array.from(document.fonts); a.length + ' ' + (a[0] !== a[1]) + ' ' + (Array.from(document.fonts)[1] === a[1])"), "2 true true");
}

/// Walks from an element's sheet through the `@import` rule that comes first
/// in each sheet, `depth` times.
const IMPORTS: &str = "function imported(id, depth) { var s = document.getElementById(id).sheet; while (depth--) s = s.cssRules[0].styleSheet; return s; }
function text(s) { try { return Array.from(s.cssRules).map(r => r.cssText).join(' ') || 'empty'; } catch (e) { return e.name; } } 'ok'";

#[test]
fn imported_sheets_follow_the_rule_of_linked_ones() {
    let s = serve(page_with(
        "<style id=samesite>@import url('{b}/secret.css');</style><style id=crosssite>@import url('{c}/secret.css');</style>
<style id=cors>@import url('{b}/any.css');</style>
<style id=away>@import url('/to?{b}/secret.css?away');</style><style id=back>@import url('{b}/to?{a}/own.css?back');</style>
<style id=own>@import url('/own.css');</style><style id=data>@import url('data:text/css,.data%7B%7D');</style>
<link rel=stylesheet id=viaown href='/importer.css?{c}/secret.css'>
<link rel=stylesheet id=nested href='/importer.css?/importer.css?{b}/secret.css'>
<link rel=stylesheet id=deep href='/importer.css?/importer.css?/own.css'>
<link rel=stylesheet id=closed href='{c}/importer.css?{a}/own.css'>
<style id=unfetched>@import url('{c}/never.css') supports(display: grid) print and (width: 1px);</style>",
    ));
    let (e, mut page) = load(&format!("{}/page", s.a));
    until(&e, &mut page, "document.readyState === 'complete'");
    assert_eq!(eval(&e, &mut page, IMPORTS), "ok");
    let requests = s.hits.lock().unwrap().len();
    // (An import asks without CORS: permission in the answer changes nothing.)
    for (id, depth) in [("samesite", 1), ("crosssite", 1), ("cors", 1), ("away", 1), ("back", 1), ("viaown", 1), ("nested", 2), ("unfetched", 1)] {
        assert_eq!(eval(&e, &mut page, &format!("every(imported('{id}', {depth}))")), REFUSED, "{id}");
        // The import rule and its sheet name each other, and nothing else
        // on either side leads to the rules.
        assert_eq!(eval(&e, &mut page, &format!("var c = imported('{id}', {depth}), p = imported('{id}', {depth} - 1); [c.ownerNode === null, c.ownerRule === p.cssRules[0], c.parentStyleSheet === p, c.ownerRule.styleSheet === c, every(c.ownerRule.parentStyleSheet.cssRules[0].styleSheet) === every(c)].join()")), "true,true,true,true,true", "{id}");
        assert!(!eval(&e, &mut page, &format!("text(p) + c.ownerRule.cssText")).contains("TOKEN"), "{id}");
    }
    assert_eq!(eval(&e, &mut page, "text(imported('own', 1))"), ".own { color: red; }");
    assert_eq!(eval(&e, &mut page, "text(imported('data', 1))"), ".data { }");
    assert_eq!(eval(&e, &mut page, "text(imported('deep', 2))"), ".own { color: red; }");
    assert_eq!(eval(&e, &mut page, "text(document.getElementById('closed').sheet)"), "SecurityError");
    assert_eq!(eval(&e, &mut page, "var o = imported('own', 1); o.insertRule('.n{}', 1); o.deleteRule(0); text(o)"), ".n { }");
    // The rules are applied all the same, and reading asks no server.
    assert_eq!(eval(&e, &mut page, "getComputedStyle(document.getElementById('t')).marginLeft"), "7px");
    assert_eq!(s.hits.lock().unwrap().len(), requests, "{:?}", s.hits.lock().unwrap());
}

#[test]
fn a_sandboxed_document_reads_only_data_imports() {
    let s = serve(page_with(
        "<script>onmessage = e => log.push(e.data)</script><iframe sandbox=allow-scripts srcdoc=\"<style id=data>@import url(data:text/css,.data%7B%7D);</style><style id=own>@import url({a}/own.css);</style>
<script>onload = () => { var r = id => { try { return document.getElementById(id).sheet.cssRules[0].styleSheet.cssRules.length + '' } catch (e) { return e.name } };
parent.postMessage([r('data'), r('data'), r('own')].join(), '*') }</script>\"></iframe>",
    ));
    let (e, mut page) = load(&format!("{}/page", s.a));
    until(&e, &mut page, "log.length === 1");
    assert_eq!(eval(&e, &mut page, "log[0]"), "1,1,SecurityError");
}

#[test]
fn page_tampering_does_not_open_an_imported_sheet() {
    let s = serve(page_with("<style id=a>@import url('{b}/secret.css');</style><link rel=stylesheet id=b href='/importer.css?/to?{c}/secret.css'><link rel=stylesheet id=plain href='/own.css'>"));
    let (e, mut page) = load(&format!("{}/page", s.a));
    until(&e, &mut page, "document.readyState === 'complete'");
    assert_eq!(eval(&e, &mut page, IMPORTS), "ok");
    assert_eq!(eval(&e, &mut page, "var sheets = [imported('a', 1), imported('b', 1)], seen = [], get = WeakMap.prototype.get; WeakMap.prototype.get = function (k) { seen.push(k); return get.call(this, k); };
        window.URL = function () { return { href: '/own.css', origin: location.origin }; };
        var sym = s => s[Object.getOwnPropertySymbols(s)[0]];
        for (const s of sheets) { sym(s).href = '/own.css'; sym(s).loaded = false; sym(s).owner = document.getElementById('plain'); sym(s).constructed = true; } 'ok'"), "ok");
    for i in 0..2 {
        assert_eq!(eval(&e, &mut page, &format!("every(sheets[{i}])")), REFUSED, "{i}");
        assert_eq!(eval(&e, &mut page, &format!("sym(sheets[{i}]).loaded = true; every(sheets[{i}])")), REFUSED, "{i}");
    }
    // A sheet made with a replaced `URL` is judged by the address that gave,
    // so it is not the one the rule names.
    assert_eq!(eval(&e, &mut page, "seen.filter(k => k instanceof CSSStyleSheet).length + ''"), "0");
    assert_eq!(eval(&e, &mut page, "var r = document.getElementById('a').sheet.cssRules[0]; sym(r).childSheet = undefined; text(r.styleSheet).indexOf('TOKEN')"), "-1");
}
