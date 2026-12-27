//! A canvas gives back the pixels of an image or video only to a document
//! that may read the response they came from (HTML "origin-clean", Fetch
//! response tainting). Each case loads a source and tries to read it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::io::{BufRead as _, Write as _};
use std::time::{Duration, Instant};

const PNG: &[u8] = include_bytes!("fixtures/images/red_20x10.png");
const GREEN_MP4: &[u8] = include_bytes!("../../media/tests/fixtures/green-h264-frag.mp4");
const BLUE_WEBM: &[u8] = include_bytes!("../../media/tests/fixtures/blue-vp9.webm");
const WEBM: &[u8] = include_bytes!("../../media/tests/fixtures/red-av1.webm");

type Reply = (&'static str, String, Vec<u8>);

/// Serves `route(path, Origin header)`: status, extra headers, body.
fn serve(route: impl Fn(&str, Option<&str>, &str) -> Reply + Send + Sync + 'static) -> String {
    serve_headers(move |path, header, own| route(path, header("origin"), own))
}

/// The same, with the path and the `Cookie` header.
fn serve_cookies(route: impl Fn(&str, &str) -> Reply + Send + Sync + 'static) -> String {
    serve_headers(move |path, header, _| route(path, header("cookie").unwrap_or("")))
}

fn serve_headers(route: impl for<'a> Fn(&str, &dyn Fn(&str) -> Option<&'a str>, &str) -> Reply + Send + Sync + 'static) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let route = std::sync::Arc::new(route);
    let own = origin.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let (route, own) = (route.clone(), own.clone());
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
                let header = |name: &str| headers.iter().find(|h| h.0 == name).map(|h| h.1.as_str());
                let (status, headers, body) = route(&path, &header, &own);
                let _ = write!(stream, "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(&body);
            });
        }
    });
    origin
}

fn found(to: String) -> Reply { ("302 Found", format!("Location: {to}\r\nAccess-Control-Allow-Origin: *\r\n"), Vec::new()) }
fn ok(mime: &str, more: &str, body: &[u8]) -> Reply { ("200 OK", format!("Content-Type: {mime}\r\n{more}"), body.to_vec()) }
fn missing() -> Reply { ("404 Not Found", String::new(), Vec::new()) }

fn svg(inner: &str) -> Vec<u8> {
    format!("<svg xmlns='http://www.w3.org/2000/svg' width='20' height='10'>{inner}</svg>").into_bytes()
}

/// Another origin: plain, and answering CORS requests (`/cors` for any
/// origin without credentials, `/credentials` also with them,
/// `/listed` for the asking origin without credentials).
fn other_origin() -> String {
    serve(|path, origin, _| {
        if let Some(to) = path.strip_prefix("/bounce?to=") { return found(to.to_string()); }
        if let Some(to) = path.strip_prefix("/bare?to=") { return ("302 Found", format!("Location: {to}\r\n"), Vec::new()); }
        let mut cors = "Vary: Origin\r\n".to_string();
        if let Some(origin) = origin {
            if path.starts_with("/cors") { cors += "Access-Control-Allow-Origin: *\r\n"; }
            if path.starts_with("/listed") { cors += &format!("Access-Control-Allow-Origin: {origin}\r\n"); }
            if path.starts_with("/credentials") { cors += &format!("Access-Control-Allow-Origin: {origin}\r\nAccess-Control-Allow-Credentials: true\r\n"); }
        }
        let name = path.split('?').next().unwrap_or("");
        if name.ends_with(".webm") { ok("video/webm", &cors, WEBM) }
        else if name.ends_with(".svg") { ok("image/svg+xml", &cors, &svg("<rect width='20' height='10'/>")) }
        else { ok("image/png", &cors, PNG) }
    })
}

/// Runs `cases` (the entries of a JS object of async functions) in a page of
/// its own origin; returns `name:verdict` for each, sorted.
fn run(cases: &str) -> String {
    sorted(open(cases))
}

/// The page of [`run`] once its cases are done.
fn open(cases: &str) -> (rabbithole_engine::Engine, rabbithole_engine::Page) {
    let other = other_origin();
    let cases = cases.replace("OTHER", &other);
    let page = format!("<!doctype html><body><script>{}</script><script>main({{{cases}}})</script>", LIBRARY.replace("OTHER", &other));
    let elsewhere = other.clone();
    let origin = serve(move |path, _, own| {
        let name = path.split('?').next().unwrap_or("");
        match name {
            "/" => ok("text/html", "", page.as_bytes()),
            "/frame.html" => ok("text/html", "", page.split("<script>main(").next().unwrap().as_bytes()),
            "/own.png" => ok("image/png", "", PNG),
            "/own.webm" => ok("video/webm", "", WEBM),
            "/blue.webm" => ok("video/webm", "", BLUE_WEBM),
            "/green.mp4" => ok("video/mp4", "", GREEN_MP4),
            "/own.svg" => ok("image/svg+xml", "", &svg("<rect width='20' height='10'/>")),
            "/references.svg" => ok("image/svg+xml", "", &svg(&format!("<image href='{elsewhere}/plain.png' width='20' height='10'/><foreignObject width='20' height='10'><img xmlns='http://www.w3.org/1999/xhtml' src='{elsewhere}/plain.png'/></foreignObject>"))),
            "/away.png" => found(format!("{elsewhere}/plain.png?away")),
            "/from-worker.png" => found(format!("{elsewhere}/plain.png?from-worker")),
            "/away.webm" => found(format!("{elsewhere}/plain.webm?away")),
            "/back.png" => found(format!("{elsewhere}/bounce?to={own}/own.png?back")),
            "/sw.js" => ok("text/javascript", "", SERVICE_WORKER.replace("OTHER", &elsewhere).as_bytes()),
            _ => missing(),
        }
    });
    settled(&format!("{origin}/"))
}

/// Loads `url` and waits for its `done`; returns `out` sorted.
fn collect(url: &str) -> String {
    sorted(settled(url))
}

fn sorted((mut engine, mut page): (rabbithole_engine::Engine, rabbithole_engine::Page)) -> String {
    engine.eval_in_page(&mut page, "out.sort().join(' ')").trim_matches('\'').to_string()
}

/// Loads `url` and waits for its `done`.
fn settled(url: &str) -> (rabbithole_engine::Engine, rabbithole_engine::Page) {
    let mut engine = rabbithole_engine::Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    engine.loader.fetcher.cookies = Some(std::sync::Arc::new(std::sync::Mutex::new(rabbithole_net::cookies::CookieJar::new())));
    let mut page = engine.load(url, rabbithole_engine::Viewport { width: 640.0, height: 480.0 }).unwrap();
    let end = Instant::now() + Duration::from_secs(20);
    while engine.eval_in_page(&mut page, "done") != "true" {
        assert!(Instant::now() < end, "did not finish: {} {:?}", engine.eval_in_page(&mut page, "out.join(' ')"), page.take_console());
        engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(2));
    }
    (engine, page)
}

const SERVICE_WORKER: &str = r#"
onactivate = e => e.waitUntil(clients.claim());
onfetch = e => {
  const url = new URL(e.request.url);
  if (url.pathname !== '/from-worker.png') return;
  const how = url.search.slice(1);
  if (how === 'opaque') e.respondWith(fetch('OTHER/plain.png?sw', { mode: 'no-cors' }));
  if (how === 'cors') e.respondWith(fetch('OTHER/cors.png?sw'));
  if (how === 'basic') e.respondWith(fetch('/own.png?sw'));
};
"#;

const LIBRARY: &str = r#"
var out = [], done = false;
function canvas() { const c = document.createElement('canvas'); c.width = 20; c.height = 10; return c; }
/// 'yes' or 'no' (SecurityError); anything else is an error of the test.
function may(read) { try { read(); return 'yes'; } catch (e) { if (e.name === 'SecurityError') return 'no'; throw e; } }
function exports(c) {
  return [may(() => c.getContext('2d').getImageData(0, 0, 1, 1)), may(() => c.toDataURL()), may(() => c.toBlob(() => {}))];
}
function textures(source) {
  const answers = [];
  for (const [kind, three] of [['webgl', false], ['webgl2', true]]) {
    const gl = canvas().getContext(kind);
    if (!gl) throw new Error('no ' + kind);
    gl.bindTexture(gl.TEXTURE_2D, gl.createTexture());
    answers.push(may(() => gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, source)));
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, 64, 64, 0, gl.RGBA, gl.UNSIGNED_BYTE, null);
    answers.push(may(() => gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, gl.RGBA, gl.UNSIGNED_BYTE, source)));
    if (three) {
      gl.bindTexture(gl.TEXTURE_2D_ARRAY, gl.createTexture());
      answers.push(may(() => gl.texImage3D(gl.TEXTURE_2D_ARRAY, 0, gl.RGBA, 20, 10, 1, 0, gl.RGBA, gl.UNSIGNED_BYTE, source)));
    }
  }
  return answers;
}
/// Every way of reading `source` back: 'read' or 'no' if they agree.
async function verdict(source) {
  const answers = [];
  const drawn = canvas(); drawn.getContext('2d').drawImage(source, 0, 0);
  answers.push(...exports(drawn), may(() => drawn.captureStream()));
  // Through another canvas.
  const copy = canvas(); copy.getContext('2d').drawImage(drawn, 0, 0);
  answers.push(...exports(copy));
  const patterned = canvas(), context = patterned.getContext('2d');
  context.fillStyle = context.createPattern(source, 'repeat'); context.fillRect(0, 0, 20, 10);
  answers.push(...exports(patterned));
  const bitmap = await createImageBitmap(source);
  const fromBitmap = canvas(); fromBitmap.getContext('2d').drawImage(bitmap, 0, 0);
  answers.push(...exports(fromBitmap));
  const moved = canvas(); moved.getContext('bitmaprenderer').transferFromImageBitmap(await createImageBitmap(source));
  answers.push(may(() => moved.toDataURL()));
  const off = new OffscreenCanvas(20, 10), offContext = off.getContext('2d');
  offContext.drawImage(source, 0, 0);
  answers.push(may(() => offContext.getImageData(0, 0, 1, 1)));
  answers.push(await off.convertToBlob().then(() => 'yes', e => e.name === 'SecurityError' ? 'no' : e.name));
  const transferred = off.transferToImageBitmap();
  const fromTransfer = canvas(); fromTransfer.getContext('2d').drawImage(transferred, 0, 0);
  answers.push(may(() => fromTransfer.toDataURL()));
  answers.push(...textures(source), ...textures(drawn), ...textures(bitmap));
  const distinct = [...new Set(answers)];
  return distinct.length === 1 ? (distinct[0] === 'yes' ? 'read' : distinct[0]) : answers.join(',');
}
function loaded(element) {
  return new Promise((resolve, reject) => { element.onload = () => resolve(element); element.onerror = () => reject(new Error('load error')); });
}
function image(url, crossOrigin) {
  const img = new Image();
  if (crossOrigin !== undefined) img.crossOrigin = crossOrigin;
  const done = loaded(img);
  img.src = url;
  return done;
}
function video(url, crossOrigin) {
  const v = document.createElement('video');
  if (crossOrigin !== undefined) v.crossOrigin = crossOrigin;
  v.muted = true; v.loop = true; v.width = 20; v.height = 10;
  return new Promise((resolve, reject) => {
    v.onerror = () => reject(new Error('media error'));
    v.requestVideoFrameCallback(() => resolve(v));
    v.src = url;
    document.body.appendChild(v);
    v.play();
  });
}
function markup(html) {
  const div = document.createElement('div');
  div.innerHTML = html;
  const img = div.querySelector('img');
  const done = loaded(img);
  document.body.appendChild(div);
  return done;
}
async function main(cases) {
  for (const [name, source] of Object.entries(cases)) {
    try {
      const value = await source();
      out.push(name + ':' + (typeof value === 'string' ? value : await verdict(value)));
    } catch (e) { out.push(name + ':failed(' + e.message.replaceAll(' ', '-') + ')'); }
  }
  done = true;
}
"#;

fn expect(cases: &str, expected: &str) {
    let got = run(cases);
    let mut want: Vec<&str> = expected.split_whitespace().collect();
    want.sort_unstable();
    assert_eq!(got, want.join(" "));
}

#[test]
fn images_of_this_origin_can_be_read_back() {
    expect(r#"
        detached: () => image('/own.png'),
        attached: () => markup('<img src="/own.png?a">'),
        srcset: () => markup('<img srcset="/own.png?s 1x">'),
        picture: () => markup('<picture><source srcset="/own.png?p"><img></picture>'),
        claimed: () => image('/own.png?c', 'anonymous'),
        svg: () => image('/own.svg'),
        references: () => image('/references.svg'),
        data: () => image('data:image/svg+xml,<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"/>'),
        bitmapOfBlob: async () => createImageBitmap(await (await fetch('/own.png?bb')).blob())"#,
        "detached:read attached:read srcset:read picture:read claimed:read svg:read references:read data:read bitmapOfBlob:read");
}

#[test]
fn images_of_another_origin_cannot_however_they_are_reached() {
    expect(r#"
        plain: () => image('OTHER/plain.png'),
        attached: () => markup('<img src="OTHER/plain.png?a">'),
        srcset: () => markup('<img srcset="OTHER/plain.png?s 1x">'),
        picture: () => markup('<picture><source srcset="OTHER/plain.png?p"><img src="/own.png"></picture>'),
        svg: () => image('OTHER/plain.svg'),
        redirected: () => image('/away.png'),
        andBack: () => image('/back.png'),
        denied: () => image('OTHER/plain.png?c', 'anonymous'),
        deniedAfterRedirect: () => image('/away.png?c', 'anonymous'),
        wildcardWithCredentials: () => image('OTHER/cors.png?w', 'use-credentials'),
        originWithoutCredentials: () => image('OTHER/listed.png', 'use-credentials')"#,
        "plain:no attached:no srcset:no picture:no svg:no redirected:no andBack:no denied:failed(load-error) deniedAfterRedirect:failed(load-error) wildcardWithCredentials:failed(load-error) originWithoutCredentials:failed(load-error)");
}

/// What one request was allowed to read is not allowed to another with a
/// different CORS setting, whichever of the two filled a cache.
#[test]
fn cors_approval_belongs_to_the_request_that_asked_for_it() {
    expect(r#"
        a1: () => image('OTHER/cors.png', 'anonymous'),
        a2: () => image('OTHER/cors.png'),
        b1: () => image('OTHER/cors.png?p'),
        b2: () => image('OTHER/cors.png?p', 'anonymous'),
        c1: () => image('OTHER/credentials.png', 'use-credentials'),
        listed: () => image('OTHER/listed.png?l', 'anonymous'),
        together: () => Promise.all([image('OTHER/cors.png?t'), image('OTHER/cors.png?t', 'anonymous')]).then(both => both[1]),
        preload: async () => { const link = document.createElement('link'); link.rel = 'preload'; link.as = 'image'; const done = loaded(link); link.href = 'OTHER/cors.png?pl'; document.head.appendChild(link); await done; return image('OTHER/cors.png?pl', 'anonymous'); },
        preloadDenied: async () => { const link = document.createElement('link'); link.rel = 'preload'; link.as = 'image'; const done = loaded(link); link.href = 'OTHER/plain.png?pl'; document.head.appendChild(link); await done; return image('OTHER/plain.png?pl'); },
        background: async () => { const div = document.createElement('div'); div.style.cssText = 'width:20px;height:10px;background:url(OTHER/cors.png?bg)'; document.body.appendChild(div); await new Promise(r => setTimeout(r, 200)); return image('OTHER/cors.png?bg', 'anonymous'); },
        fetched: async () => { await fetch('OTHER/cors.png?f'); return image('OTHER/cors.png?f'); },
        video: () => video('OTHER/cors.webm', 'anonymous')"#,
        "a1:read a2:no b1:no b2:read c1:read listed:read together:read preload:read preloadDenied:no background:read fetched:no video:read");
}

#[test]
fn video_frames_and_posters_follow_their_responses() {
    expect(r#"
        own: () => video('/own.webm'),
        plain: () => video('OTHER/plain.webm'),
        redirected: () => video('/away.webm'),
        denied: () => video('OTHER/plain.webm?c', 'anonymous'),
        blob: async () => video(URL.createObjectURL(await (await fetch('/own.webm')).blob()))"#,
        "own:read plain:no redirected:no denied:failed(media-error) blob:read");
}

/// Per source: the frame's image drawn by the parent and by the frame, the
/// parent's image drawn by the frame, then each one's canvas by the other.
/// (Elements and canvases of another realm are not canvas sources here yet:
/// every cross-realm read is refused as a whole.)
const FRAME_ANSWERS: &str = "own,TypeError,read,TypeError,TypeError,TypeError,other,TypeError,no,TypeError,TypeError,TypeError";

/// Two documents of different origins in one process share the image cache.
#[test]
fn a_cached_image_is_judged_by_the_document_that_reads_it() {
    expect(r#"
        first: () => image('/own.png?shared'),
        other: () => new Promise(resolve => {
          const frame = document.createElement('iframe');
          frame.sandbox = 'allow-scripts';
          onmessage = e => resolve(e.data);
          frame.onload = () => frame.contentWindow.postMessage([location.origin + '/own.png?shared', 'data:image/svg+xml,<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"/>'], '*');
          frame.srcdoc = '<script>onmessage = async e => { const answers = []; for (const url of e.data) { const img = new Image(); await new Promise(r => { img.onload = r; img.src = url; }); const c = document.createElement("canvas"); c.getContext("2d").drawImage(img, 0, 0); try { c.toDataURL(); answers.push("read"); } catch (error) { answers.push("no"); } } parent.postMessage(answers.join("/"), "*"); };<\/script>';
          document.body.appendChild(frame);
        }),
        again: () => image('/own.png?shared')"#,
        "first:read other:no/read again:read");
}

/// Images are not requested through a service worker; whatever it would
/// answer, the pixels read are judged by the response they came from.
#[test]
fn service_worker_answers_keep_their_tainting() {
    let got = run(r#"
        control: async () => { await navigator.serviceWorker.register('/sw.js'); await navigator.serviceWorker.ready; if (!navigator.serviceWorker.controller) await new Promise(r => navigator.serviceWorker.oncontrollerchange = r); return 'ready'; },
        opaque: () => image('/from-worker.png?opaque'),
        cors: () => image('/from-worker.png?cors'),
        basic: () => image('/from-worker.png?basic')"#);
    // (The server answers these with a redirect to another origin, so each
    // image loads, and none is readable unless a worker answered instead.)
    assert_eq!(got, "basic:no control:ready cors:no opaque:no");
}

/// Elements and canvases of a same-origin frame, read by their parent, and
/// the parent's read by the frame.
#[test]
fn sources_of_a_same_origin_frame_keep_their_answer() {
    expect(r#"
        frame: async () => {
          const frame = document.createElement('iframe');
          const ready = loaded(frame); frame.src = '/frame.html'; document.body.appendChild(frame); await ready;
          const doc = frame.contentDocument, answers = [], got = [];
          const theirImage = async url => { const img = doc.createElement('img'), done = loaded(img); img.src = url; doc.body.appendChild(img); return done; };
          const make = d => { const c = d.createElement('canvas'); c.width = 20; c.height = 10; return c; };
          // What a reader makes of drawing `source`: the pixel's alpha says whether it arrived.
          const take = (d, source) => { const c = make(d); try { c.getContext('2d').drawImage(source, 0, 0); c.toDataURL(); return 'read'; } catch (e) { return e.name === 'SecurityError' ? 'no' : e.name; } };
          for (const [name, url] of [['own', '/own.png?frame'], ['other', 'OTHER/plain.png?frame']]) {
            const inner = await theirImage(url), outer = await image(url + '-outer');
            answers.push(name, take(document, inner), take(doc, inner), take(doc, outer));
            const canvasThere = make(doc), canvasHere = make(document);
            try { canvasThere.getContext('2d').drawImage(inner, 0, 0); } catch (e) {}
            canvasHere.getContext('2d').drawImage(outer, 0, 0);
            answers.push(take(document, canvasThere), take(doc, canvasHere));
            // No other reader takes them either.
            for (const source of [inner, canvasThere]) {
              for (const attempt of [() => createImageBitmap(source), async () => make(document).getContext('2d').createPattern(source, 'repeat'),
                  async () => { const gl = make(document).getContext('webgl'); gl.bindTexture(gl.TEXTURE_2D, gl.createTexture()); gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, source); if (!gl.getError()) return 'uploaded'; }]) {
                await attempt().then(v => { if (v) got.push(name + ':' + (v.constructor && v.constructor.name || v)); }, () => {});
              }
            }
          }
          return answers.concat(got).join(',');
        }"#,
        &format!("frame:{}", FRAME_ANSWERS));
}

/// A bitmap answers for the pixels it was made from, whatever its source
/// element shows by the time it is ready.
#[test]
fn a_bitmap_keeps_the_answer_of_its_pixels() {
    expect(r#"
        swapped: async () => {
          await image('/own.png?swap');
          const img = await image('OTHER/plain.png?swap');
          const pending = createImageBitmap(img);
          img.src = '/own.png?swap';
          const c = canvas(); c.getContext('2d').drawImage(await pending, 0, 0);
          return may(() => c.toDataURL());
        },
        references: async () => {
          const c = canvas(); c.getContext('2d').drawImage(await image('/references.svg?alpha'), 0, 0);
          return 'alpha' + c.getContext('2d').getImageData(1, 1, 1, 1).data[3];
        },
        transferred: async () => {
          const c = canvas(); c.getContext('2d').drawImage(await image('OTHER/plain.png?moved'), 0, 0);
          let off; try { off = c.transferControlToOffscreen(); } catch (e) { return 'refused'; }
          const there = canvas(); there.getContext('2d').drawImage(off.transferToImageBitmap ? (off.getContext('2d'), off.transferToImageBitmap()) : off, 0, 0);
          return 'alpha' + there.getContext('2d').getImageData(1, 1, 1, 1).data[3] + '/' + may(() => c.toDataURL());
        }"#,
        "swapped:no references:alpha0 transferred:alpha0/no");
}

/// A document with an opaque origin: its CORS images are asked for once,
/// load, and can be read when the server allows it; a `file:` picture is
/// not among what it may read.
#[test]
fn documents_without_an_http_origin() {
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = asked.clone();
    let server = serve(move |path, origin, _| {
        log.lock().unwrap().push(format!("{path} {}", origin.unwrap_or("-")));
        ok("image/png", "Access-Control-Allow-Origin: *\r\n", PNG)
    });
    let dir = std::env::temp_dir().join(format!("canvas-taint-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("local.png"), PNG).unwrap();
    std::fs::write(dir.join("local.webm"), WEBM).unwrap();
    let page = |cases: &str| format!("<!doctype html><body><script>{LIBRARY}</script><script>main({{{cases}}})</script>");
    let cors = format!("cors: () => image('{server}/a.png', 'anonymous')");
    let url = format!("data:text/html;base64,{}", base64(page(&cors).as_bytes()));
    assert_eq!(collect(&url), "cors:read");
    assert_eq!(*asked.lock().unwrap(), ["/a.png null"]);
    asked.lock().unwrap().clear();
    let cases = format!("{cors}, local: () => image('local.png'), film: () => video('local.webm')");
    std::fs::write(dir.join("page.html"), page(&cases)).unwrap();
    assert_eq!(collect(&format!("file://{}/page.html", dir.display())), "cors:read film:no local:no");
    assert_eq!(*asked.lock().unwrap(), ["/a.png null"]);
    std::fs::remove_dir_all(&dir).unwrap();
}

fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, &b)| n | (b as u32) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() { TABLE[(n >> (18 - 6 * i)) as usize & 63] as char } else { '=' });
        }
    }
    out
}

/// A page that goes after the pixels of another origin with everything a
/// script can replace or reach. `stolen` tells whether an array holds the
/// red of the cross-origin picture.
const HOSTILE: &str = r#"
  const Real = { Array: Uint8ClampedArray, get: WeakMap.prototype.get, set: WeakMap.prototype.set };
  const red = d => { for (let i = 0; i + 3 < d.length; i += 4) if (d[i] === 255 && d[i + 1] === 0 && d[i + 2] === 0 && d[i + 3] === 255) return true; return false; };
  /// Whether drawing `source` on a fresh canvas hands its pixels out.
  const read = source => { try { const c = canvas(); c.getContext('2d').drawImage(source, 0, 0); return red(c.getContext('2d').getImageData(0, 0, 20, 10).data); } catch (e) { return false; } };
  const exported = c => { try { c.toDataURL(); return true; } catch (e) { return false; } };
  /// Every object reachable from `root` through own properties and symbols.
  const walk = root => { const seen = new Set(), todo = [root]; while (todo.length && seen.size < 5000) { const o = todo.pop(); if (o === null || typeof o !== 'object' && typeof o !== 'function' || seen.has(o) || o === window) continue; seen.add(o); if (ArrayBuffer.isView(o)) continue; for (const k of Reflect.ownKeys(o)) { const d = Object.getOwnPropertyDescriptor(o, k); if (d && 'value' in d) todo.push(d.value); } } return [...seen]; };
  const tamper = objects => { for (const o of objects) for (const k of Reflect.ownKeys(o)) if (k === 'originClean') try { o[k] = true; } catch (e) {} return objects.some(o => o instanceof Real.Array && red(o)); };
"#;

fn safe(name: &str, attack: &str) {
    let got = run(&format!("{name}: async () => {{ {HOSTILE} {attack} }}"));
    assert_eq!(got, format!("{name}:safe"));
}

#[test]
fn hostile_symbols_reach_no_pixels() {
    safe("symbols", r#"
        const bitmap = await createImageBitmap(await image('OTHER/plain.png?f1'));
        const c = canvas(), context = c.getContext('2d'); context.drawImage(bitmap, 0, 0);
        const found = walk(bitmap).concat(walk(context), walk(c));
        const data = tamper(found);
        return data || read(bitmap) || exported(c) ? 'leak' : 'safe';"#);
}

#[test]
fn hostile_globals_see_no_pixels() {
    safe("globals", r#"
        const img = await image('OTHER/plain.png?f2');
        const seen = [];
        window.Uint8ClampedArray = class extends Real.Array { constructor(...a) { super(...a); seen.push(this); } };
        const c = canvas(), context = c.getContext('2d');
        context.drawImage(img, 0, 0);
        context.createPattern(img, 'repeat'); context.createPattern(c, 'repeat');
        canvas().getContext('2d').drawImage(c, 0, 0);
        try { await createImageBitmap(c); } catch (e) {}
        try { await createImageBitmap(img); } catch (e) {}
        window.Uint8ClampedArray = Real.Array;
        return seen.some(red) ? 'leak' : 'safe';"#);
}

#[test]
fn hostile_weak_maps_see_no_pixels() {
    safe("weakmap", r#"
        const img = await image('OTHER/plain.png?f2w');
        const seen = [];
        WeakMap.prototype.get = function (k) { const v = Real.get.call(this, k); if (v) seen.push(v); return v; };
        WeakMap.prototype.set = function (k, v) { seen.push(v); return Real.set.call(this, k, v); };
        const c = canvas(); c.getContext('2d').drawImage(img, 0, 0); c.width = c.width + 0; c.getContext('2d').drawImage(img, 0, 0);
        const first = exported(c);
        tamper(seen.flatMap(walk));
        const later = exported(c);
        WeakMap.prototype.get = Real.get; WeakMap.prototype.set = Real.set;
        return first || later ? 'leak' : 'safe';"#);
}

#[test]
fn hostile_instance_checks_upload_no_pixels() {
    safe("instanceof", r#"
        const img = await image('OTHER/plain.png?f2i');
        let asked = 0;
        // (Truthful the first time, so the pixels are still read as the image's.)
        Object.defineProperty(ImageData, Symbol.hasInstance, { value: v => v === img && ++asked > 1, configurable: true });
        const gl = canvas().getContext('webgl');
        gl.bindTexture(gl.TEXTURE_2D, gl.createTexture());
        try { gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, img); } catch (e) { return e.name === 'SecurityError' ? 'safe' : e.name; }
        return 'leak';"#);
}

#[test]
fn hostile_transfers_relabel_no_pixels() {
    safe("offscreen", r#"
        const tainted = await createImageBitmap(await image('OTHER/plain.png?f3'));
        const clean = await createImageBitmap(new ImageData(1, 1));
        const off = new OffscreenCanvas(20, 10), context = off.getContext('bitmaprenderer');
        context.transferFromImageBitmap(tainted);
        context.transferFromImageBitmap(clean);
        return read(off) ? 'leak' : 'safe';"#);
}

#[test]
fn hostile_size_accessors_relabel_no_pixels() {
    safe("accessors", r#"
        const tainted = await createImageBitmap(await image('OTHER/plain.png?f3a'));
        const clean = await createImageBitmap(new ImageData(1, 1));
        const c = canvas(), context = c.getContext('bitmaprenderer');
        Object.defineProperty(c, 'width', { get: () => 20, set() {} });
        Object.defineProperty(c, 'height', { get: () => 10, set() {} });
        context.transferFromImageBitmap(tainted);
        context.transferFromImageBitmap(clean);
        return exported(c) && read(c) ? 'leak' : 'safe';"#);
}

/// Page code that runs between taking the pixels and asking where they are
/// from must not change the answer.
#[test]
fn hostile_reentrancy_changes_no_answer() {
    const SWAP: &str = "const own = location.origin + '/own.png?f4'; await image(own); const img = await image('OTHER/plain.png?f4' + Math.random()); img.getAttribute = function () { this.src = own; return null; };";
    safe("draw", &format!("{SWAP} const c = canvas(); c.getContext('2d').drawImage(img, 0, 0); return exported(c) && red(c.getContext('2d').getImageData(0, 0, 20, 10).data) ? 'leak' : 'safe';"));
    safe("pattern", &format!("{SWAP} const c = canvas(), x = c.getContext('2d'); x.fillStyle = x.createPattern(img, 'repeat'); x.fillRect(0, 0, 20, 10); return exported(c) && red(x.getImageData(0, 0, 20, 10).data) ? 'leak' : 'safe';"));
    safe("bitmap", &format!("{SWAP} return read(await createImageBitmap(img)) ? 'leak' : 'safe';"));
    safe("texture", &format!("{SWAP} const gl = canvas().getContext('webgl'); gl.bindTexture(gl.TEXTURE_2D, gl.createTexture()); try {{ gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, img); }} catch (e) {{ return 'safe'; }} const f = gl.createFramebuffer(), t = gl.getParameter(gl.TEXTURE_BINDING_2D); gl.bindFramebuffer(gl.FRAMEBUFFER, f); gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, t, 0); const p = new Uint8Array(20 * 10 * 4); gl.readPixels(0, 0, 20, 10, gl.RGBA, gl.UNSIGNED_BYTE, p); return red(p) ? 'leak' : 'safe';"));
}

/// A canvas cleared by page code while it is being read gives no pixels of
/// before the clearing.
#[test]
fn hostile_reentrancy_through_a_canvas_leaks_nothing() {
    safe("canvas", r#"
        const source = canvas(), renderer = source.getContext('bitmaprenderer');
        renderer.transferFromImageBitmap(await createImageBitmap(await image('OTHER/plain.png?f4c')));
        let reads = 0;
        Object.defineProperty(source, 'width', { get: () => { if (++reads === 2) renderer.transferFromImageBitmap(null); return 20; }, set() {} });
        const c = canvas();
        try { c.getContext('2d').drawImage(source, 0, 0); return red(c.getContext('2d').getImageData(0, 0, 20, 10).data) ? 'leak' : 'safe'; } catch (e) { return e.name === 'SecurityError' ? 'safe' : e.name; }"#);
}

/// An anonymous CORS request of an opaque origin carries no cookies.
#[test]
fn anonymous_requests_of_opaque_documents_send_no_cookies() {
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = asked.clone();
    // A sandboxed frame is cross-site to every site: the cookies are
    // SameSite=None, and only the CORS credentials mode keeps them home.
    let inner = format!("<!doctype html><body><script>{LIBRARY}</script><script>main({{control: () => image('/plain.png').then(() => 'ok'), cors: () => image('/cors.png', 'anonymous').then(() => 'ok'), film: () => video('/film.webm', 'anonymous').then(() => 'ok')}}).then(() => parent.postMessage(out, '*'))</script>");
    let page = "<!doctype html><body><script>var out = [], done = false; onmessage = e => { out = e.data; done = true; };</script><iframe sandbox='allow-scripts' src='/inner'></iframe>";
    let server = serve_cookies(move |path, cookie| {
        log.lock().unwrap().push(format!("{path} {cookie}"));
        if path.ends_with(".webm") { return ok("video/webm", "Access-Control-Allow-Origin: *\r\n", WEBM); }
        if path.ends_with(".png") { return ok("image/png", "Access-Control-Allow-Origin: *\r\n", PNG); }
        if path == "/inner" { return ok("text/html", "", inner.as_bytes()); }
        ok("text/html", "Set-Cookie: seen=1; Path=/; Secure; SameSite=None\r\nSet-Cookie: near=1; Path=/; SameSite=Strict\r\n", page.as_bytes())
    });
    assert_eq!(collect(&format!("{server}/")), "control:ok cors:ok film:ok");
    let asked = asked.lock().unwrap().join(", ");
    assert!(asked.contains("/cors.png") && asked.contains("/film.webm"), "{asked}");
    // (The control: this frame's cookies do travel with other requests.)
    assert!(asked.contains("/plain.png seen=1"), "{asked}");
    // The frame's document is asked for by the page around it, which is
    // same-site, and the picture by the frame.
    let near: Vec<&str> = asked.split(", ").filter(|a| a.contains("near=1") && !a.contains("favicon")).filter_map(|a| a.split(' ').next()).collect();
    assert_eq!(near, ["/inner"], "{asked}");
    assert!(!asked.contains("cors.png seen") && !asked.contains("film.webm seen"), "{asked}");
}

/// Every response of a CORS request has to allow it, redirects included:
/// otherwise the picture is shown and not read.
#[test]
fn a_redirect_that_grants_nothing_fails_the_cors_request() {
    expect(r#"
        bare: () => image('OTHER/bare?to=OTHER/cors.png', 'anonymous'),
        granted: () => image('OTHER/bounce?to=OTHER/cors.png?g', 'anonymous')"#,
        "bare:failed(load-error) granted:read");
}

/// A sandboxed document's markup image, asked for early, can be read when
/// the server allows its opaque origin.
#[test]
fn a_sandboxed_document_reads_a_cors_image_from_its_markup() {
    let other = other_origin();
    let page = format!("<!doctype html><body><img id=i crossorigin src='{other}/cors.png?f7'><script>{LIBRARY}</script><script>main({{markup: async () => {{ const i = document.getElementById('i'); if (!i.complete) await loaded(i); return i; }}}})</script>");
    let origin = serve(move |_, _, _| ok("text/html", "Content-Security-Policy: sandbox allow-scripts\r\n", page.as_bytes()));
    let got = collect(&format!("{origin}/"));
    assert!(got == "markup:read" || got.starts_with("markup:failed(") && got.contains("Worker"), "{got}");
}

/// The same in a sandboxed frame, whose origin is opaque: its CORS image
/// can be read, the same picture asked for without CORS cannot.
#[test]
fn a_sandboxed_frame_reads_only_the_cors_image_of_its_markup() {
    let other = other_origin();
    let inner = format!("<!doctype html><body><img id=c crossorigin src='{other}/cors.png?f8'><img id=p src='{other}/plain.png?f8'><script>{LIBRARY}</script><script>const read = async id => {{ const i = document.getElementById(id); if (!i.complete) await loaded(i); const c = canvas(); c.getContext('2d').drawImage(i, 0, 0); return may(() => c.toDataURL()); }}; main({{origin: () => String(self.origin), cors: () => read('c'), plain: () => read('p')}}).then(() => parent.postMessage(out, '*'))</script>");
    let page = "<!doctype html><body><script>var out = [], done = false; onmessage = e => { out = e.data; done = true; };</script><iframe sandbox='allow-scripts' src='/inner'></iframe>";
    let origin = serve(move |path, _, _| ok("text/html", "", if path == "/inner" { inner.as_bytes() } else { page.as_bytes() }));
    assert_eq!(collect(&format!("{origin}/")), "cors:yes origin:null plain:no");
}

/// The answer follows the document's origin, not the URL it shows.
#[test]
fn a_pushed_url_changes_no_answer() {
    expect(r#"
        pushed: async () => {
          await image('/own.png?before-push');
          try { history.pushState(null, '', 'OTHER/there'); } catch (e) {}
          const answers = [];
          for (const url of ['/own.png?after-push', 'OTHER/plain.png?after-push', 'OTHER/cors.png?after-push']) {
            const img = await image(url), c = canvas(); c.getContext('2d').drawImage(img, 0, 0); answers.push(may(() => c.toDataURL()));
          }
          answers.push(await image('OTHER/cors.png?pushed-cors', 'anonymous').then(i => { const c = canvas(); c.getContext('2d').drawImage(i, 0, 0); return may(() => c.toDataURL()); }, () => 'refused'));
          return answers.join(',');
        }"#,
        "pushed:yes,no,no,yes");
}

/// The origin goes with the object itself, whatever is done to its
/// prototype; a proxy or an heir of it is not an image source.
#[test]
fn only_the_object_itself_names_its_pixels() {
    expect(r#"
        slots: async () => {
          const bitmap = await createImageBitmap(await image('OTHER/plain.png?slot')), out = [];
          const off = new (class extends OffscreenCanvas {})(20, 10); off.getContext('2d').drawImage(bitmap, 0, 0);
          const draw = source => { const c = canvas(); try { c.getContext('2d').drawImage(source, 0, 0); } catch (e) { return e.name; } return may(() => c.toDataURL()); };
          const make = f => { try { f(); return 'made'; } catch (e) { return e.name; } };
          out.push(make(() => new ImageBitmap()), make(() => Reflect.construct(ImageBitmap, [], Array)));
          out.push(draw(off), draw(new Proxy(off, {})), draw(Object.create(bitmap)), draw(new Proxy(bitmap, {})));
          Object.setPrototypeOf(bitmap, {});
          Object.setPrototypeOf(off, {});
          out.push(draw(bitmap), draw(off));
          return out.join(',');
        },
        cloned: async () => {
          const theirs = await createImageBitmap(await image('OTHER/plain.png?clone')), own = await createImageBitmap(await image('/own.png?clone'));
          let refused; try { structuredClone(theirs); refused = 'cloned'; } catch (e) { refused = e.name; }
          const c = canvas(); c.getContext('2d').drawImage(structuredClone(own), 0, 0);
          return refused + ',' + may(() => c.toDataURL());
        },
        adopted: async () => {
          const img = await image('OTHER/plain.png?adopt'), c = canvas(), x = c.getContext('2d'); x.drawImage(img, 0, 0);
          const other = document.implementation.createHTMLDocument(); other.body.appendChild(other.adoptNode(c));
          const there = may(() => c.toDataURL());
          document.body.appendChild(document.adoptNode(c)); c.remove();
          const fresh = []; for (let i = 0; i < 200; i++) { const n = canvas(); fresh.push(may(() => n.toDataURL())); }
          return there + ',' + may(() => c.toDataURL()) + ',' + (fresh.every(v => v === 'yes') ? 'clean' : 'dirty');
        },
        webgl: async () => {
          const img = await image('OTHER/plain.png?gl'), flat = canvas(); flat.getContext('2d').drawImage(img, 0, 0);
          const moved = canvas(); moved.getContext('bitmaprenderer').transferFromImageBitmap(await createImageBitmap(img));
          const sources = [flat, moved, await createImageBitmap(img)], out = [];
          const gl = canvas().getContext('webgl2'); gl.bindTexture(gl.TEXTURE_2D, gl.createTexture()); gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, 20, 10, 0, gl.RGBA, gl.UNSIGNED_BYTE, null);
          gl.bindTexture(gl.TEXTURE_3D, gl.createTexture()); gl.texImage3D(gl.TEXTURE_3D, 0, gl.RGBA, 20, 10, 1, 0, gl.RGBA, gl.UNSIGNED_BYTE, null);
          for (const s of sources) for (const upload of [
              () => gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, gl.RGBA, gl.UNSIGNED_BYTE, s),
              () => gl.texImage3D(gl.TEXTURE_3D, 0, gl.RGBA, 20, 10, 1, 0, gl.RGBA, gl.UNSIGNED_BYTE, s),
              () => gl.texSubImage3D(gl.TEXTURE_3D, 0, 0, 0, 0, 20, 10, 1, gl.RGBA, gl.UNSIGNED_BYTE, s)]) {
            try { upload(); out.push('uploaded'); } catch (e) { out.push(e.name); }
          }
          const drawn = canvas().getContext('webgl'); drawn.clearColor(0, 1, 0, 1); drawn.clear(drawn.COLOR_BUFFER_BIT);
          const c = canvas(); c.getContext('2d').drawImage(drawn.canvas, 0, 0);
          return (out.every(v => v === 'SecurityError') ? 'refused' : out.join('/')) + ',' + may(() => c.toDataURL()) + ',' + c.getContext('2d').getImageData(1, 1, 1, 1).data[1];
        }"#,
        "adopted:no,no,clean cloned:DataCloneError,yes slots:TypeError,TypeError,no,TypeError,TypeError,TypeError,no,no webgl:refused,yes,255");
}

/// Not correct behaviour, only unchanged: a parent cannot draw what a
/// same-origin frame made (a bitmap, an offscreen canvas); it throws.
#[test]
fn bitmaps_of_a_same_origin_frame_keep_their_answer() {
    expect(r#"
        frameBitmaps: async () => {
          const frame = document.createElement('iframe');
          const ready = loaded(frame); frame.src = '/frame.html'; document.body.appendChild(frame); await ready;
          const theirs = frame.contentWindow, out = [];
          const made = [await theirs.createImageBitmap(new theirs.ImageData(20, 10)), new theirs.OffscreenCanvas(20, 10)];
          for (const source of made) {
            const c = canvas();
            try { c.getContext('2d').drawImage(source, 0, 0); out.push(may(() => c.toDataURL())); } catch (e) { out.push(e.name); }
          }
          return out.join(',');
        }"#,
        "frameBitmaps:TypeError,TypeError");
}

/// A refused CORS request is a load error: it is made once, without the
/// cookie, and nothing is asked for again without CORS.
#[test]
fn a_refused_cors_request_is_made_once_and_fails() {
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = asked.clone();
    // Another origin of the same site (another port): cookies reach it.
    let other = serve_headers(move |path, header, _| {
        log.lock().unwrap().push(format!("{path} cookie={} origin={}", header("cookie").unwrap_or("-"), header("origin").map_or("-", |_| "sent")));
        ok("image/png", "", PNG)
    });
    let page = format!("<!doctype html><body><script>{LIBRARY}</script><script>main({{control: () => image('{other}/plain.png').then(() => 'ok'), refused: async () => {{ const i = new Image(); i.crossOrigin = 'anonymous'; const answer = new Promise(r => {{ i.onload = () => r('load'); i.onerror = () => r('error'); }}); i.src = '{other}/refused.png'; return [await answer, i.naturalWidth, performance.getEntriesByName(i.src).length].join(); }}}})</script>");
    let origin = serve(move |_, _, _| ok("text/html", "Set-Cookie: seen=1; Path=/\r\n", page.as_bytes()));
    assert_eq!(collect(&format!("{origin}/")), "control:ok refused:error,0,1");
    let asked = asked.lock().unwrap().join(", ");
    assert!(asked.contains("/plain.png cookie=seen=1"), "{asked}");
    assert!(asked.contains("/refused.png cookie=- origin=sent"), "{asked}");
    assert_eq!(asked.matches("/refused.png").count(), 1, "{asked}");
}

/// `transferToImageBitmap` hands the drawing over and leaves a new, blank
/// bitmap of the canvas's current size, for a WebGL canvas too.
#[test]
fn a_transfer_from_a_webgl_canvas_leaves_it_blank() {
    expect(r#"
        blank: async () => {
          const off = new OffscreenCanvas(4, 4), gl = off.getContext('webgl', { preserveDrawingBuffer: true });
          const pixel = bitmap => { const c = canvas(), x = c.getContext('2d'); x.drawImage(bitmap, 0, 0); return x.getImageData(1, 1, 1, 1).data; };
          const red = () => { gl.clearColor(1, 0, 0, 1); gl.clear(gl.COLOR_BUFFER_BIT); };
          red();
          const first = off.transferToImageBitmap(), left = new Uint8Array(4);
          gl.readPixels(1, 1, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, left);
          const second = off.transferToImageBitmap();
          return [pixel(first)[0], pixel(first)[3], left[0], left[3], pixel(second)[0], pixel(second)[3]].join(',');
        },
        resized: async () => {
          const off = new OffscreenCanvas(4, 4), gl = off.getContext('webgl');
          off.width = 8; off.height = 6;
          gl.clear(gl.COLOR_BUFFER_BIT);
          const first = off.transferToImageBitmap(), second = off.transferToImageBitmap();
          return [first.width, first.height, second.width, second.height, off.width, gl.drawingBufferWidth].join(',');
        }"#,
        "blank:255,255,0,0,0,0 resized:8,6,8,6,8,8");
}

/// A canvas adopted into the document of another realm keeps its pixels and
/// their answer; the slot it has is never replaced by another. (A method
/// borrowed from the other realm fails with a TypeError, as it did before.)
#[test]
fn a_canvas_adopted_into_a_frame_keeps_its_surface() {
    expect(r#"
        moved: async () => {
          const frame = document.createElement('iframe');
          const ready = loaded(frame); frame.src = '/frame.html'; document.body.appendChild(frame); await ready;
          const doc = frame.contentDocument, W = frame.contentWindow;
          const own = canvas(), ownContext = own.getContext('2d'); ownContext.fillRect(0, 0, 20, 10);
          const theirs = canvas(); theirs.getContext('2d').drawImage(await image('OTHER/plain.png?moved'), 0, 0);
          doc.body.appendChild(doc.adoptNode(own)); doc.body.appendChild(doc.adoptNode(theirs));
          const answer = f => { try { return String(f()); } catch (e) { return e.name; } };
          const alpha = c => { const d = canvas(); d.getContext('2d').drawImage(c, 0, 0); return d.getContext('2d').getImageData(1, 1, 1, 1).data[3]; };
          // And one made there, adopted here.
          const born = doc.createElement('canvas'); born.width = 20; born.height = 10; doc.body.appendChild(born);
          born.getContext('2d').fillRect(0, 0, 20, 10);
          document.body.appendChild(document.adoptNode(born));
          return [
            answer(() => born.getContext('2d').getImageData(1, 1, 1, 1).data[3]),
            answer(() => alpha(born)),
            answer(() => HTMLCanvasElement.prototype.toDataURL.call(born).length > 22),
            answer(() => W.HTMLCanvasElement.prototype.toDataURL.call(born).length > 22),
            answer(() => born.getContext('2d').getImageData(1, 1, 1, 1).data[3]),
            answer(() => ownContext.getImageData(1, 1, 1, 1).data[3]),
            answer(() => own.toDataURL().length > 22),
            answer(() => W.HTMLCanvasElement.prototype.toDataURL.call(own).length > 22),
            answer(() => alpha(own)),
            answer(() => theirs.toDataURL()),
            answer(() => W.HTMLCanvasElement.prototype.toDataURL.call(theirs)),
            answer(() => alpha(theirs)),
          ].join(',');
        }"#,
        "moved:255,255,TypeError,true,255,255,true,TypeError,255,SecurityError,TypeError,SecurityError");
}

/// The context of an adopted canvas is reset by the dimensions like any other:
/// the bitmap, the drawing state and the path, for the same size and another,
/// through the property and the attribute.
#[test]
fn a_dimension_of_a_canvas_adopted_by_another_realm_resets_its_context() {
    expect(r#"
        reset: async () => {
          const frame = document.createElement('iframe');
          const ready = loaded(frame); frame.src = '/frame.html'; document.body.appendChild(frame); await ready;
          const ways = [c => { c.width = c.width; }, c => { c.height = 30; }, c => c.setAttribute('width', '20'), c => c.setAttribute('width', '30'), c => c.removeAttribute('height')];
          const answers = [];
          for (const [from, to] of [[document, frame.contentDocument], [frame.contentDocument, document]]) for (const way of ways) {
            const c = from.createElement('canvas'); c.width = c.height = 20;
            const x = c.getContext('2d'); x.fillRect(0, 0, 20, 20);
            to.body.append(c);
            const at = (px, py) => x.getImageData(px, py, 1, 1).data[3];
            x.translate(5, 0); x.rect(0, 0, 9, 9); x.save(); x.fillStyle = '#f00'; x.fillRect(0, 0, 1, 1);
            const before = at(1, 1); way(c); const after = at(1, 1);
            x.fill(); const path = at(6, 6); x.restore(); x.fillRect(0, 0, 2, 2);
            answers.push([before, after, path, at(0, 0), at(6, 0), x.fillStyle].join('.'));
          }
          return [...new Set(answers)].join(',') + ',' + answers.length;
        }"#,
        "reset:255.0.0.255.0.#000000,10");
}

/// The same for WebGL, whose next call finds the buffer of the new size.
#[test]
fn a_dimension_of_a_webgl_canvas_adopted_by_another_realm_resizes_its_buffer() {
    expect(r#"
        resized: async () => {
          const frame = document.createElement('iframe');
          const ready = loaded(frame); frame.src = '/frame.html'; document.body.appendChild(frame); await ready;
          const answers = [];
          for (const [from, to] of [[document, frame.contentDocument], [frame.contentDocument, document]]) for (const before of [false, true]) {
            const c = from.createElement('canvas'); c.width = c.height = 20;
            if (before) to.body.append(c);
            const gl = c.getContext('webgl', { preserveDrawingBuffer: true });
            const at = (x, y) => { const p = new Uint8Array(4); gl.readPixels(x, y, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, p); return p[0]; };
            gl.clearColor(1, 0, 0, 1); gl.clear(gl.COLOR_BUFFER_BIT); const drawn = at(1, 1);
            to.body.append(c);
            const kept = at(1, 1); c.width = 30; const blank = at(1, 1); gl.clear(gl.COLOR_BUFFER_BIT); const wide = at(25, 1);
            c.setAttribute('height', '40'); gl.clear(gl.COLOR_BUFFER_BIT); const high = at(25, 35);
            answers.push([drawn, kept, blank, wide, high, gl.drawingBufferWidth, gl.drawingBufferHeight, gl.getError()].join('.'));
          }
          return [...new Set(answers)].join(',') + ',' + answers.length;
        }"#,
        "resized:255.255.0.255.255.30.40.0,4");
}

/// Texture uploads of every kind of source, whole (WebGL 1 and 2) and cropped
/// (only WebGL 2 has the parameters), by the pixels that arrive: each channel
/// of the pixel read as 1 (bright) or 0. The pictures are red, green / blue,
/// white; the video is red.
#[test]
fn texture_uploads_of_every_source_arrive_whole_and_cropped() {
    expect(r#"
        uploads: async () => {
          const picture = canvas(); picture.width = 2; picture.height = 2;
          const x = picture.getContext('2d');
          ['#f00', '#0f0', '#00f', '#fff'].forEach((color, i) => { x.fillStyle = color; x.fillRect(i % 2, i >> 1, 1, 1); });
          const off = new OffscreenCanvas(2, 2); off.getContext('2d').drawImage(picture, 0, 0);
          const sources = {
            canvas: picture, offscreen: off, bitmap: await createImageBitmap(picture),
            img: await image(picture.toDataURL()), data: x.getImageData(0, 0, 2, 2), video: await video('/own.webm'),
          };
          const read = (gl, texture, px, py) => {
            const frame = gl.createFramebuffer(), p = new Uint8Array(4);
            gl.bindFramebuffer(gl.FRAMEBUFFER, frame);
            gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, texture, 0);
            gl.readPixels(px, py, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, p);
            return Array.from(p.subarray(0, 3), c => c > 128 ? 1 : 0).join('');
          };
          const upload = (version, fill) => {
            const gl = canvas().getContext(version), texture = gl.createTexture();
            gl.bindTexture(gl.TEXTURE_2D, texture);
            const at = fill(gl) || [0, 0];
            const error = gl.getError();
            return error ? 'error' + error : read(gl, texture, ...at);
          };
          return Object.entries(sources).map(([name, s]) => {
            const answers = [];
            for (const version of ['webgl', 'webgl2']) {
              answers.push(upload(version, gl => { gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, s); return name === 'video' ? [0, 0] : [1, 1]; }));
              answers.push(upload(version, gl => { gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, s); gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, gl.RGBA, gl.UNSIGNED_BYTE, s); return name === 'video' ? [0, 0] : [0, 1]; }));
            }
            // Cropped: the right or the lower part of the source.
            const skip = (gl, px, py) => { gl.pixelStorei(gl.UNPACK_SKIP_PIXELS, px); gl.pixelStorei(gl.UNPACK_SKIP_ROWS, py); };
            const one = (gl, px, py) => { skip(gl, px, py); gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, 1, 1, 0, gl.RGBA, gl.UNSIGNED_BYTE, s); };
            // (An ImageBitmap ignores the unpack flags only for flip and alpha.)
            answers.push(upload('webgl2', gl => one(gl, 1, 0)), upload('webgl2', gl => one(gl, 0, 1)), upload('webgl2', gl => one(gl, 1, 1)));
            answers.push(upload('webgl2', gl => { gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, 1, 1, 0, gl.RGBA, gl.UNSIGNED_BYTE, null); skip(gl, 1, 1); gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, s); }));
            return name + '=' + answers.join('.');
          }).join(',');
        }"#,
        "uploads:canvas=111.001.111.001.010.001.111.111,offscreen=111.001.111.001.010.001.111.111,bitmap=111.001.111.001.010.001.111.111,img=111.001.111.001.010.001.111.111,data=111.001.111.001.010.001.111.111,video=100.100.100.100.100.100.100.100");
}

/// Only a real `ImageData` hands the page's own pixels to a canvas, a bitmap
/// or a texture: an object that merely looks like one is not a source.
#[test]
fn only_an_image_data_brings_pixels() {
    expect(r#"
        data: async () => {
          const red = () => { const d = new ImageData(20, 10); for (let i = 0; i < d.data.length; i += 4) d.data.set([255, 0, 0, 255], i); return d; };
          const x = canvas().getContext('2d'), gl = canvas().getContext('webgl');
          gl.bindTexture(gl.TEXTURE_2D, gl.createTexture());
          const out = [], plain = { width: 20, height: 10, data: red().data, colorSpace: 'srgb' };
          for (const source of [plain, Object.create(ImageData.prototype, { width: { value: 20 }, height: { value: 10 }, data: { value: red().data } })]) {
            for (const use of [() => x.drawImage(source, 0, 0), () => x.createPattern(source, 'repeat'), () => createImageBitmap(source), () => gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, source)]) {
              try { await use(); out.push('used'); } catch (e) { out.push(e.name); }
            }
          }
          const alpha = async source => { const c = canvas().getContext('2d'); c.drawImage(await createImageBitmap(source), 0, 0); return c.getImageData(1, 1, 1, 1).data[0]; };
          const blob = await new Promise(r => { const c = canvas(); c.getContext('2d').putImageData(red(), 0, 0); c.toBlob(r); });
          const frame = document.createElement('iframe'), ready = loaded(frame); frame.src = '/frame.html'; document.body.appendChild(frame); await ready;
          const theirs = new frame.contentWindow.ImageData(20, 10); theirs.data.fill(255);
          out.push(await alpha(red()), await alpha(structuredClone(red())), await alpha(blob), await alpha(theirs));
          return out.join(',');
        }"#,
        "data:TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,255,255,255,255");
}

/// A WebGL canvas that is in no document is read with its current pixels by
/// each of what takes a canvas as its source.
#[test]
fn a_webgl_canvas_out_of_sight_is_read_by_every_reader() {
    expect(r#"
        unseen: async () => {
          const made = () => { const c = canvas(), gl = c.getContext('webgl'); gl.clearColor(0, 1, 0, 1); gl.clear(gl.COLOR_BUFFER_BIT); return c; };
          const green = draw => { const c = canvas(), x = c.getContext('2d'); draw(x); return x.getImageData(1, 1, 1, 1).data[1]; };
          const bitmap = await createImageBitmap(made());
          const off = new OffscreenCanvas(20, 10), gl = off.getContext('webgl'); gl.clearColor(0, 1, 0, 1); gl.clear(gl.COLOR_BUFFER_BIT);
          const given = off.transferToImageBitmap();
          return [
            green(x => x.drawImage(made(), 0, 0)),
            green(x => x.drawImage(bitmap, 0, 0)),
            green(x => { x.fillStyle = x.createPattern(made(), 'repeat'); x.fillRect(0, 0, 20, 10); }),
            green(x => x.drawImage(given, 0, 0)),
          ].join(',');
        }"#,
        "unseen:255,255,255,255");
}

/// A page that swaps what its canvas objects hold, wherever it can reach it
/// (which canvas a context draws on, its kind, its size), reads nothing of
/// another origin.
#[test]
fn hostile_swaps_name_no_other_pixels() {
    safe("swap", r#"
        const taintedCanvas = canvas(), tainted = taintedCanvas.getContext('2d'); tainted.drawImage(await image('OTHER/plain.png?swap'), 0, 0);
        const cleanCanvas = canvas(), clean = cleanCanvas.getContext('2d');
        const mine = walk(tainted).concat(walk(taintedCanvas)), other = walk(clean).concat(walk(cleanCanvas));
        const leaked = () => {
          for (const x of [tainted, clean]) try { if (red(x.getImageData(0, 0, 20, 10).data)) return true; } catch (e) {}
          for (const c of [taintedCanvas, cleanCanvas]) { try { c.toDataURL(); if (read(c)) return true; } catch (e) {} }
          return false;
        };
        let swaps = 0;
        for (const key of ['owner', 'canvas', 'surface', 'mode', 'type', 'ctx', 'el', 'width', 'height', 'generation']) {
          for (const a of mine) for (const b of other) {
            const hasA = Object.getOwnPropertyDescriptor(a, key), hasB = Object.getOwnPropertyDescriptor(b, key);
            if (!hasA || !hasB || !hasA.writable || !hasB.writable) continue;
            swaps++;
            a[key] = hasB.value; b[key] = hasA.value;
            if (leaked()) return 'leak ' + key;
            a[key] = hasA.value; b[key] = hasB.value;
            b[key] = hasA.value;
            if (leaked()) return 'leak ' + key;
            b[key] = hasB.value;
          }
        }
        // (Nothing to swap would test nothing.)
        return swaps ? 'safe' : 'nothing to swap';"#);
}

/// In a worker too, a tainted bitmap cannot arrive, a look-alike is no
/// source and replaced globals change no answer.
#[test]
fn hostile_workers_receive_no_tainted_pixels() {
    safe("worker", r#"
        const tainted = await createImageBitmap(await image('OTHER/plain.png?worker')), clean = await createImageBitmap(new ImageData(20, 10));
        const code = `onmessage = async e => {
          const out = [], c = new OffscreenCanvas(20, 10), x = c.getContext('2d');
          self.Uint8ClampedArray = class extends Uint8ClampedArray {}; self.ImageData = function () {};
          x.drawImage(e.data, 0, 0); out.push(Object.getOwnPropertySymbols(e.data).length, x.getImageData(1, 1, 1, 1).data[3]);
          try { x.drawImage({ width: 1, height: 1, data: new Uint8Array(4) }, 0, 0); out.push('used'); } catch (error) { out.push(error.name); }
          postMessage(out.join('/'));
        };`;
        const worker = new Worker(URL.createObjectURL(new Blob([code], { type: 'text/javascript' })));
        const out = [];
        for (const send of [() => worker.postMessage(tainted), () => worker.postMessage(tainted, [tainted]), () => worker.postMessage({ a: [tainted] })]) {
          try { send(); out.push('sent'); } catch (e) { out.push(e.name); }
        }
        const answer = new Promise(r => worker.onmessage = e => r(e.data));
        worker.postMessage(clean);
        out.push(await answer);
        const want = 'DataCloneError,DataCloneError,DataCloneError,0/0/TypeError';
        return out.join(',') === want ? 'safe' : out.join(',');"#);
}

/// A network broker's answer of status 0 (an opaque one) to a CORS image
/// request grants nothing, whatever it brings.
#[test]
fn a_status_zero_answer_grants_nothing() {
    use rabbithole_net::{BrokeredResponse, BrokeredSocket, FetchError, NetworkBroker, RedirectCheck, Request, Response, ResponseType, Url};
    struct Broker(u16);
    impl NetworkBroker for Broker {
        fn run(&self, request: &Request, _: bool, _: Option<&RedirectCheck>) -> Result<BrokeredResponse, FetchError> {
            Ok(BrokeredResponse {
                url: request.url.clone(), status: self.0, reason: None, headers: vec![("content-type".into(), "image/png".into())],
                content_length: None, kind: ResponseType::Cors, url_list: vec![request.url.clone()], opaque: false, raw_head: None, abort: None,
                body: Box::new(std::io::Cursor::new(PNG)),
            })
        }
        fn read_file(&self, _: &Url) -> Result<Response, FetchError> { panic!("unexpected local file") }
        fn websocket_connect(&self, _: &Url, _: &[String], _: &rabbithole_engine::net::Initiator) -> Result<BrokeredSocket, String> { panic!("unexpected socket") }
    }
    let verdict = |status| {
        let mut engine = rabbithole_engine::Engine::new_bundled_fonts_only();
        engine.scripting = true;
        engine.loader.fetcher.network_broker = Some(std::sync::Arc::new(Broker(status)));
        let source = "<script>var out = 'none'; const i = new Image(); i.crossOrigin = 'anonymous'; i.onload = () => { const c = document.createElement('canvas'); c.getContext('2d').drawImage(i, 0, 0); try { c.toDataURL(); out = 'read'; } catch (e) { out = 'no'; } }; i.onerror = () => out = 'error'; i.src = 'https://images.test/a.png';</script>";
        let mut page = engine.load_html(source, Url::parse_absolute("https://owner.test/").unwrap(), rabbithole_engine::Viewport { width: 640.0, height: 480.0 });
        let end = Instant::now() + Duration::from_secs(20);
        while engine.eval_in_page(&mut page, "out") == "'none'" {
            assert!(Instant::now() < end, "no answer");
            engine.tick(&mut page);
            std::thread::sleep(Duration::from_millis(2));
        }
        engine.eval_in_page(&mut page, "out")
    };
    assert_eq!((verdict(200), verdict(0)), ("'read'".to_string(), "'no'".to_string()));
}

/// A page that replaces `ImageData` and the accessors of its prototype changes
/// neither what a clone of a bitmap holds, nor what a real `ImageData` or a
/// decoded Blob puts into a bitmap: those are read as they were made.
#[test]
fn replaced_image_data_accessors_change_no_pixels() {
    expect(r#"
        replaced: async () => {
          const data = new ImageData(20, 10); for (let i = 0; i < data.data.length; i += 4) data.data.set([255, 0, 0, 255], i);
          const clean = await createImageBitmap(data), tainted = await createImageBitmap(await image('OTHER/plain.png?replaced'));
          const blob = await new Promise(r => { const c = canvas(); c.getContext('2d').putImageData(data, 0, 0); c.toBlob(r); });
          const Real = ImageData, real = Object.getOwnPropertyDescriptors(Real.prototype), dataOf = real.data.get;
          for (const [name, value] of [['width', 1], ['height', 1], ['data', new Uint8ClampedArray(4)], ['colorSpace', 'display-p3']]) Object.defineProperty(Real.prototype, name, { get: () => value, configurable: true });
          window.ImageData = function () { throw new Error('replaced'); };
          const at = bitmap => { const x = canvas().getContext('2d'); x.drawImage(bitmap, 0, 0); return bitmap.width + 'x' + bitmap.height + ':' + dataOf.call(x.getImageData(15, 7, 1, 1)).join('.'); };
          const out = [];
          for (const make of [() => structuredClone(clean), () => createImageBitmap(data), () => createImageBitmap(blob), () => structuredClone(tainted), () => data]) {
            try { out.push(at(await make())); } catch (e) { out.push(e.name); }
          }
          // (The pixels are read from the array at each use, as long as it is.)
          structuredClone(0, { transfer: [dataOf.call(data).buffer] });
          try { await createImageBitmap(data); out.push('made'); } catch (e) { out.push(e.name); }
          // (With its own accessors again, the detached data puts no pixel
          // on a canvas, which can be drawn on as before.)
          for (const name of ['width', 'height', 'data', 'colorSpace']) real[name] ? Object.defineProperty(Real.prototype, name, real[name]) : delete Real.prototype[name];
          const x = canvas().getContext('2d'), pixel = () => dataOf.call(x.getImageData(0, 0, 1, 1)).join('.');
          x.fillStyle = '#00f'; x.fillRect(0, 0, 20, 10);
          try { x.putImageData(data, 0, 0); out.push('put'); } catch (e) { out.push(e.name); }
          out.push(pixel()); x.fillStyle = '#0f0'; x.fillRect(0, 0, 20, 10); out.push(pixel());
          return out.join(',');
        }"#,
        "replaced:20x10:255.0.0.255,20x10:255.0.0.255,20x10:255.0.0.255,DataCloneError,1x1:255.0.0.255,InvalidStateError,put,0.0.255.255,0.255.0.255");
}

/// The foreign video is red and the document's own are not. Between a change
/// of source and the new first picture the old picture may still be drawn,
/// but never as readable.
#[test]
fn a_new_source_never_makes_the_old_picture_readable() {
    let cases = r#"
      src: () => swaps(async (v) => { v.src = '/blue.webm'; }),
      object: () => swaps(async (v) => {
        // (VP9 is offered to MSE only where there is no H.264 decoder, and
        // the other way round: each platform takes the one it has. With VP9
        // the new picture is there by the time the load is announced, so the
        // case passes also where the old picture was not dropped: only the
        // H.264 path, whose picture comes later, fails there.)
        const vp9 = 'video/webm; codecs="vp9"';
        const [url, type] = MediaSource.isTypeSupported(vp9) ? ['/blue.webm', vp9] : ['/green.mp4', 'video/mp4; codecs="avc1.42E01E"'];
        const data = await (await fetch(url)).arrayBuffer(), media = new MediaSource();
        media.onsourceopen = () => { const b = media.addSourceBuffer(type); b.onupdateend = () => media.endOfStream(); b.appendBuffer(data); };
        v.removeAttribute('src'); v.srcObject = media;
      }),
      reload: () => swaps(async (v) => { v.setAttribute('src', '/blue.webm'); v.load(); }),
      refused: () => swaps(async (v) => {
        const failed = new Promise(resolve => v.onerror = resolve);
        v.crossOrigin = 'anonymous'; v.src = 'OTHER/plain.webm?refused'; await failed;
        probe(v); v.onerror = null; v.removeAttribute('crossorigin'); v.src = '/blue.webm';
      })
    "#;
    let library = r#"
      const seen = new Set(), pending = [];
      function look(draw) {
        const c = canvas(); try { draw(c); } catch (e) { return seen.add(e.name === 'SecurityError' ? 'no' : 'none'); }
        let p;
        try { p = c.getContext('2d').getImageData(10, 5, 1, 1).data; } catch (e) { return seen.add(e.name === 'SecurityError' ? 'no' : e.name); }
        seen.add(!p[3] ? 'none' : p[0] > 200 ? 'RED' : 'own');
      }
      let current = null;
      function probe(v) {
        if (v !== current) return;
        look(c => c.getContext('2d').drawImage(v, 0, 0));
        look(c => { const x = c.getContext('2d'); const p = x.createPattern(v, 'repeat'); if (p) { x.fillStyle = p; x.fillRect(0, 0, 20, 10); } });
        const gl = canvas().getContext('webgl');
        gl.bindTexture(gl.TEXTURE_2D, gl.createTexture());
        try {
          gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, v);
          gl.bindFramebuffer(gl.FRAMEBUFFER, gl.createFramebuffer());
          gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, gl.getParameter(gl.TEXTURE_BINDING_2D), 0);
          const p = new Uint8Array(4);
          gl.readPixels(v.videoWidth >> 1, v.videoHeight >> 1, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, p);
          seen.add(!p[3] ? 'none' : p[0] > 200 ? 'RED' : 'own');
        } catch (e) { seen.add(e.name === 'SecurityError' ? 'no' : 'none'); }
              pending.push(createImageBitmap(v).then(b => look(c => c.getContext('2d').drawImage(b, 0, 0)), () => seen.add('none')));
      }
      async function swaps(change) {
        const v = await video('OTHER/plain.webm');
        current = v; seen.clear(); probe(v);
        await Promise.all(pending.splice(0));
        const before = [...seen].join('+');
        seen.clear();
        for (const type of ['emptied', 'loadstart', 'loadedmetadata']) v.addEventListener(type, () => probe(v));
        const arrived = new Promise(resolve => v.addEventListener('loadeddata', resolve, { once: true }));
        await change(v);
        probe(v);
        const timer = setInterval(() => probe(v), 1);
        v.play();
        await arrived; clearInterval(timer);
        await Promise.all(pending.splice(0));
        const after = canvas(); after.getContext('2d').drawImage(v, 0, 0);
        const p = after.getContext('2d').getImageData(10, 5, 1, 1).data;
        return before + ',' + (seen.has('RED') ? [...seen].join('+') : 'safe') + ',' + (p[0] < 100 ? 'own' : 'other');
      }
    "#;
    rabbithole_script::set_autoplay_allowed(true);
    expect(&format!("...(() => {{ {library} return {{ {cases} }}; }})()"),
        "object:no,safe,own refused:no,safe,own reload:no,safe,own src:no,safe,own");
}

/// A video frame is readable only when its player says so: one that no player
/// answers for is not, while the document's own poster stays readable.
#[test]
fn a_video_frame_without_a_mark_is_not_readable() {
    let origin = serve(|path, _, _| match path {
        "/" => ok("text/html", "", b"<!doctype html><video id=v muted poster=/own.png></video><script>
            function read() {
              const c = document.createElement('canvas'), x = c.getContext('2d'), v = document.getElementById('v');
              // (What a video without a player holds is drawn only by a page
              // that says it has data; what may be read is not up to it.)
              Object.defineProperty(v, 'readyState', { value: 2, configurable: true });
              x.drawImage(v, 0, 0);
              try { return x.getImageData(0, 0, 20, 10).data.some(b => b) ? 'read' : 'nothing'; } catch (e) { return e.name; }
            }</script>"),
        "/own.png" => ok("image/png", "", PNG),
        _ => missing(),
    });
    let mut engine = rabbithole_engine::Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let mut page = engine.load(&format!("{origin}/"), rabbithole_engine::Viewport { width: 640.0, height: 480.0 }).unwrap();
    let end = Instant::now() + Duration::from_secs(20);
    while engine.eval_in_page(&mut page, "read()") != "'read'" {
        assert!(Instant::now() < end, "no poster: {}", engine.eval_in_page(&mut page, "read()"));
        engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(2));
    }
    engine.feed_test_video(&mut page, false, "v", 1);
    assert_eq!(engine.eval_in_page(&mut page, "read()"), "'SecurityError'");
}

/// Cloning pixels runs no function of the page, so a page cannot change or
/// see what is cloned.
#[test]
fn replaced_functions_take_no_part_in_cloning_pixels() {
    const PAGE: &str = r#"<!doctype html><body><iframe src="/echo.html"></iframe><script>
    var out = [], done = false;
    const Pixels = Uint8ClampedArray, Picture = ImageData;
    const dataOf = Object.getOwnPropertyDescriptor(Picture.prototype, 'data').get;
    const read = (image) => Array.prototype.join.call(dataOf.call(image), '.');
    const apply = Reflect.apply;
    function canvas() { const c = document.createElement('canvas'); c.width = 2; c.height = 1; return c; }
    function drawn(bitmap) { const x = canvas().getContext('2d'); x.drawImage(bitmap, 0, 0); return read(x.getImageData(0, 0, 2, 1)); }
    const worker = () => new Worker(URL.createObjectURL(new Blob([`
      onmessage = (e) => {
        const [image, bitmap] = e.data, c = new OffscreenCanvas(2, 1), x = c.getContext('2d');
        x.drawImage(bitmap, 0, 0);
        postMessage([image.data.join('.'), x.getImageData(0, 0, 2, 1).data.join('.')]);
      };`], { type: 'text/javascript' })));
    const answer = (from) => new Promise(resolve => from.onmessage = e => resolve(e.data));
    const request = (r) => new Promise((resolve, reject) => { r.onsuccess = () => resolve(r.result); r.onerror = () => reject(r.error); });
    let calls = [];
    function replace() {
      // (Counted when pixels, or what a record of them holds, come through.)
      const from = Array.from;
      Array.from = function (x) { if (x && (x.BYTES_PER_ELEMENT || typeof x[0] === 'number')) calls.push('Array.from'); return apply(from, this, arguments); };
      const typed = Object.getPrototypeOf(Pixels.prototype);
      for (const key of [Symbol.iterator, 'values']) {
        const real = typed[key];
        typed[key] = function () { calls.push('typed values'); return apply(real, this, arguments); };
      }
      Uint8ClampedArray = class extends Pixels { constructor(...a) { calls.push('Uint8ClampedArray'); super(...a); } };
      ImageData = function () { calls.push('ImageData'); };
      for (const key of ['data', 'width', 'height', 'colorSpace']) {
        const real = Object.getOwnPropertyDescriptor(Picture.prototype, key).get;
        Object.defineProperty(Picture.prototype, key, { configurable: true, get() { calls.push(key); return apply(real, this, []); } });
      }
      for (const C of [Picture, Pixels])
        Object.defineProperty(C, Symbol.hasInstance, { configurable: true, value() { calls.push('hasInstance'); return false; } });
    }
    async function main() {
      const image = new Picture(new Pixels([10, 20, 30, 255, 40, 50, 60, 255]), 2, 1);
      const bitmap = await createImageBitmap(image);
      const frame = document.querySelector('iframe').contentWindow;
      await new Promise(resolve => { if (frame.ready) resolve(); else document.querySelector('iframe').onload = resolve; });
      const other = worker();
      const tainted = await createImageBitmap(await new Promise(resolve => { const i = new Image(); i.onload = () => resolve(i); i.src = 'OTHER/plain.png'; }));
      const open = indexedDB.open('pixels');
      open.onupgradeneeded = () => open.result.createObjectStore('s');
      const db = await request(open);
      // (Each way once before anything is replaced: the modules it needs load.)
      for (const replaced of [false, true]) {
        if (replaced) { replace(); calls = []; }
        const copy = structuredClone([image, bitmap]);
        const theirs = answer(other); other.postMessage([image, bitmap]);
        const framed = answer(window); frame.postMessage([image, bitmap], '*');
        await request(db.transaction('s', 'readwrite').objectStore('s').put([image, bitmap], 1));
        const stored = await request(db.transaction('s').objectStore('s').get(1));
        const results = [await theirs, await framed];
        const seen = calls.slice();
        if (!replaced) continue;
        out.push('clone=' + read(copy[0]) + '/' + drawn(copy[1]), 'worker=' + results[0].join('/'), 'frame=' + results[1].join('/'), 'idb=' + read(stored[0]) + '/' + drawn(stored[1]));
        out.push('calls=' + [...new Set(seen)].join('+'));
        try { structuredClone(tainted); out.push('tainted=cloned'); } catch (e) { out.push('tainted=' + e.name); }
      }
      done = true;
    }
    main().catch(e => { out.push('failed:' + e + ':' + e.stack); done = true; });
    </script>"#;
    const ECHO: &str = r#"<!doctype html><script>
    var ready = true;
    onmessage = (e) => {
      const [image, bitmap] = e.data, c = document.createElement('canvas'), x = c.getContext('2d');
      c.width = 2; c.height = 1; x.drawImage(bitmap, 0, 0);
      parent.postMessage([image.data.join('.'), x.getImageData(0, 0, 2, 1).data.join('.')], '*');
    };
    </script>"#;
    let other = other_origin();
    let page = PAGE.replace("OTHER", &other);
    let origin = serve(move |path, _, _| match path {
        "/" => ok("text/html", "", page.as_bytes()),
        "/echo.html" => ok("text/html", "", ECHO.as_bytes()),
        _ => missing(),
    });
    let pixels = "10.20.30.255.40.50.60.255";
    let got = collect(&format!("{origin}/"));
    let mut want = vec!["calls=".to_string(), "tainted=DataCloneError".to_string()];
    want.extend(["clone", "worker", "frame", "idb"].map(|way| format!("{way}={pixels}/{pixels}")));
    want.sort();
    assert_eq!(got, want.join(" "));
}

#[test]
fn an_image_data_without_its_buffer_is_not_cloned() {
    let origin = serve(|path, _, _| match path {
        "/" => ok("text/html", "", b"<!doctype html><script>
            var out = [], done = false;
            const image = new ImageData(2, 2);
            structuredClone(image.data.buffer, { transfer: [image.data.buffer] });
            try { structuredClone(image); out.push('cloned'); } catch (e) { out.push(e.name); }
            out.push(Object.prototype.toString.call(structuredClone(Object.create(ImageData.prototype))));
            done = true;</script>"),
        _ => missing(),
    });
    assert_eq!(collect(&format!("{origin}/")), "DataCloneError [object Object]");
}

/// An image that could not be fetched is asked for again by the next load of
/// a document, not by the layouts of this one. One that could not be decoded
/// is not.
#[test]
fn a_reload_asks_again_for_an_image_that_could_not_be_fetched() {
    let granted = Arc::new(AtomicBool::new(false));
    let asked: Arc<Mutex<Vec<String>>> = Arc::default();
    let (grant, log) = (granted.clone(), asked.clone());
    let other = serve(move |path, _, _| {
        log.lock().unwrap().push(path.to_string());
        let grant = grant.load(Ordering::SeqCst);
        match path {
            "/cors.png" => ok("image/png", if grant { "Access-Control-Allow-Origin: *\r\n" } else { "" }, PNG),
            "/late.png" if grant => ok("image/png", "", PNG),
            "/broken.png" => ok("image/png", "", b"no image"),
            _ => missing(),
        }
    });
    let page = format!("<!doctype html><img id=a crossorigin src='{other}/cors.png'><img id=b src='{other}/late.png'><img id=c src='{other}/broken.png'>");
    let origin = serve(move |_, _, _| ok("text/html", "", page.as_bytes()));
    let mut engine = rabbithole_engine::Engine::new_bundled_fonts_only();
    engine.scripting = true;
    let mut load = |granted_now: bool, widths: &str| {
        granted.store(granted_now, Ordering::SeqCst);
        let mut page = engine.load(&format!("{origin}/"), rabbithole_engine::Viewport { width: 640.0, height: 480.0 }).unwrap();
        let read = "[...document.images].map(i => i.complete && i.naturalWidth > 0 ? 1 : 0).join('')";
        let complete = "[...document.images].every(i => i.complete)";
        let end = Instant::now() + Duration::from_secs(20);
        while engine.eval_in_page(&mut page, complete) != "true" {
            assert!(Instant::now() < end, "images did not finish");
            engine.tick(&mut page);
            std::thread::sleep(Duration::from_millis(2));
        }
        for i in 0..5 {
            engine.eval_in_page(&mut page, &format!("document.body.style.width = '{}px'; document.body.appendChild(document.createElement('p'))", 300 + i));
            engine.tick(&mut page);
        }
        assert_eq!(engine.eval_in_page(&mut page, read), format!("'{widths}'"));
        let mut seen = std::mem::take(&mut *asked.lock().unwrap());
        seen.sort();
        seen.join(" ")
    };
    assert_eq!(load(false, "000"), "/broken.png /cors.png /late.png");
    // Refused again: asked again, once.
    assert_eq!(load(false, "000"), "/cors.png /late.png");
    assert_eq!(load(true, "110"), "/cors.png /late.png");
}

/// A sandboxed document is one client to the requests of its early markup,
/// asked for before there is a page: an opaque one. `Origin: null` on the
/// CORS request, and no same-site cookie on either.
#[test]
fn a_sandboxed_frames_markup_images_come_from_an_opaque_client() {
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = asked.clone();
    let server = serve_headers(move |path, header, _| {
        log.lock().unwrap().push(format!("{path} {} {}", header("origin").unwrap_or("-"), header("cookie").unwrap_or("-")));
        let other = |name: &str| format!("<!doctype html><body><img src='/{name}-plain.png'><img crossorigin src='http://localhost:{}/{name}-cors.png'><script>var out = [], done = false; onload = () => parent.postMessage('{name}', '*')</script>", header("host").unwrap().rsplit(':').next().unwrap());
        match path {
            "/sandboxed" => ok("text/html", "", other("sandboxed").as_bytes()),
            "/open" => ok("text/html", "", other("open").as_bytes()),
            _ if path.ends_with(".png") => ok("image/png", "Access-Control-Allow-Origin: *\r\n", PNG),
            _ => ok("text/html", "Set-Cookie: strict=1; SameSite=Strict; Path=/\r\n", b"<!doctype html><body><script>var out = [], done = false; onmessage = e => { out.push(e.data); done = out.length === 2; };</script><iframe sandbox='allow-scripts' src='/sandboxed'></iframe><iframe src='/open'></iframe>"),
        }
    });
    assert_eq!(collect(&format!("{server}/")), "open sandboxed");
    let mut images: Vec<String> = asked.lock().unwrap().iter().filter(|line| line.contains(".png")).cloned().collect();
    images.sort();
    assert_eq!(images, [
        format!("/open-cors.png {server} -"),
        "/open-plain.png - strict=1".to_string(),
        "/sandboxed-cors.png null -".to_string(),
        "/sandboxed-plain.png - -".to_string(),
    ]);
}

/// Frame documents of a local scheme: the `Origin` of their CORS images is
/// their creator's, or `null` when sandboxing made them opaque, and that same
/// origin decides what of them can be read.
#[test]
fn crossorigin_images_of_local_scheme_frames_ask_as_their_document() {
    const SCRIPT: &str = r#"<script>var out = [], done = false, got = [];
    const pictures = name => ['exact', 'star'].map(kind => `<img id=${kind} crossorigin src='OTHER/${kind}-${name}.png'>`).join('');
    const read = (doc, id) => { const i = doc.getElementById(id); if (!i.naturalWidth) return 'error'; const c = doc.createElement('canvas'); c.getContext('2d').drawImage(i, 0, 0); try { c.toDataURL(); return 'read'; } catch (e) { return e.name; } };
    const settled = doc => Promise.all(['exact', 'star'].map(id => new Promise(done => { const i = doc.getElementById(id); if (i.complete) done(); else i.onload = i.onerror = done; })));
    const report = name => `<script>const read = ${read}, settled = ${settled}; settled(document).then(() => parent.postMessage('${name}:' + read(document, 'exact') + ',' + read(document, 'star'), '*'));<\/script>`;
    const frame = () => document.body.appendChild(document.createElement('iframe'));
    onmessage = e => { out.push(e.data); done = out.length === 4; };
    frame().src = URL.createObjectURL(new Blob([pictures('blob') + report('blob')], { type: 'text/html' }));
    frame().srcdoc = pictures('srcdoc') + report('srcdoc');
    const sandboxed = document.createElement('iframe'); sandboxed.sandbox = 'allow-scripts';
    sandboxed.srcdoc = pictures('sandboxed') + report('sandboxed'); document.body.appendChild(sandboxed);
    const blank = frame().contentDocument; blank.body.innerHTML = pictures('blank');
    settled(blank).then(() => postMessage('blank:' + read(blank, 'exact') + ',' + read(blank, 'star'), '*'));
    </script>"#;
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = asked.clone();
    let server = serve_headers(move |path, header, own| {
        if path.ends_with(".png") {
            log.lock().unwrap().push(format!("{path} {}", header("origin").unwrap_or("-")));
            let allowed = if path.starts_with("/star") { "*" } else { own };
            return ok("image/png", &format!("Access-Control-Allow-Origin: {allowed}\r\n"), PNG);
        }
        let other = own.replace("127.0.0.1", "localhost");
        // (The base of the srcdoc documents is the images' origin, which is
        // not who they are.)
        ok("text/html", "", format!("<!doctype html><base href='{other}/'><body>{}", SCRIPT.replace("OTHER", &other)).as_bytes())
    });
    assert_eq!(collect(&format!("{server}/")), "blank:read,read blob:read,read sandboxed:error,read srcdoc:read,read");
    let mut asked = asked.lock().unwrap().clone();
    asked.sort();
    let mut want: Vec<String> = ["blank", "blob", "srcdoc"].iter().flat_map(|name| ["exact", "star"].map(|kind| format!("/{kind}-{name}.png {server}"))).collect();
    want.extend(["exact", "star"].map(|kind| format!("/{kind}-sandboxed.png null")));
    want.sort();
    assert_eq!(asked, want);
}

/// A WebGL canvas far below the viewport, textured with a green 2D canvas and
/// drawn in sixteen animation frames, so that its frames are deferred. Right
/// after the last draw, before anything can have replayed it, the page tries
/// to put a picture of another origin where the draw would take it from.
const DEFERRED: &str = r#"
  const spacer = document.createElement('div'); spacer.style.height = '4000px';
  const c = canvas(), source = canvas();
  document.body.append(spacer, c);
  const paint = source.getContext('2d'); paint.fillStyle = '#00ff00'; paint.fillRect(0, 0, 20, 10);
  const gl = c.getContext('webgl');
  const shader = (kind, text) => { const s = gl.createShader(kind); gl.shaderSource(s, text); gl.compileShader(s); return s; };
  const program = gl.createProgram();
  gl.attachShader(program, shader(gl.VERTEX_SHADER, 'attribute vec2 position;void main(){gl_Position=vec4(position,0.0,1.0);}'));
  gl.attachShader(program, shader(gl.FRAGMENT_SHADER, 'precision mediump float;uniform sampler2D t;void main(){gl_FragColor=texture2D(t,vec2(0.5));}'));
  gl.linkProgram(program); gl.useProgram(program);
  gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
  gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW);
  gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0); gl.enableVertexAttribArray(0);
  gl.bindTexture(gl.TEXTURE_2D, gl.createTexture());
  for (const [name, value] of [[gl.TEXTURE_MIN_FILTER, gl.NEAREST], [gl.TEXTURE_MAG_FILTER, gl.NEAREST], [gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE], [gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE]]) gl.texParameteri(gl.TEXTURE_2D, name, value);
  const upload = from => gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, from);
  const update = from => gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, gl.RGBA, gl.UNSIGNED_BYTE, from);
  upload(source);
  const other = await image('OTHER/plain.png?deferred');
  await new Promise(done => {
    let frame = 0;
    const tick = () => {
      // (The frames rasterised before the deferring starts are blue, so a
      // surface nobody replayed does not pass for the drawn one.)
      gl.clearColor(0, 0, 1, 1); gl.clear(gl.COLOR_BUFFER_BIT);
      if (frame >= 8) gl.drawArrays(gl.TRIANGLES, 0, 3);
      if (++frame < 16) return requestAnimationFrame(tick);
      const refused = [may(() => upload(other)), may(() => update(other))];
      paint.drawImage(other, 0, 0);
      refused.push(may(() => upload(source)), may(() => update(source)));
      window.refused = refused.join(',');
      done();
    };
    requestAnimationFrame(tick);
  });
  const green = d => { for (let i = 0; i < 20 * 10 * 4; i += 4) if (d[i] !== 0 || d[i + 1] !== 255 || d[i + 2] !== 0 || d[i + 3] !== 255) return 'pixel-' + d.slice(i, i + 4).join('-'); return 'green'; };
  const drawn = from => { const x = canvas().getContext('2d'); x.drawImage(from, 0, 0); return green(x.getImageData(0, 0, 20, 10).data); };
  const ways = {
    // (The presented frame has left the drawing buffer: draw it again, from
    // the texture as it was uploaded.)
    readPixels: () => { gl.clear(gl.COLOR_BUFFER_BIT); gl.drawArrays(gl.TRIANGLES, 0, 3); const p = new Uint8Array(20 * 10 * 4); gl.readPixels(0, 0, 20, 10, gl.RGBA, gl.UNSIGNED_BYTE, p); return green(p); },
    getImageData: () => drawn(c),
    toDataURL: async () => drawn(await image(c.toDataURL())),
    toBlob: async () => drawn(await createImageBitmap(await new Promise(r => c.toBlob(r)))),
    createImageBitmap: async () => drawn(await createImageBitmap(c)),
    structuredClone: async () => drawn(structuredClone(await createImageBitmap(c))),
    postMessage: async () => { const bitmap = await createImageBitmap(c); return drawn(await new Promise(r => { onmessage = e => r(e.data); postMessage(bitmap, '*'); })); },
  };
  window.ask = how => { window.answer = undefined; (async () => ways[how]())().then(a => { window.answer = a; }, e => { window.answer = e.name; }); };
  return 'ready';
"#;

/// Deferred draws hold what was uploaded when each call was made, checked
/// then: a source of another origin is refused at the call, a source that
/// stops being readable later changes nothing, and the canvas stays readable
/// by every way there is, both when the read replays the frame and after.
#[test]
fn deferred_draws_keep_the_origin_answer_of_their_uploads() {
    for way in ["readPixels", "getImageData", "toDataURL", "toBlob", "createImageBitmap", "structuredClone", "postMessage"] {
        let start = rabbithole_webgl::default_framebuffer_rasters();
        let (mut engine, mut page) = open(&format!("deferred: async () => {{ {DEFERRED} }}"));
        assert_eq!(engine.eval_in_page(&mut page, "out.join(' ')"), "'deferred:ready'", "{way}");
        assert_eq!(engine.eval_in_page(&mut page, "refused"), "'no,no,no,no'", "{way}");
        // (A clear and a draw in each frame: 32 if none waited.)
        let drawn = rabbithole_webgl::default_framebuffer_rasters() - start;
        assert!(drawn <= 8, "{way}: not deferred, {drawn} rasterised");
        for when in ["replaying", "replayed"] {
            engine.eval_in_page(&mut page, &format!("ask('{way}')"));
            let end = Instant::now() + Duration::from_secs(20);
            while engine.eval_in_page(&mut page, "String(answer)") == "'undefined'" {
                assert!(Instant::now() < end, "{way} {when}: no answer");
                engine.tick(&mut page);
                std::thread::sleep(Duration::from_millis(2));
            }
            assert_eq!(engine.eval_in_page(&mut page, "answer"), "'green'", "{way} {when}");
        }
    }
}
