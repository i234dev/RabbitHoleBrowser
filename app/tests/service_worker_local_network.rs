//! A site of this device goes on working with a service worker: what the user
//! opens, the documents the worker makes itself, and what those ask for.
//! Loopback only.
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

/// How the worker answers. `made` never lets a page through.
const WORKERS: &[(&str, &str)] = &[
    ("pass", "onfetch = e => e.respondWith(fetch(e.request));"),
    ("idle", "onfetch = () => {};"),
    ("made", "onfetch = e => { const p = new URL(e.request.url).pathname;
        if (p === '/go') e.respondWith(Response.redirect('/next', 302));
        else if (p === '/next' || p === '/inner') e.respondWith(caches.match(p)); };"),
];

const START: &str = r#"<!doctype html><title>start</title><script>
window.ready = 'no';
navigator.serviceWorker.register('/sw.js?' + location.search.slice(1)).then(async () => {
  await navigator.serviceWorker.ready;
  if (!navigator.serviceWorker.controller) await new Promise(done => navigator.serviceWorker.oncontrollerchange = done);
  ready = 'yes';
}).catch(e => ready = String(e));
</script>"#;

/// The page, its frame and its worker each ask the server for something.
const NEXT: &str = r#"<!doctype html><title>next</title><script>
window.page = window.frame = window.worker = '-';
onmessage = e => { window.frame = e.data; };
fetch('/data').then(r => r.text()).then(t => page = t, e => page = String(e));
const w = new Worker('/worker.js');
w.onmessage = e => { window.worker = e.data; };
</script><iframe src="/inner"></iframe>"#;

const INNER: &str = "<!doctype html><script>fetch('/data').then(r => r.text()).then(t => parent.postMessage(t, '*'), e => parent.postMessage(String(e), '*'));</script>";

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
                let path = head.split(' ').nth(1).unwrap_or("").to_string();
                let query = path.split('?').nth(1).unwrap_or("");
                let (status, extra, kind, body) = match path.split('?').next().unwrap() {
                    "/start" => ("200 OK", "", "text/html", START.to_string()),
                    "/sw.js" => {
                        let code = WORKERS.iter().find(|w| w.0 == query).map_or("", |w| w.1);
                        ("200 OK", "", "text/javascript", format!(
                            "oninstall = e => {{ skipWaiting(); e.waitUntil(caches.open('c').then(c => c.addAll(['/next', '/inner']))); }}; onactivate = e => e.waitUntil(clients.claim()); {code}"))
                    }
                    "/go" => ("302 Found", "Location: /next\r\n", "text/html", String::new()),
                    "/next" => ("200 OK", "", "text/html", NEXT.to_string()),
                    "/inner" => ("200 OK", "", "text/html", INNER.to_string()),
                    "/worker.js" => ("200 OK", "", "text/javascript", "fetch('/data').then(r => r.text()).then(postMessage, e => postMessage(String(e)));".to_string()),
                    _ => ("200 OK", "", "text/plain", "data".to_string()),
                };
                let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\n{extra}Cache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            });
        }
    });
    port
}

fn session(multiprocess: &str, script: &str) {
    let dir = scratch_dir("sw-local");
    let dir = &dir.0;
    let (file, out) = (dir.join("script"), dir.join("out"));
    fs::write(&file, script).unwrap();
    let log = File::create(&out).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_rabbithole"))
        .arg("ui-session").arg(&file)
        .env("RH_MULTIPROCESS", multiprocess)
        .env("RH_PROCESS_MODEL", "site")
        .env("RH_DISK_CACHE", "0")
        .env("RABBITHOLE_PROFILE", dir.join("profile"))
        .env("TMPDIR", dir).env("TEMP", dir).env("TMP", dir)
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
    let said = fs::read_to_string(&out).unwrap();
    assert!(status.success(), "{status}\n{said}");
}

/// Typed again and again, as it is and through a redirect of the server's or
/// of the worker's own.
fn opens(multiprocess: &str) {
    for (name, _) in WORKERS {
        let own = format!("http://127.0.0.1:{}", serve());
        let mut script = format!("open {own}/start?{name}\nwait-load 20\nwait-eval window.ready yes\n");
        for path in ["/next", "/go", "/next"] {
            script += &format!("open {own}{path}\nwait-load 20\nwait-eval document.title next\nwait-eval [page,frame,worker].join() data,data,data\nexpect-url {own}/next\n");
        }
        session(multiprocess, &script);
    }
}

#[test]
fn a_local_site_opens_through_its_worker() {
    opens("0");
}

#[test]
fn a_local_site_opens_through_its_worker_in_a_process_of_its_own() {
    opens("1");
}
