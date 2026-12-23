//! A canvas gives back the pixels of an image or video only to a document
//! that may read the response they came from (HTML "origin-clean", Fetch
//! response tainting). Each case loads a source and tries to read it.

use std::io::{BufRead as _, Write as _};
use std::time::{Duration, Instant};

const PNG: &[u8] = include_bytes!("fixtures/images/red_20x10.png");
const WEBM: &[u8] = include_bytes!("../../media/tests/fixtures/red-av1.webm");

type Reply = (&'static str, String, Vec<u8>);

/// Serves `route(path, Origin header)`: status, extra headers, body.
fn serve(route: impl Fn(&str, Option<&str>, &str) -> Reply + Send + Sync + 'static) -> String {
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
                let mut request_origin = None;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) <= 2 { break; }
                    if let Some((name, value)) = line.split_once(':') {
                        if name.eq_ignore_ascii_case("origin") { request_origin = Some(value.trim().to_string()); }
                    }
                }
                let path = first.split(' ').nth(1).unwrap_or("").to_string();
                let (status, headers, body) = route(&path, request_origin.as_deref(), &own);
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
            "/own.svg" => ok("image/svg+xml", "", &svg("<rect width='20' height='10'/>")),
            "/references.svg" => ok("image/svg+xml", "", &svg(&format!("<image href='{elsewhere}/plain.png' width='20' height='10'/><foreignObject width='20' height='10'><img xmlns='http://www.w3.org/1999/xhtml' src='{elsewhere}/plain.png'/></foreignObject>"))),
            "/away.png" => found(format!("{elsewhere}/plain.png?away")),
            "/away.webm" => found(format!("{elsewhere}/plain.webm?away")),
            "/back.png" => found(format!("{elsewhere}/bounce?to={own}/own.png?back")),
            "/sw.js" => ok("text/javascript", "", SERVICE_WORKER.replace("OTHER", &elsewhere).as_bytes()),
            _ => missing(),
        }
    });
    collect(&format!("{origin}/"))
}

/// Loads `url` and waits for its `done`; returns `out` sorted.
fn collect(url: &str) -> String {
    let mut engine = rabbithole_engine::Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let mut page = engine.load(url, rabbithole_engine::Viewport { width: 640.0, height: 480.0 }).unwrap();
    let end = Instant::now() + Duration::from_secs(20);
    while engine.eval_in_page(&mut page, "done") != "true" {
        assert!(Instant::now() < end, "did not finish: {} {:?}", engine.eval_in_page(&mut page, "out.join(' ')"), page.take_console());
        engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(2));
    }
    engine.eval_in_page(&mut page, "out.sort().join(' ')").trim_matches('\'').to_string()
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
    } catch (e) { out.push(name + ':failed(' + e.message + ')'); }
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
        "plain:no attached:no srcset:no picture:no svg:no redirected:no andBack:no denied:no deniedAfterRedirect:no wildcardWithCredentials:no originWithoutCredentials:no");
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
        "own:read plain:no redirected:no denied:no blob:read");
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
    // Either the request is answered by the worker (then only its readable
    // answers are readable) or it goes to the server, which has no such file.
    assert!(!got.contains("opaque:read"), "{got}");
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
