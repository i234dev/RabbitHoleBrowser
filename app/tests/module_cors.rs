//! Cross-origin module and `crossorigin` scripts through the real UI, with one
//! process and with renderer processes. Loopback only.
#![cfg(any(target_os = "linux", target_os = "macos", windows))]

use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

#[path = "support/scratch.rs"]
mod scratch;
use scratch::scratch_dir;

/// What the page finds out, one `case=outcome` per line of `$B`, the other
/// origin.
const PAGE: &str = r#"<!doctype html><body><script>
window.got = {}; window.ran = [];
const note = (key, value) => got[key] = value;
for (const [name, path, attr, read] of [['js', 'm.js', '', m => m.v], ['json', 'd.json', 'json', m => m.default.v],
    ['css', 's.css', 'css', m => m.default.cssRules[0].selectorText.slice(1)], ['text', 't.txt', 'text', m => m.default]])
  for (const q of ['none', 'star'])
    import(`$B/${path}?${q}`, attr ? { with: { type: attr } } : undefined).then(m => note(name + q, read(m)), () => note(name + q, 'refused'));
for (const q of ['none', 'star']) {
  const worker = new Worker(URL.createObjectURL(new Blob([`import { v } from '$B/m.js?${q}&worker'; postMessage(v)`], { type: 'text/javascript' })), { type: 'module' });
  worker.onmessage = () => note('worker' + q, 'read'); worker.onerror = () => note('worker' + q, 'refused');
  for (const [name, type, cross] of [['module', 'module', null], ['cors', '', ''], ['plain', '', null]]) {
    const s = document.createElement('script');
    if (type) s.type = type; if (cross !== null) s.crossOrigin = cross;
    s.src = `$B/r.js?${q}&${name}`; s.onload = () => note(name + q, 'read'); s.onerror = () => note(name + q, 'refused');
    document.body.append(s);
  }
}
// A script without CORS that went through another origin and came back: the
// browser says its errors are muted.
onerror = message => note('muted', message === 'Script error.' ? 'yes' : 'no');
const bounced = document.createElement('script');
bounced.src = '/leave';
document.body.append(bounced);
// A data: worker is an opaque origin: the page's own is another to it.
const code = `import('$B/m.js?star&data').then(() => postMessage(['dataimport', 'read']), () => postMessage(['dataimport', 'refused']));
  const events = new EventSource('${location.origin}/events');
  events.onopen = () => postMessage(['datasocket', 'read']); events.onerror = () => { events.close(); postMessage(['datasocket', 'refused']); };`;
new Worker('data:text/javascript,' + encodeURIComponent(code), { type: 'module' }).onmessage = e => note(...e.data);
// A srcdoc frame asks as this page does.
onmessage = e => note(...e.data);
for (const q of ['none', 'star']) {
  const frame = document.createElement('iframe');
  frame.srcdoc = `<script type=module src="$B/f.js?${q}" onerror="parent.postMessage(['frame${q}', 'refused'], '*')"><\/script>`;
  document.body.append(frame);
}
window.report = () => Object.keys(got).sort().map(k => k + '=' + got[k]).join(',');
</script>"#;

fn serve() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            thread::spawn(move || {
                let mut head = Vec::new();
                let mut chunk = [0u8; 4096];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => head.extend_from_slice(&chunk[..n]),
                    }
                }
                let head = String::from_utf8_lossy(&head);
                let target = head.split(' ').nth(1).unwrap_or("");
                let (path, query) = target.split_once('?').unwrap_or((target, ""));
                let (kind, body) = match path {
                    "/m.js" => ("text/javascript", "export const v = 'read';".to_string()),
                    "/d.json" => ("application/json", "{\"v\":\"read\"}".to_string()),
                    "/s.css" => ("text/css", ".read{color:red}".to_string()),
                    "/t.txt" => ("text/plain", "read".to_string()),
                    "/r.js" => ("text/javascript", "ran.push(1);".to_string()),
                    "/f.js" => ("text/javascript", format!("parent.postMessage(['frame{}', 'read'], '*');", query)),
                    "/boom.js" => ("text/javascript", "throw new TypeError('secret');".to_string()),
                    "/events" => ("text/event-stream", "data: 1\n\n".to_string()),
                    _ => ("text/html", PAGE.replace("$B", &format!("http://localhost:{port}"))),
                };
                if let Some(to) = match path {
                    "/leave" => Some(format!("http://localhost:{port}/back")),
                    "/back" => Some(format!("http://127.0.0.1:{port}/boom.js")),
                    _ => None,
                } {
                    let _ = write!(stream, "HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    return;
                }
                let allow = if query.starts_with("star") { "Access-Control-Allow-Origin: *\r\n" } else { "" };
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n{allow}Connection: close\r\n\r\n{body}", body.len());
            });
        }
    });
    port
}

fn cross_origin_scripts(multiprocess: &str) {
    let port = serve();
    let dir = scratch_dir("module-cors");
    let (file, out) = (dir.0.join("script"), dir.0.join("out"));
    let mut expected = Vec::new();
    for name in ["js", "json", "css", "text", "worker", "module", "cors"] {
        expected.push(format!("{name}none=refused"));
        expected.push(format!("{name}star=read"));
    }
    expected.extend(["plainnone=read", "plainstar=read", "dataimport=read", "datasocket=refused", "framenone=refused", "framestar=read", "muted=yes"].map(String::from));
    expected.sort_by(|a, b| a.split('=').next().cmp(&b.split('=').next()));
    fs::write(&file, format!("open http://127.0.0.1:{port}/app\nwait-load 20\n\
wait-eval Object.keys(got).length<{n} false\nexpect-eval report() {want}\n", n = expected.len(), want = expected.join(","))).unwrap();
    let log = File::create(&out).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_rabbithole"))
        .arg("ui-session").arg(&file)
        .env("RH_MULTIPROCESS", multiprocess)
        .env("RH_DISK_CACHE", "0")
        .env("RH_AUDIO", "null")
        .env("RABBITHOLE_PROFILE", dir.0.join("profile"))
        .env("TMPDIR", &dir.0).env("TEMP", &dir.0).env("TMP", &dir.0)
        .stdin(Stdio::null()).stdout(log.try_clone().unwrap()).stderr(log)
        .spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(150);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() { break status; }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("session timeout\n{}", fs::read_to_string(&out).unwrap());
        }
        thread::sleep(Duration::from_millis(25));
    };
    assert!(status.success(), "{status}\n{}", fs::read_to_string(&out).unwrap());
}

#[test]
fn single_process_cross_origin_scripts_need_cors() {
    cross_origin_scripts("0");
}

#[test]
fn renderer_process_cross_origin_scripts_need_cors() {
    cross_origin_scripts("1");
}
