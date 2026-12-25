//! Which requests a cross-origin picture makes for each kind of element,
//! what the page then sees and what gets painted: a table with the answers
//! of Chrome 159 for the same page and server, and the HTTP cache cases.

use std::io::{BufRead as _, Write as _};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PNG: &[u8] = include_bytes!("fixtures/images/half_green_40x40.png");
const WEBM: &[u8] = include_bytes!("../../media/tests/fixtures/red-av1.webm");

struct Asked {
    path: String,
    headers: Vec<(String, String)>,
}

impl Asked {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|h| h.0 == name).map(|h| h.1.as_str())
    }
}

type Reply = (&'static str, Vec<(&'static str, String)>, Vec<u8>);

fn serve(route: impl Fn(&Asked) -> Reply + Send + Sync + 'static) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let route = Arc::new(route);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let (mut stream, route) = (stream.unwrap(), route.clone());
            std::thread::spawn(move || {
                let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                if reader.read_line(&mut first).unwrap_or(0) == 0 { return; }
                let mut headers = Vec::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) <= 2 { break; }
                    if let Some((name, value)) = line.split_once(':') {
                        headers.push((name.to_ascii_lowercase(), value.trim().to_string()));
                    }
                }
                let path = first.split(' ').nth(1).unwrap_or("").to_string();
                let (status, headers, body) = route(&Asked { path, headers });
                let headers: String = headers.iter().map(|(n, v)| format!("{n}: {v}\r\n")).collect();
                let _ = write!(stream, "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(&body);
            });
        }
    });
    origin
}

/// The other origin of the same site: what it answers, by path.
fn resource(asked: &Asked, page: &str) -> Reply {
    let parts: Vec<&str> = asked.path.split('?').next().unwrap_or("").split('/').collect();
    let (kind, name, answer) = (parts[1], parts[2], parts[3]);
    let video = name == "video-anon";
    let mut headers = vec![("Content-Type", if video { "video/webm" } else { "image/png" }.to_string())];
    let allow = [("Access-Control-Allow-Origin", page.to_string()), ("Access-Control-Allow-Credentials", "true".to_string())];
    let any = ("Access-Control-Allow-Origin", "*".to_string());
    match kind {
        "r" => {
            if answer == "redir" {
                return ("302 Found", vec![("Location", format!("/r/{name}/final")), ("Cache-Control", "max-age=600".into())], Vec::new());
            }
            headers.push(("Cache-Control", "max-age=600".into()));
            if answer == "star" { headers.push(any); }
            if matches!(answer, "exact" | "final") { headers.extend(allow); }
        }
        "o" => {
            headers.push(("Cache-Control", "max-age=600".into()));
            if answer == "star" { headers.push(any); } else if asked.header("origin").is_some() { headers.extend(allow); }
            if answer == "vary" { headers.push(("Vary", "Origin".into())); }
        }
        _ => {
            headers.push(("Cache-Control", "no-cache".into()));
            headers.push(("ETag", "\"v1\"".into()));
            if asked.header("if-none-match").is_some() {
                if answer == "with" { headers.extend(allow); }
                return ("304 Not Modified", headers, Vec::new());
            }
            headers.extend(allow);
        }
    }
    let body = if video { WEBM } else { PNG };
    if let Some((from, to)) = asked.header("range").filter(|_| video).and_then(|r| r.strip_prefix("bytes=")?.split_once('-')) {
        let from: usize = from.parse().unwrap_or(0);
        let to = to.parse().unwrap_or(body.len() - 1).min(body.len() - 1);
        headers.push(("Content-Range", format!("bytes {from}-{to}/{}", body.len())));
        headers.push(("Accept-Ranges", "bytes".into()));
        return ("206 Partial Content", headers, body[from..=to].to_vec());
    }
    ("200 OK", headers, body.to_vec())
}

const PAGE: &str = r#"<!doctype html><meta charset=utf-8>
<style>body{margin:0;font:12px monospace}.v{position:absolute;width:40px;height:40px;top:20px}#flow{position:absolute;top:80px;left:0;width:300px}</style>
<div id=vis></div><div id=flow></div>
<script>
document.cookie = 'sid=1; path=/';
const B = 'OTHER';
var results = {}, done = false;
const later = [];
const turn = () => new Promise(r => setTimeout(r, 0));
function ev(el, ok, ms) { return new Promise(r => { el.addEventListener(ok, () => r(ok)); el.addEventListener('error', () => r('error')); setTimeout(() => r('none'), ms || 10000); }); }
function readable(el) {
  try { const c = document.createElement('canvas'); c.width = c.height = 40; const x = c.getContext('2d'); x.drawImage(el, 0, 0, 40, 40);
    const d = x.getImageData(0, 0, 40, 40).data; for (let i = 3; i < d.length; i += 4) if (d[i]) return 'yes'; return 'blank'; }
  catch (e) { return e.name === 'SecurityError' ? 'tainted' : e.name; }
}
const rt = (u, w) => (w || window).performance.getEntriesByName(u).length;
const seen = (event, width, canvas) => `${event} w${width} ${canvas}`;
const alone = s => s.replace(/ -$/, '');
let box = 0;
function visual() { const d = document.createElement('div'); d.className = 'v'; d.style.left = (20 + 45 * box++) + 'px'; vis.appendChild(d); return d; }
const hidden = e => { e.style.cssText = 'position:absolute;left:-200px;top:300px;width:40px;height:40px'; document.body.appendChild(e); return e; };
async function img(url, co, set) {
  const i = new Image(); const p = ev(i, 'load'); if (co !== null) i.crossOrigin = co; (set || (i => i.src = url))(i); const r = await p; hidden(i);
  return seen(r, i.naturalWidth, r === 'load' ? readable(i) : '-');
}
const elements = {
  'img-anon': u => img(u, 'anonymous'),
  'img-cred': u => img(u, 'use-credentials'),
  'srcset': u => img(u, 'anonymous', i => i.srcset = u + ' 1x'),
  'picture': async u => { const p = document.createElement('picture'), s = document.createElement('source'), i = document.createElement('img');
    s.srcset = u; i.crossOrigin = 'anonymous'; p.append(s, i); const w = ev(i, 'load'); hidden(p); i.src = '/unused'; const r = await w;
    return seen(r, i.naturalWidth, r === 'load' ? readable(i) : '-'); },
  'svg-image': async u => { const ns = 'http://www.w3.org/2000/svg', s = document.createElementNS(ns, 'svg'), i = document.createElementNS(ns, 'image');
    i.setAttribute('crossorigin', 'anonymous'); i.setAttribute('width', 40); i.setAttribute('height', 40); const w = ev(i, 'load', 500); i.setAttribute('href', u); s.append(i); hidden(s); const r = await w;
    return r === 'load' ? r + ' ' + readable(i) : r; },
  'video-anon': async u => { const v = document.createElement('video'); v.muted = true; v.preload = 'auto'; v.crossOrigin = 'anonymous'; const w = ev(v, 'loadeddata'); v.src = u; hidden(v); const r = await w;
    return seen(r, v.videoWidth, r === 'loadeddata' ? readable(v) : '-'); },
  'video-poster': async u => { const v = document.createElement('video'); v.muted = true; v.crossOrigin = 'anonymous'; v.width = v.height = 40; v.poster = u; visual().appendChild(v); return ''; },
  'css-background': async u => { const d = visual(); d.style.backgroundImage = `url("${u}")`; d.style.backgroundRepeat = 'no-repeat'; return ''; },
  'css-mask': async u => { const d = visual(); d.style.background = 'rgb(0,128,0)'; d.style.maskImage = `url("${u}")`; d.style.maskRepeat = 'no-repeat'; return ''; },
  'css-shape': async u => { const c = document.createElement('div'); c.style.cssText = 'height:42px;clear:both'; const f = document.createElement('div'); f.style.cssText = 'float:left;width:40px;height:40px'; f.style.shapeOutside = `url("${u}")`;
    const s = document.createElement('span'); s.textContent = 'x'; c.append(f, s); flow.appendChild(c);
    later.push([u, () => 'text at ' + Math.round(s.getBoundingClientRect().left - c.getBoundingClientRect().left)]); return ''; },
};
(async () => {
  for (const [name, run] of Object.entries(elements)) for (const answer of ['none', 'star', 'exact', 'redir']) {
    const u = `${B}/r/${name}/${answer}`, key = name + '/' + answer;
    let text; try { text = alone(await run(u)); } catch (e) { text = 'JS ' + e.message; }
    await turn();
    results[key] = [text, () => rt(u)];
  }
  for (const [label, seq, varies] of [['plain-then-cors', [null, 'anonymous'], ['vary', 'novary', 'star']], ['cors-then-plain', ['anonymous', null], ['vary', 'novary']]]) for (const vary of varies) {
    const u = `${B}/o/${label}/${vary}`, out = [];
    for (const co of seq) { out.push(await img(u, co)); await turn(); }
    results['order ' + label + '/' + vary] = [out.join(' > '), () => rt(u)];
  }
  for (const [label, seq] of [['cors-cors', ['anonymous', 'anonymous']], ['plain-cors', [null, 'anonymous']]]) for (const acao of ['with', 'without']) {
    const u = `${B}/c/${label}/${acao}`, out = [await img(u, seq[0])]; await turn();
    const f = document.createElement('iframe'); f.style.cssText = 'position:absolute;left:-400px'; document.body.appendChild(f);
    const w = f.contentWindow, i = w.document.createElement('img'), p = ev(i, 'load'); if (seq[1] !== null) i.crossOrigin = seq[1]; i.src = u; w.document.body.appendChild(i); const r = await p;
    out.push(seen(r, i.naturalWidth, r === 'load' ? readable(i) : '-')); await turn();
    results['304 ' + label + '/' + acao + '-acao'] = [out.join(' > '), () => rt(u) + '+' + rt(u, w)];
  }
  // Stored without CORS, revalidated for CORS by the same document: the
  // stored headers, updated by the 304, are what is checked.
  { const u = `${B}/c/same-doc/without`, out = [await img(u, null)]; await turn(); out.push(await img(u, 'anonymous'));
    results['304 same-doc/without-acao'] = [out.join(' > '), () => rt(u)]; }
  done = true;
})();
function answer(name) {
  const [text, entries] = results[name];
  const shape = later.find(l => l[0] === `${B}/r/${name}`);
  return [shape ? shape[1]() : text, entries()];
}
</script>"#;

/// Chrome 159's answers. `N[..]`: the requests (mode, `+O` with `Origin`,
/// `+C` with the cookie, `inm` revalidating); then the event, natural width
/// and whether a canvas reads it; `paint`: the two halves of the box (only
/// the left one of the picture has pixels); `rt`: Resource Timing entries.
/// The known gaps have this engine's answer, with Chrome's beside it.
const TABLE: &[(&str, &str)] = &[
    ("img-anon/none", "1[cors +O] error w0 rt1"),
    ("img-anon/star", "1[cors +O] load w40 yes rt1"),
    ("img-anon/exact", "1[cors +O] load w40 yes rt1"),
    ("img-anon/redir", "1[cors +O] error w0 rt1"),
    ("img-cred/none", "1[cors +O +C] error w0 rt1"),
    ("img-cred/star", "1[cors +O +C] error w0 rt1"),
    ("img-cred/exact", "1[cors +O +C] load w40 yes rt1"),
    ("img-cred/redir", "1[cors +O +C] error w0 rt1"),
    ("srcset/none", "1[cors +O] error w0 rt1"),
    ("srcset/star", "1[cors +O] load w40 yes rt1"),
    ("srcset/exact", "1[cors +O] load w40 yes rt1"),
    ("srcset/redir", "1[cors +O] error w0 rt1"),
    ("picture/none", "1[cors +O] error w0 rt1"),
    ("picture/star", "1[cors +O] load w40 yes rt1"),
    ("picture/exact", "1[cors +O] load w40 yes rt1"),
    ("picture/redir", "1[cors +O] error w0 rt1"),
    ("svg-image/none", "0[] none rt0"),  // Known gap. Chrome: 1[cors +O] error rt1
    ("svg-image/star", "0[] none rt0"),  // Known gap. Chrome: 1[cors +O] load yes rt1
    ("svg-image/exact", "0[] none rt0"),  // Known gap. Chrome: 1[cors +O] load yes rt1
    ("svg-image/redir", "0[] none rt0"),  // Known gap. Chrome: 1[cors +O] error rt1
    ("video-anon/none", "1[cors +O] error w0 rt1"),
    ("video-anon/star", "1[cors +O] loadeddata wVIDEO yes rt1"),
    ("video-anon/exact", "1[cors +O] loadeddata wVIDEO yes rt1"),
    ("video-anon/redir", "1[cors +O] error w0 rt1"),
    ("video-poster/none", "1[cors +O] paint -- rt1"),
    ("video-poster/star", "1[cors +O] paint G- rt1"),
    ("video-poster/exact", "1[cors +O] paint G- rt1"),
    ("video-poster/redir", "1[cors +O] paint -- rt1"),
    ("css-background/none", "1[no-cors +C] paint G- rt1"),
    ("css-background/star", "1[no-cors +C] paint G- rt1"),
    ("css-background/exact", "1[no-cors +C] paint G- rt1"),
    ("css-background/redir", "2[no-cors +C; no-cors +C] paint G- rt1"),
    ("css-mask/none", "1[cors +O] paint -- rt1"),
    ("css-mask/star", "1[cors +O] paint G- rt1"),
    ("css-mask/exact", "1[cors +O] paint G- rt1"),
    ("css-mask/redir", "1[cors +O] paint -- rt1"),
    ("css-shape/none", "1[cors +O] text at 40 rt1"),
    ("css-shape/star", "1[cors +O] text at 20 rt1"),
    ("css-shape/exact", "1[cors +O] text at 20 rt1"),
    ("css-shape/redir", "1[cors +O] text at 40 rt1"),
    ("order plain-then-cors/vary", "2[no-cors +C; cors +O] load w40 tainted > load w40 yes rt2"),
    ("order plain-then-cors/novary", "1[no-cors +C] load w40 tainted > error w0 - rt2"),
    ("order plain-then-cors/star", "1[no-cors +C] load w40 tainted > load w40 yes rt2"),  // (Entries: not measured in Chrome.)
    ("order cors-then-plain/vary", "2[cors +O; no-cors +C] load w40 yes > load w40 tainted rt2"),
    ("order cors-then-plain/novary", "1[cors +O] load w40 yes > load w40 tainted rt2"),
    ("304 cors-cors/with-acao", "1[cors +O] load w40 yes > load w40 TypeError rt1+0"),  // Known gap. Chrome: 2[cors +O; cors +O inm] load w40 yes > load w40 yes rt1+1
    ("304 cors-cors/without-acao", "1[cors +O] load w40 yes > load w40 TypeError rt1+0"),  // Known gap. Chrome: 2[cors +O; cors +O inm] load w40 yes > load w40 yes rt1+1
    ("304 plain-cors/with-acao", "2[no-cors +C; cors +O inm] load w40 tainted > load w40 TypeError rt1+1"),  // Known gap. Chrome: 2[no-cors +C; cors +O inm] load w40 tainted > load w40 yes rt1+1
    ("304 plain-cors/without-acao", "2[no-cors +C; cors +O inm] load w40 tainted > load w40 TypeError rt1+1"),  // Known gap. Chrome: 2[no-cors +C; cors +O inm] load w40 tainted > load w40 yes rt1+1
    ("304 same-doc/without-acao", "2[no-cors +C; cors +O inm] load w40 tainted > load w40 yes rt2"),
];

/// Of the video in this test.
const VIDEO_WIDTH: &str = "64";

#[test]
fn cross_origin_pictures_are_asked_for_as_chrome_asks() {
    let log: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let origin: Arc<Mutex<String>> = Arc::default();
    let (seen, page_origin) = (log.clone(), origin.clone());
    let other = serve(move |asked| {
        let mut what = asked.header("sec-fetch-mode").unwrap_or("nomode").to_string();
        if asked.header("origin").is_some() { what += " +O"; }
        if asked.header("cookie").is_some() { what += " +C"; }
        if asked.header("if-none-match").is_some() { what += " inm"; }
        let path = asked.path.split('?').next().unwrap_or("").replace("/final", "/redir");
        seen.lock().unwrap().push((path, what));
        resource(asked, &page_origin.lock().unwrap())
    });
    let page = PAGE.replace("OTHER", &other);
    let own = serve(move |asked| match asked.path.as_str() {
        "/" => ("200 OK", vec![("Content-Type", "text/html".into()), ("Cache-Control", "no-store".into())], page.clone().into_bytes()),
        _ => ("404 Not Found", Vec::new(), Vec::new()),
    });
    *origin.lock().unwrap() = own.clone();

    let mut engine = rabbithole_engine::Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    engine.loader.fetcher.cookies = Some(Arc::new(Mutex::new(rabbithole_net::cookies::CookieJar::new())));
    let mut page = engine.load(&format!("{own}/"), rabbithole_engine::Viewport { width: 640.0, height: 480.0 }).unwrap();
    let end = Instant::now() + Duration::from_secs(60);
    // Until the script is through and no image request is left.
    let mut idle = 0;
    while idle < 50 {
        assert!(Instant::now() < end, "did not finish: {}", engine.eval_in_page(&mut page, "Object.keys(results).join()"));
        engine.tick(&mut page);
        idle = if engine.eval_in_page(&mut page, "done") == "true" && page.images_in_flight() == 0 { idle + 1 } else { 0 };
        std::thread::sleep(Duration::from_millis(2));
    }
    let mut canvas = rabbithole_gfx::Canvas::new(640, 480);
    engine.render(&page, &mut canvas, 0.0, 0.0);
    let green = |x: u32, y: u32| {
        let p = canvas.data[(y * canvas.width + x) as usize];
        let (a, g, b) = ((p >> 16) & 255, (p >> 8) & 255, p & 255);
        if g > 90 && a < 60 && b < 60 { 'G' } else { '-' }
    };
    let mut boxes = 0;
    let mut wrong = Vec::new();
    for &(name, expected) in TABLE {
        let path = match name.split_once(' ') {
            Some(("order", rest)) => format!("/o/{rest}"),
            Some((_, rest)) => format!("/c/{}", rest.trim_end_matches("-acao")),
            None => format!("/r/{name}"),
        };
        let answer = engine.eval_in_page(&mut page, &format!("answer('{name}').join('|')"));
        let answer = answer.trim_matches('\'');
        let (text, entries) = answer.split_once('|').unwrap_or((answer, "?"));
        let requests: Vec<String> = log.lock().unwrap().iter().filter(|r| r.0 == path).map(|r| r.1.clone()).collect();
        let mut got = format!("{}[{}]", requests.len(), requests.join("; "));
        if !text.is_empty() {
            got += &format!(" {text}");
        }
        if ["video-poster", "css-background", "css-mask"].iter().any(|k| name.starts_with(k)) {
            let x = 20 + 45 * boxes;
            got += &format!(" paint {}{}", green(x + 10, 30), green(x + 30, 30));
            boxes += 1;
        }
        got += &format!(" rt{entries}");
        let expected = expected.replace("VIDEO", VIDEO_WIDTH);
        if got != expected {
            wrong.push(format!("{name}\n  got      {got}\n  expected {expected}"));
        }
    }
    assert!(wrong.is_empty(), "{} of {}:\n{}", wrong.len(), TABLE.len(), wrong.join("\n"));
}

/// Loads `url`, waits until its script has set `done` and no image request
/// is left, and returns the engine and page.
fn settle(url: &str) -> (rabbithole_engine::Engine, rabbithole_engine::Page) {
    let mut engine = rabbithole_engine::Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let mut page = engine.load(url, rabbithole_engine::Viewport { width: 640.0, height: 480.0 }).unwrap();
    let end = Instant::now() + Duration::from_secs(30);
    let mut idle = 0;
    while idle < 50 {
        assert!(Instant::now() < end, "did not finish: {:?}", page.take_console());
        engine.tick(&mut page);
        idle = if engine.eval_in_page(&mut page, "done") == "true" && page.images_in_flight() == 0 { idle + 1 } else { 0 };
        std::thread::sleep(Duration::from_millis(2));
    }
    (engine, page)
}

/// The two halves of each of the first `boxes` 40x40 boxes of a row.
fn paint(engine: &rabbithole_engine::Engine, page: &rabbithole_engine::Page, boxes: u32) -> String {
    let mut canvas = rabbithole_gfx::Canvas::new(640, 480);
    engine.render(page, &mut canvas, 0.0, 0.0);
    let green = |x: u32| {
        let p = canvas.data[(20 * canvas.width + x) as usize];
        let (a, g, b) = ((p >> 16) & 255, (p >> 8) & 255, p & 255);
        if g > 90 && a < 60 && b < 60 { 'G' } else { '-' }
    };
    (0..boxes).map(|n| format!("{}{}", green(40 * n + 10), green(40 * n + 30))).collect::<Vec<_>>().join(" ")
}

const BOXES: &str = "<!doctype html><style>body{margin:0;width:640px}div,video{float:left;width:40px;height:40px;mask-repeat:no-repeat;background-repeat:no-repeat}</style>";

/// An origin serving the picture, without CORS headers, and `page`; counts
/// the requests for pictures.
fn plain_origin(page: impl Fn(&str) -> String + Send + Sync + 'static) -> (String, Arc<Mutex<Vec<String>>>) {
    let log: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = log.clone();
    let origin = serve(move |asked| {
        if asked.path.starts_with("/p/") {
            seen.lock().unwrap().push(asked.path.clone());
            // (Long enough for both requests of a pair to be under way.)
            std::thread::sleep(Duration::from_millis(20));
            let cache = if asked.path.contains("nostore") { "no-store" } else { "max-age=600" };
            return ("200 OK", vec![("Content-Type", "image/png".into()), ("Cache-Control", cache.into())], PNG.to_vec());
        }
        ("200 OK", vec![("Content-Type", "text/html".into()), ("Cache-Control", "no-store".into())], page(&asked.path).into_bytes())
    });
    (origin, log)
}

/// Without the header, a mask paints nothing and a `crossorigin` image fails,
/// whatever was loaded from the same URL without CORS before or after.
#[test]
fn what_is_loaded_without_cors_answers_no_cors_request() {
    let (other, _) = plain_origin(|_| String::new());
    let page = format!(
        "{BOXES}<div id=a></div><div id=b></div><div id=c></div><div id=d></div><script>var done = false;
        const O = '{other}/p/', at = (id, name, what) => {{ document.getElementById(id).style.cssText = what === 'mask' ? `background:rgb(0,128,0);mask-image:url(${{O}}${{name}})` : `background-image:url(${{O}}${{name}})`; }};
        const img = (name, co) => new Promise(r => {{ const i = new Image(); if (co) i.crossOrigin = co; i.onload = () => r('load'); i.onerror = () => r('error'); i.src = O + name; }});
        var answers;
        (async () => {{
          await img('one', null); at('a', 'one', 'background'); at('b', 'one', 'mask');
          at('c', 'two', 'mask'); at('d', 'two', 'background');
          answers = [await img('three', null), await img('three', 'anonymous'), await img('four', 'anonymous'), await img('four', null)].join();
          done = true;
        }})();</script>"
    );
    let (own, _) = plain_origin(move |_| page.clone());
    let (mut engine, mut page) = settle(&format!("{own}/"));
    assert_eq!(engine.eval_in_page(&mut page, "answers"), "'load,error,error,load'");
    assert_eq!(paint(&engine, &page, 4), "G- -- -- G-");
}

/// A picture of the page's own origin asked for with and without
/// `crossorigin`: one request on the network if it may be kept.
#[test]
fn a_same_origin_picture_is_asked_for_once_if_it_may_be_kept() {
    let (own, log) = plain_origin(|_| {
        "<!doctype html><script>var done = false, answers = [];
        const img = (name, co) => new Promise(r => { const i = new Image(); if (co) i.crossOrigin = co; i.onload = () => r('load'); i.onerror = () => r('error'); i.src = '/p/' + name; });
        (async () => {
          answers.push(await img('plain-first', null), await img('plain-first', 'anonymous'));
          answers.push(await img('cors-first', 'anonymous'), await img('cors-first', null));
          answers.push(...await Promise.all([img('together', null), img('together', 'anonymous')]));
          answers.push(await img('nostore', null), await img('nostore', 'anonymous'));
          done = true;
        })();</script>".into()
    });
    let (mut engine, mut page) = settle(&format!("{own}/"));
    assert_eq!(engine.eval_in_page(&mut page, "answers.join()"), "'load,load,load,load,load,load,load,load'");
    let mut asked = log.lock().unwrap().clone();
    asked.sort();
    assert_eq!(asked, ["/p/cors-first", "/p/nostore", "/p/nostore", "/p/plain-first", "/p/together"]);
}

/// A `shape-outside` image shows its alpha channel through layout: the lines
/// follow it only when the response allows the page's origin, also after a
/// redirect to another origin. Otherwise the float keeps its box.
#[test]
fn a_shape_image_is_used_only_when_the_response_allows_the_page() {
    let page_origin: Arc<Mutex<String>> = Arc::default();
    let allowed = page_origin.clone();
    let other = serve(move |asked| {
        let mut headers = vec![("Content-Type", "image/png".into()), ("Cache-Control", "no-store".into())];
        let allow = match asked.path.as_str() {
            "/star" => Some("*".to_string()),
            "/exact" => Some(allowed.lock().unwrap().clone()),
            "/another" => Some("http://another.example".to_string()),
            _ => None,
        };
        headers.extend(allow.map(|a| ("Access-Control-Allow-Origin", a)));
        ("200 OK", headers, PNG.to_vec())
    });
    let remote = other.clone();
    let own = serve(move |asked| {
        if asked.path == "/same" {
            return ("200 OK", vec![("Content-Type", "image/png".into())], PNG.to_vec());
        }
        if let Some(to) = asked.path.strip_prefix("/redirect") {
            return ("302 Found", vec![("Location", format!("{remote}{to}"))], Vec::new());
        }
        let floats: String = ["/same".to_string(), format!("{remote}/none"), format!("{remote}/star"), format!("{remote}/exact"), format!("{remote}/another"), "/redirect/none".into(), "/redirect/star".into()]
            .iter()
            .map(|u| format!("<div style='height:42px;clear:both'><div style='float:left;width:40px;height:40px;shape-outside:url({u})'></div><span>x</span></div>"))
            .collect();
        let page = format!("<!doctype html><style>body{{margin:0;font:12px monospace}}</style>{floats}<script>var done = true;</script>");
        ("200 OK", vec![("Content-Type", "text/html".into()), ("Cache-Control", "no-store".into())], page.into_bytes())
    });
    *page_origin.lock().unwrap() = own.clone();
    let (mut engine, mut page) = settle(&format!("{own}/"));
    let offsets = "[...document.querySelectorAll('span')].map(s => Math.round(s.getBoundingClientRect().left - s.parentNode.getBoundingClientRect().left)).join()";
    assert_eq!(engine.eval_in_page(&mut page, offsets), "'20,40,20,20,40,40,20'");
}

/// Masks of the page's own: a `data:` URL, a file of its origin, a `blob:`
/// URL, and an SVG `<mask>` named by fragment.
#[test]
fn masks_of_the_pages_own_keep_painting() {
    let data = "data:image/svg+xml,<svg xmlns='http://www.w3.org/2000/svg' width='40' height='40'><rect width='20' height='40'/></svg>";
    let (own, _) = plain_origin(move |_| {
        format!(
            "{BOXES}<div style=\"background:rgb(0,128,0);mask-image:url(&quot;{data}&quot;)\"></div><div style=\"background:rgb(0,128,0);mask-image:url(/p/same)\"></div><div id=blob style=\"background:rgb(0,128,0)\"></div><div style=\"background:rgb(0,128,0);mask:url(#m)\"></div>
            <div id=blobbg></div><svg width=0 height=0><mask id=m maskContentUnits=objectBoundingBox><rect width=0.5 height=1 fill=white /></mask></svg>
            <script>var done = false; fetch('/p/blobbed').then(r => r.blob()).then(b => {{ document.getElementById('blob').style.maskImage = `url(${{URL.createObjectURL(b)}})`; document.getElementById('blobbg').style.backgroundImage = `url(${{URL.createObjectURL(b)}})`; done = true; }});</script>"
        )
    });
    let (engine, page) = settle(&format!("{own}/"));
    // Known gap, as before: CSS images from a `blob:` URL (the third box and
    // the fifth, a background) are not loaded at all.
    assert_eq!(paint(&engine, &page, 5), "G- G- -- G- --");
}

/// A page opened from a file keeps the mask file beside it, as before
/// (Chrome 159 refuses it and paints nothing).
#[test]
fn a_file_page_keeps_the_mask_beside_it() {
    let dir = std::env::temp_dir().join(format!("rabbithole-mask-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("m.png"), PNG).unwrap();
    std::fs::write(dir.join("page.html"), format!("{BOXES}<div style=\"background:rgb(0,128,0);mask-image:url(m.png)\"></div><script>var done = true;</script>")).unwrap();
    let url = format!("file:///{}", dir.join("page.html").to_string_lossy().replace('\\', "/").trim_start_matches('/'));
    let (engine, page) = settle(&url);
    let painted = paint(&engine, &page, 1);
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(painted, "G-");
}

/// A mask image only an animation shows keeps its picture and is asked for
/// once.
#[test]
fn an_animated_mask_image_is_kept() {
    let (own, log) = plain_origin(|_| {
        format!(
            "{BOXES}<style>@keyframes m {{ 0%, 100% {{ mask-image: url(/p/frame) }} }} #a {{ background: rgb(0,128,0); mask-image: url(/p/base); animation: m 1000s step-end infinite }}</style><div id=a></div><p id=p></p>
            <script>var done = false; let n = 0; const turn = () => {{ document.getElementById('p').className = 'c' + n; p.style.color = n % 2 ? 'red' : 'blue'; if (++n < 30) requestAnimationFrame(turn); else done = true; }}; requestAnimationFrame(turn);</script>"
        )
    });
    let (engine, page) = settle(&format!("{own}/"));
    assert_eq!(paint(&engine, &page, 1), "G-");
    assert_eq!(log.lock().unwrap().iter().filter(|p| *p == "/p/frame").count(), 1);
}

/// A video whose `crossorigin` changes after its poster arrived asks for it
/// again, in the new mode.
#[test]
fn a_video_asks_for_its_poster_again_when_crossorigin_changes() {
    let (other, log) = plain_origin(|_| String::new());
    let (own, _) = plain_origin(move |_| {
        format!("{BOXES}<video poster=\"{other}/p/poster-nostore\"></video><script>var done = false; setTimeout(() => done = true, 100);</script>")
    });
    let (mut engine, mut page) = settle(&format!("{own}/"));
    assert_eq!(paint(&engine, &page, 1), "G-");
    engine.eval_in_page(&mut page, "done = false; document.querySelector('video').crossOrigin = 'anonymous'; setTimeout(() => done = true, 100)");
    let end = Instant::now() + Duration::from_secs(20);
    while engine.eval_in_page(&mut page, "done") != "true" || page.images_in_flight() != 0 || paint(&engine, &page, 1) != "--" {
        assert!(Instant::now() < end, "poster still painted: {}", paint(&engine, &page, 1));
        engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(log.lock().unwrap().len(), 2);
}
