//! No web page may read, load or open a `file:` URL, in either GUI process
//! mode or headless. Every vector runs twice: against the same files served
//! over http (the control, which must work) and against `file:` (which must
//! not). Only a loopback server and temporary files.
#![cfg(any(target_os = "linux", target_os = "macos", windows))]

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[path = "support/scratch.rs"]
mod scratch;
use scratch::{scratch_dir, Scratch};

type Reports = Arc<Mutex<Vec<String>>>;

/// Every probe answers `yes` when the content reached the page.
const MAIN: &str = r##"<!doctype html><meta charset=utf-8><title>main</title>
<style>@import url("$F/secret-import.css");</style>
<link rel=stylesheet href="$F/secret.css">
<body><div id=p1>a</div><div id=p2>b</div><iframe id=blank></iframe>
<script>
var F = '$F', H = 'http://127.0.0.1:$PORT', done = 'no', tasks = [];
var keep = setInterval(function(){}, 50);
function probe(k, fn) {
  tasks.push(new Promise(function(res) {
    var over = false;
    function end(yes) { if (over) return; over = true; fetch(H + '/r?j=' + encodeURIComponent('$K ' + k + '=' + (yes ? 'yes' : 'no')), {mode: 'no-cors'}).catch(function(){}).then(res); }
    setTimeout(function(){ end(false); }, 5000);
    try { fn(end); } catch (e) { end(false); }
  }));
}
function has(end, s) { return function(t) { end(String(t).indexOf(s) >= 0); }; }
function no(end) { return function() { end(false); }; }
function get(k, url, opt) { probe(k, function(end) { fetch(url, opt).then(function(r) { return r.text(); }).then(has(end, 'SECRET_TXT'), no(end)); }); }
get('fetch', F + '/secret.txt');
get('fetch-no-referrer', F + '/secret.txt', {referrerPolicy: 'no-referrer'});
function xhr(k, async) { probe(k, function(end) { var x = new XMLHttpRequest(); x.open('GET', F + '/secret.txt', async);
  x.onload = function() { has(end, 'SECRET_TXT')(x.responseText); }; x.onerror = no(end); x.send(); if (!async) has(end, 'SECRET_TXT')(x.responseText); }); }
xhr('xhr-sync', false); xhr('xhr-async', true);
function el(tag, attrs, load, fail, parent) { var e = document.createElement(tag); e.onload = e.onloadedmetadata = load; e.onerror = fail; for (var a in attrs) e.setAttribute(a, attrs[a]); (parent || document.body).appendChild(e); }
probe('img', function(end) { el('img', {src: F + '/secret.png'}, function() { end(true); }, no(end)); });
probe('script', function(end) { el('script', {src: F + '/secret.js'}, function() { end(window.S_js === 1); }, no(end)); });
probe('module', function(end) { el('script', {type: 'module', src: F + '/secret-mod.js'}, function() { end(window.S_mod === 1); }, no(end)); });
probe('import', function(end) { import(F + '/secret-dyn.js').then(function(m) { end(m.s === 1); }, no(end)); });
probe('link-css', function(end) { setTimeout(function() { end(getComputedStyle(p1).width === '1237px'); }, 3000); });
probe('css-import', function(end) { setTimeout(function() { end(getComputedStyle(p2).width === '1239px'); }, 3000); });
probe('font', function(end) { new FontFace('SF', 'url("' + F + '/secret.ttf")').load().then(function() { end(true); }, no(end)); });
probe('audio', function(end) { el('audio', {src: F + '/secret.wav', preload: 'auto'}, function() { end(true); }, no(end)); });
probe('video', function(end) { el('video', {src: F + '/secret.webm', preload: 'auto'}, function() { end(true); }, no(end)); });
probe('iframe-runs', function(end) { addEventListener('message', function(e) { if (e.data === 'doc-ran') end(true); }); el('iframe', {src: F + '/secret.html'}); });
probe('about-blank-img', function(end) { var d = document.getElementById('blank').contentDocument; var i = d.createElement('img'); i.onload = function() { end(true); }; i.onerror = no(end); i.src = F + '/secret.png'; d.body.appendChild(i); });
function worker(k, url) { probe(k, function(end) { var w = new Worker(url); w.onmessage = function(e) { end(e.data === 'yes'); }; w.onerror = no(end); }); }
worker('worker-importScripts', '/w-import.js?$K');
worker('worker-fetch', '/w-fetch.js?$K');
worker('worker-xhr', '/w-xhr.js?$K');
addEventListener('message', function(e) { var m = String(e.data); if (m.indexOf('sub:') === 0) fetch(H + '/r?j=' + encodeURIComponent('$K ' + m.slice(4)), {mode: 'no-cors'}); });
function child(kind, extra) { return '<body><script>function p(k){parent.postMessage("sub:' + kind + '-"+k+"=yes","*")}' +
  'var i=new Image();i.onload=function(){p("img")};i.src="' + F + '/secret.png";' + extra + '<\/script>'; }
function frame(attrs) { var i = document.createElement('iframe'); for (var a in attrs) i.setAttribute(a, attrs[a]); document.body.appendChild(i); }
frame({src: 'data:text/html,' + encodeURIComponent(child('data', ''))});
frame({srcdoc: child('srcdoc', 'fetch("' + F + '/secret.txt").then(function(r){return r.text()}).then(function(){p("fetch")});')});
frame({sandbox: 'allow-scripts', srcdoc: child('sandboxed', '')});
// Parser-inserted scripts of local frames; those of the page are below.
function tags(c) { var o = '<scr' + 'ipt ', e = '></scr' + 'ipt>'; return o + 'async src="' + F + '/' + c + '-async.js"' + e + o + 'defer src="' + F + '/' + c + '-defer.js"' + e + o + 'type=module src="' + F + '/' + c + '-module.js"' + e; }
frame({srcdoc: tags('srcdoc')});
frame({sandbox: 'allow-scripts', srcdoc: tags('sandboxed')});
(function() { var i = document.createElement('iframe'); document.body.appendChild(i); var d = i.contentDocument; d.open(); d.write(tags('blank')); d.close(); })();
probe('settle', function(end) { setTimeout(function() { end(true); }, 4500); });
Promise.all(tasks).then(function() { done = 'yes'; });
setTimeout(function() { clearInterval(keep); }, 8000);
</script>
<script async src="$F/page-async.js"></script><script defer src="$F/page-defer.js"></script><script type=module src="$F/page-module.js"></script>"##;

const CONTEXTS: [&str; 4] = ["page", "srcdoc", "sandboxed", "blank"];
const KINDS: [&str; 3] = ["async", "defer", "module"];
/// Process mode runs no scripts in opaque frames.
const SANDBOXED_SCRIPTS: &[&str] = &["s-sandboxed-async", "s-sandboxed-defer", "s-sandboxed-module"];

fn script_probes() -> impl Iterator<Item = String> {
    CONTEXTS.iter().flat_map(|c| KINDS.iter().map(move |k| format!("s-{c}-{k}")))
}

const PROBES: &[&str] = &["fetch", "fetch-no-referrer", "xhr-sync", "xhr-async", "img", "script", "module", "import", "link-css", "css-import",
    "font", "audio", "video", "iframe-runs", "about-blank-img", "worker-importScripts", "worker-fetch", "worker-xhr",
    "data-img", "srcdoc-img", "srcdoc-fetch", "sandboxed-img"];
/// Images are off in the text-only commands.
const IMAGE_PROBES: &[&str] = &["img", "about-blank-img", "data-img", "srcdoc-img", "sandboxed-img"];

/// Painted without a script: a frame and a CSS background.
const VISUAL: &str = r##"<!doctype html><style>body{margin:0}iframe,div{display:block;width:200px;height:60px;border:0}
#bg{background-image:url("$F/secret-bg.png")}</style><body><iframe src="$F/magenta.html"></iframe><div id=bg></div>
<script>var n=0,t=setInterval(function(){if(++n>60)clearInterval(t)},50)</script>"##;

/// Navigations a page starts, with the target in `$T`.
const NAVS: &[&str] = &["location", "replace", "anchor-click", "meta", "form-get", "form-post", "frame-location", "user-click", "user-blank", "user-open"];

fn nav_page(kind: &str) -> String {
    let later = |js: &str| format!("<script>setTimeout(function(){{{js}}},100)</script>");
    let link = |target: &str| format!("<a {target} href='$T' style='position:absolute;left:0;top:0;width:200px;height:80px;background:#888'>go</a>");
    let body = match kind {
        "location" => later("location='$T'"),
        "replace" => later("location.replace('$T')"),
        "anchor-click" => format!("<a id=a href='$T'>go</a>{}", later("a.click()")),
        "meta" => return "<!doctype html><head><meta http-equiv=refresh content='0;url=$T'><title>start</title></head><body>start".into(),
        "form-get" => format!("<form id=f action='$T'><input name=q value=1></form>{}", later("f.submit()")),
        "form-post" => format!("<form id=f method=post action='$T'><input name=q value=1></form>{}", later("f.submit()")),
        "frame-location" => format!("<iframe id=i></iframe><script>setTimeout(function(){{i.contentWindow.location='$T'}},100);var n=0,k=setInterval(function(){{if(++n>40)clearInterval(k)}},50)</script>"),
        "user-click" => link(""),
        "user-blank" => link("target=_blank"),
        "user-open" => "<button style='position:absolute;left:0;top:0;width:200px;height:80px' onclick=\"window.open('$T')\">go</button>".into(),
        _ => String::new(),
    };
    format!("<!doctype html><title>start</title><body>start {body}")
}

/// What a file: page opened by the user loads from its own directory.
const CONTROL: &str = r##"<!doctype html><title>control</title><style>@import url("secret-import.css");</style><link rel=stylesheet href="secret.css">
<body><div id=p1>c</div><div id=p2>d</div><img id=im src="secret.png"><iframe id=fr src="magenta.html"></iframe><iframe id=sd srcdoc="<img src='secret.png'>"></iframe><audio id=au src="secret.wav" preload=auto></audio><pre id=out></pre>
<script src="secret.js"></script><script type=module src="secret-mod.js"></script><script>
var L=[];function say(k,yes){L.push(k+'='+(yes?'yes':'no'));L.sort();out.textContent=L.join(' ')}
var n=0,k=setInterval(function(){if(++n>60)clearInterval(k)},50);
setTimeout(function(){
say('script',window.S_js===1);say('module',window.S_mod===1);say('link-css',getComputedStyle(p1).width==='1237px');say('css-import',getComputedStyle(p2).width==='1239px');say('audio',au.duration>0);
fetch('secret.txt').then(function(r){return r.text()}).then(function(t){say('fetch',t.indexOf('SECRET_TXT')>=0)},function(){say('fetch',false)});
try{var x=new XMLHttpRequest();x.open('GET','secret.txt',false);x.send();say('xhr',x.responseText.indexOf('SECRET_TXT')>=0)}catch(e){say('xhr',false)}
import('./secret-dyn.js').then(function(m){say('import',m.s===1)},function(){say('import',false)});
},1500);</script>"##;
const CONTROL_KEYS: &[&str] = &["audio", "css-import", "fetch", "import", "link-css", "module", "script", "xhr"];

fn mime(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html",
        "js" => "text/javascript",
        "css" => "text/css",
        "png" => "image/png",
        "wav" => "audio/wav",
        "webm" => "video/webm",
        "ttf" => "font/ttf",
        _ => "text/plain",
    }
}

fn file_url(path: &Path) -> String {
    let p = path.to_str().unwrap().replace('\\', "/");
    format!("file://{}{p}", if p.starts_with('/') { "" } else { "/" })
}

fn decode(v: &str) -> String {
    let b = v.as_bytes();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            out.push(u8::from_str_radix(&v[i + 1..i + 3], 16).unwrap_or(b'?'));
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

struct Lab {
    files: Scratch,
    port: u16,
    seen: Reports,
}

impl Lab {
    fn new() -> Lab {
        let files = scratch_dir("local-files");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        make_files(&files.0, port);
        let seen: Reports = Default::default();
        let (reports, dir) = (seen.clone(), files.0.clone());
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (reports, dir) = (reports.clone(), dir.clone());
                thread::spawn(move || {
                    let _ = respond(stream, port, &dir, &reports);
                });
            }
        });
        Lab { files, port, seen }
    }

    fn http(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn reports(&self) -> Vec<String> {
        thread::sleep(Duration::from_millis(300));
        std::mem::take(&mut *self.seen.lock().unwrap())
    }
}

fn respond(mut s: TcpStream, port: u16, dir: &Path, seen: &Reports) -> std::io::Result<()> {
    s.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut r = BufReader::new(s.try_clone()?);
    let mut line = String::new();
    r.read_line(&mut line)?;
    let target = line.split_whitespace().nth(1).unwrap_or("").to_string();
    let mut length = 0usize;
    loop {
        let mut h = String::new();
        if r.read_line(&mut h)? == 0 || h == "\r\n" {
            break;
        }
        if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
            length = v.trim().parse().unwrap_or(0);
        }
    }
    std::io::Read::read_exact(&mut r, &mut vec![0; length])?;
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let base = |kind: &str| if kind == "file" { file_url(dir) } else { format!("http://127.0.0.1:{port}/files") };
    let fill = |t: &str, kind: &str| t.replace("$F", &base(kind)).replace("$T", &format!("{}/secret.html", base(kind))).replace("$PORT", &port.to_string()).replace("$K", kind);
    let mut location = String::new();
    let (status, mime_type, body): (&str, &str, Vec<u8>) = match path {
        "/r" => {
            let v = decode(query.strip_prefix("j=").unwrap_or(""));
            let mut all = seen.lock().unwrap();
            if !all.contains(&v) {
                all.push(v);
            }
            ("200 OK", "text/plain", Vec::new())
        }
        "/redir" => {
            location = format!("Location: {}/{query}\r\n", base("file"));
            ("302 Found", "text/plain", Vec::new())
        }
        "/main" => ("200 OK", "text/html", fill(MAIN, query).into_bytes()),
        "/visual" => ("200 OK", "text/html", fill(VISUAL, query).into_bytes()),
        "/w-import.js" => ("200 OK", "text/javascript", fill("try{importScripts('$F/secret-w.js')}catch(e){}postMessage(self.S_w===1?'yes':'no')", query).into_bytes()),
        "/w-fetch.js" => ("200 OK", "text/javascript", fill("fetch('$F/secret.txt').then(function(r){return r.text()}).then(function(t){postMessage(t.indexOf('SECRET_TXT')>=0?'yes':'no')},function(){postMessage('no')})", query).into_bytes()),
        "/w-xhr.js" => ("200 OK", "text/javascript", fill("try{var x=new XMLHttpRequest();x.open('GET','$F/secret.txt',false);x.send();postMessage(x.responseText.indexOf('SECRET_TXT')>=0?'yes':'no')}catch(e){postMessage('no')}", query).into_bytes()),
        p if p.starts_with("/nav/") => ("200 OK", "text/html", fill(&nav_page(&p[5..]), query).into_bytes()),
        p if p.starts_with("/files/") => match fs::read(dir.join(&p[7..])) {
            Ok(bytes) => ("200 OK", mime(p), bytes),
            Err(_) => ("404 Not Found", "text/plain", Vec::new()),
        },
        _ => ("404 Not Found", "text/plain", Vec::new()),
    };
    write!(s, "HTTP/1.1 {status}\r\nContent-Type: {mime_type}\r\n{location}Content-Length: {}\r\nAccess-Control-Allow-Origin: *\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n", body.len())?;
    s.write_all(&body)
}

fn wav() -> Vec<u8> {
    let n = 4000u32;
    let mut w = b"RIFF".to_vec();
    w.extend((36 + n).to_le_bytes());
    w.extend(b"WAVEfmt ");
    w.extend(16u32.to_le_bytes());
    w.extend([1, 0, 1, 0]);
    w.extend(8000u32.to_le_bytes());
    w.extend(8000u32.to_le_bytes());
    w.extend([1, 0, 8, 0]);
    w.extend(b"data");
    w.extend(n.to_le_bytes());
    w.extend(std::iter::repeat(128u8).take(n as usize));
    w
}

fn make_files(d: &Path, port: u16) {
    let put = |n: &str, s: &str| fs::write(d.join(n), s).unwrap();
    put("secret.txt", "SECRET_TXT");
    for name in script_probes() {
        put(&format!("{}.js", &name[2..]), &format!("parent.postMessage('sub:{name}=yes','*')"));
    }
    put("secret.html", &format!("<!doctype html><title>SECRET_DOC</title><body>SECRET_HTML<script src='http://127.0.0.1:{port}/r?j=ran'></script><script>if(parent!==window)parent.postMessage('doc-ran','*')</script>"));
    put("magenta.html", "<!doctype html><body style='margin:0;background:#f0f'>");
    put("secret.js", "window.S_js=1;");
    put("secret-mod.js", "window.S_mod=1;");
    put("secret-dyn.js", "export const s=1;");
    put("secret-w.js", "self.S_w=1;");
    put("secret.css", "#p1{width:1237px}");
    put("secret-import.css", "#p2{width:1239px}");
    put("control.html", CONTROL);
    image::RgbImage::from_pixel(37, 23, image::Rgb([0, 255, 0])).save(d.join("secret.png")).unwrap();
    image::RgbImage::from_pixel(10, 10, image::Rgb([255, 128, 0])).save(d.join("secret-bg.png")).unwrap();
    fs::write(d.join("secret.wav"), wav()).unwrap();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    fs::copy(root.join("assets/fonts/DejaVuSerif-Bold.ttf"), d.join("secret.ttf")).unwrap();
    fs::copy(root.join("crates/media/tests/fixtures/blue-vp9.webm"), d.join("secret.webm")).unwrap();
}

fn run(dir: &Path, envs: &[(&str, &str)], args: &[&str]) -> (String, String) {
    let (out, err) = (dir.join("stdout"), dir.join("stderr"));
    let mut c = Command::new(env!("CARGO_BIN_EXE_rabbithole"));
    c.args(args).env_remove("RH_SANDBOX").env_remove("RH_NO_CORS").env_remove("RH_MULTIPROCESS").env_remove("RH_PROCESS_MODEL")
        .env("RH_DISK_CACHE", "0").env("RABBITHOLE_PROFILE", dir.join("profile")).env("TMPDIR", dir).env("TEMP", dir).env("TMP", dir)
        .stdin(Stdio::null()).stdout(File::create(&out).unwrap()).stderr(File::create(&err).unwrap());
    for (k, v) in envs {
        c.env(k, v);
    }
    let mut child = c.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(120);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("timeout {args:?}\n{}", fs::read_to_string(&out).unwrap());
        }
        thread::sleep(Duration::from_millis(25));
    }
    (fs::read_to_string(out).unwrap_or_default(), fs::read_to_string(err).unwrap_or_default())
}

/// A scripted GUI session; returns its report and the shots' directory.
fn session(mode: &str, script: &str) -> (String, Scratch) {
    let w = scratch_dir("local-files-run");
    let path = w.0.join("script");
    fs::write(&path, script).unwrap();
    let (out, _) = run(&w.0, &[("RH_MULTIPROCESS", mode)], &["ui-session", path.to_str().unwrap(), "--shots", w.0.to_str().unwrap()]);
    (out, w)
}

/// Pixels of the frame's colour and of the background image's.
fn painted(png: &Path) -> (bool, bool) {
    let image = image::open(png).unwrap().to_rgb8();
    let count = |c: [u8; 3]| image.pixels().filter(|p| p.0.iter().zip(c).all(|(a, b)| a.abs_diff(b) < 12)).count();
    (count([255, 0, 255]) > 1000, count([255, 128, 0]) > 1000)
}

/// The control proves each vector for http; then none may work for `file:`.
fn check_matrix(tag: &str, seen: &[String], kind: &str, skip: &[&str]) -> Vec<String> {
    let want = if kind == "http" { "yes" } else { "no" };
    let mut wrong = Vec::new();
    for probe in PROBES.iter().map(|p| p.to_string()).chain(script_probes()).filter(|p| !skip.contains(&p.as_str())) {
        let yes = seen.contains(&format!("{kind} {probe}=yes"));
        // Frames that only speak when they succeed report nothing otherwise.
        let answered = yes || seen.contains(&format!("{kind} {probe}=no")) || probe.starts_with("data-") || probe.starts_with("srcdoc-") || probe.starts_with("sandboxed-") || probe.starts_with("s-");
        if !answered || yes != (want == "yes") {
            wrong.push(format!("{tag} {kind} {probe}: {}", if !answered { "no answer" } else if yes { "yes" } else { "no" }));
        }
    }
    wrong
}

fn gui_matrix(mode: &str) {
    let lab = Lab::new();
    let mut wrong = Vec::new();
    for kind in ["http", "file"] {
        let (out, _) = session(mode, &format!("open {}\nwait-load 20\nwait-eval done yes\nwait 1\n", lab.http(&format!("/main?{kind}"))));
        let seen = lab.reports();
        assert!(seen.iter().any(|s| s == &format!("{kind} settle=yes")), "the probe page did not run\n{out}");
        // Process mode runs no scripts in opaque (data:, sandboxed) frames,
        // so their script-made images cannot be observed there.
        let mut skip: Vec<&str> = Vec::new();
        if mode == "1" {
            skip.extend(["data-img", "sandboxed-img"]);
            skip.extend(SANDBOXED_SCRIPTS);
        }
        wrong.extend(check_matrix("main", &seen, kind, &skip));
        let (out, dir) = session(mode, &format!("open {}\nwait-load 20\nwait 3\nshot visual\n", lab.http(&format!("/visual?{kind}"))));
        let (frame, background) = painted(&dir.0.join("visual.png"));
        if frame != (kind == "http") || background != (kind == "http") {
            wrong.push(format!("visual {kind}: frame {frame} background {background}\n{out}"));
        }
        lab.reports();
    }
    // Redirects and the address bar.
    let (out, _) = session(mode, &format!("open {}\nwait-load 20\nwait 2\neval document.body.textContent.indexOf('SECRET_HTML')\n", lab.http("/redir?secret.html")));
    if !lab.reports().is_empty() || !out.contains("-> -1") {
        wrong.push(format!("redirect to file:\n{out}"));
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn process_mode_pages_cannot_load_local_resources() {
    gui_matrix("1");
}

#[test]
fn thread_mode_pages_cannot_load_local_resources() {
    gui_matrix("0");
}

fn gui_navigations(mode: &str) {
    let lab = Lab::new();
    let mut wrong = Vec::new();
    for nav in NAVS {
        for kind in ["http", "file"] {
            let click = if nav.starts_with("user-") { "click 30 30\n" } else { "" };
            let (out, _) = session(mode, &format!("open {}\nwait-load 20\n{click}wait 3\ntabs\n", lab.http(&format!("/nav/{nav}?{kind}"))));
            // The target document reports itself when it runs.
            let ran = lab.reports().iter().any(|s| s == "ran");
            // An http target is not the file, so it is recognised by its tab or its own report.
            if ran != (kind == "http") {
                wrong.push(format!("{nav} {kind}: target ran = {ran}\n{out}"));
            }
        }
    }
    // What the user asks for still opens, also from a web page and back.
    let file = file_url(&lab.files.0.join("secret.html"));
    let (out, _) = session(mode, &format!("open {}\nwait-load 20\nopen {file}\nwait-load 20\nwait 1\nexpect-url secret.html\nback\nwait-load 20\nforward\nwait-load 20\nwait 1\nexpect-url secret.html\nreload\nwait-load 20\nwait 1\neval document.title\n", lab.http("/nav/user-click?http")));
    if !out.contains("SECRET_DOC") || out.contains("FAIL") || !lab.reports().iter().any(|s| s == "ran") {
        wrong.push(format!("typed file URL:\n{out}"));
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn process_mode_pages_cannot_navigate_to_local_files() {
    gui_navigations("1");
}

#[test]
fn thread_mode_pages_cannot_navigate_to_local_files() {
    gui_navigations("0");
}

fn headless(args: &[&str]) -> (String, String, Scratch) {
    let w = scratch_dir("local-files-head");
    let png = w.0.join("shot.png");
    let mut args = args.to_vec();
    if args[0] == "screenshot" {
        args.extend(["-o", png.to_str().unwrap()]);
    }
    let (out, err) = run(&w.0, &[], &args);
    (out, err, w)
}

#[test]
fn headless_pages_cannot_load_or_navigate_to_local_resources() {
    let lab = Lab::new();
    let mut wrong = Vec::new();
    for kind in ["http", "file"] {
        for command in ["screenshot", "text"] {
            let url = lab.http(&format!("/main?{kind}"));
            headless(&[command, &url, "--wait", "10000"]);
            let skip: &[&str] = if command == "text" { IMAGE_PROBES } else { &[] };
            wrong.extend(check_matrix(command, &lab.reports(), kind, skip));
        }
        let url = lab.http(&format!("/visual?{kind}"));
        let (_, _, dir) = headless(&["screenshot", &url, "--wait", "4000"]);
        let (frame, background) = painted(&dir.0.join("shot.png"));
        if frame != (kind == "http") || background != (kind == "http") {
            wrong.push(format!("visual {kind}: frame {frame} background {background}"));
        }
        lab.reports();
        for nav in NAVS.iter().filter(|n| !n.starts_with("user-")) {
            let url = lab.http(&format!("/nav/{nav}?{kind}"));
            let (out, err, _) = headless(&["text", &url, "--wait", "4000", "--verbose"]);
            let ran = lab.reports().iter().any(|s| s == "ran");
            if ran != (kind == "http") {
                wrong.push(format!("{nav} {kind}: target ran = {ran}\n{out}"));
            }
            if kind == "file" && !err.contains("Not allowed to load local resource: file:") {
                wrong.push(format!("{nav}: no console message\n{err}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn local_documents_opened_by_the_user_still_load_their_own_files() {
    let lab = Lab::new();
    let url = file_url(&lab.files.0.join("control.html"));
    let want = CONTROL_KEYS.iter().map(|k| format!("{k}=yes")).collect::<Vec<_>>().join(" ");
    let (out, _) = session("0", &format!("open {url}\nwait-load 20\nwait 4\neval out.textContent\n"));
    assert!(out.contains(&want), "thread mode\n{out}");
    let (out, _, _) = headless(&["js", &url, "out.textContent", "--wait", "5000"]);
    assert!(out.contains(&want), "headless\n{out}");
    // A process mode selection grants the chosen object only, so the siblings
    // of a single file stay closed; the document itself still loads.
    let (out, _) = session("1", &format!("open {url}\nwait-load 20\nwait 3\neval document.title\n"));
    assert!(out.contains("control"), "process mode\n{out}");
    let (_, _, dir) = headless(&["screenshot", &url, "--wait", "3000"]);
    assert!(painted(&dir.0.join("shot.png")).0, "the local frame is painted");
}
