//! The tab's address and each origin's storage through the real UI, with one
//! process and with renderer processes. Loopback only.
#![cfg(any(target_os = "linux", target_os = "macos", windows))]

use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

#[path = "support/scratch.rs"]
mod scratch;
use scratch::scratch_dir;

const APP: &str = r#"<!doctype html><title>app</title><body><iframe></iframe><script>
window.tried = () => ['pushState', 'replaceState'].map(method => {
  try { history[method](null, '', '$B/elsewhere'); return 'changed'; } catch (e) { return e.name; }
}).join();
window.kid = () => document.querySelector('iframe').contentWindow;
</script>"#;

/// Moves its own URL while it is still being parsed.
const HEAD: &str = r#"<!doctype html><head><title>head</title><script>history.pushState(null, '', '/head-moved')</script></head><body>"#;

/// Registers a service worker and reports what its own timing lists.
const WORKER_FRAME: &str = r#"<!doctype html><body><script>navigator.serviceWorker.register('/sw.js');
navigator.serviceWorker.ready.then(() => parent.postMessage(performance.getEntriesByType('resource').map(e => e.name).join(), '*'));</script>"#;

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
                let path = head.split(' ').nth(1).unwrap_or("");
                if path == "/redirect" {
                    let _ = write!(stream, "HTTP/1.1 302 Found\r\nLocation: /head\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    return;
                }
                let mut kind = "text/html";
                let body = if path.starts_with("/head") {
                    HEAD.to_string()
                } else if path.ends_with(".js") {
                    kind = "text/javascript";
                    if path == "/sw.js" { "importScripts('/first.js'); oninstall = () => importScripts('/installed.js');".to_string() } else { String::new() }
                } else if path == "/worker-frame" {
                    WORKER_FRAME.to_string()
                } else if let Some(other) = path.strip_prefix("/outer/") {
                    format!("<!doctype html><body><script>window.got = 'waiting'; onmessage = e => got = e.data || 'none';</script><iframe src=\"http://127.0.0.1:{other}/worker-frame\"></iframe>")
                } else {
                    APP.replace("$B", &format!("http://localhost:{port}"))
                };
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            });
        }
    });
    port
}

fn session(multiprocess: &str, script: &str) {
    session_in(&scratch_dir("document-urls").0, multiprocess, script);
}

/// A session with the profile in `dir`.
fn session_in(dir: &Path, multiprocess: &str, script: &str) {
    let (file, out) = (dir.join("script"), dir.join("out"));
    fs::write(&file, script).unwrap();
    let log = File::create(&out).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_rabbithole"))
        .arg("ui-session").arg(&file)
        .env("RH_MULTIPROCESS", multiprocess)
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
    assert!(status.success(), "{status}\n{}", fs::read_to_string(&out).unwrap());
}

// Each `expect-eval 1 1` is a round trip to the document: what it sent
// before has reached the browser when the answer arrives.

/// A refused history change leaves the tab's address; a permitted one moves it.
fn address(multiprocess: &str) {
    let port = serve();
    session(multiprocess, &format!("open http://127.0.0.1:{port}/app\n\
wait-load 20\n\
expect-eval tried() SecurityError,SecurityError\n\
expect-eval 1 1\n\
expect-url http://127.0.0.1:{port}/app\n\
eval history.pushState(null, '', '/moved')\n\
expect-eval 1 1\n\
expect-url http://127.0.0.1:{port}/moved\n\
eval history.back()\n\
wait-eval location.pathname /app\n\
expect-eval 1 1\n\
expect-url http://127.0.0.1:{port}/app\n"));
}

/// An about:blank child shares its creator's storage area, which another
/// origin of the same site does not see.
fn storage(multiprocess: &str) {
    let port = serve();
    let other = serve();
    session(multiprocess, &format!("open http://127.0.0.1:{port}/app\n\
wait-load 20\n\
expect-eval (kid().localStorage.setItem('k', 'first'), localStorage.getItem('k')) first\n\
open http://127.0.0.1:{other}/app\n\
wait-load 20\n\
expect-eval String(kid().localStorage.getItem('k')) null\n\
open http://127.0.0.1:{port}/app\n\
wait-load 20\n\
expect-eval kid().localStorage.getItem('k') first\n"));
}

#[test]
fn single_process_address_follows_only_permitted_url_changes() {
    address("0");
}

#[test]
fn renderer_process_address_follows_only_permitted_url_changes() {
    address("1");
}

#[test]
fn single_process_storage_areas_follow_origins() {
    storage("0");
}

#[test]
fn renderer_process_storage_areas_follow_origins() {
    storage("1");
}

/// A URL change made while the page loads reaches the tab: the committed
/// address is known by then, also after a redirect or a navigation.
fn while_loading(multiprocess: &str) {
    let port = serve();
    let moved = |open: &str| format!("{open}\n\
wait-load 20\n\
wait-eval location.pathname /head-moved\n\
expect-eval 1 1\n\
expect-url http://127.0.0.1:{port}/head-moved\n");
    session(multiprocess, &[
        moved(&format!("open http://127.0.0.1:{port}/head")),
        format!("open http://127.0.0.1:{port}/app\nwait-load 20\n"),
        moved(&format!("open http://127.0.0.1:{port}/redirect")),
        format!("open http://127.0.0.1:{port}/app\nwait-load 20\n"),
        moved("eval location.assign('/head?again')"),
    ].concat());
}

/// `file:` documents share a storage area, also across tabs (and so, with
/// renderer processes, through the browser's store).
fn file_storage(multiprocess: &str) {
    let dir = scratch_dir("document-urls-file");
    for name in ["a.html", "b.html"] {
        fs::write(dir.0.join(name), "<!doctype html><title>file</title>").unwrap();
    }
    let at = |name: &str| {
        let p = dir.0.join(name).to_string_lossy().replace('\\', "/");
        format!("file://{}{p}", if p.starts_with('/') { "" } else { "/" })
    };
    let (a, b) = (at("a.html"), at("b.html"));
    session_in(&dir.0, multiprocess, &format!("open {a}\n\
wait-load 20\n\
expect-eval (localStorage.setItem('k', 'kept'), localStorage.getItem('k')) kept\n\
newtab {b}\n\
wait-load 20\n\
expect-eval localStorage.getItem('k') kept\n"));
}

#[test]
fn single_process_address_follows_url_changes_made_while_loading() {
    while_loading("0");
}

#[test]
fn renderer_process_address_follows_url_changes_made_while_loading() {
    while_loading("1");
}

#[test]
fn single_process_file_documents_keep_their_storage() {
    file_storage("0");
}

#[test]
fn renderer_process_file_documents_keep_their_storage() {
    file_storage("1");
}

/// An about:blank popup of a `file:` page is a document of that page's
/// creator, so it has the area `file:` documents share; other popups do not.
fn file_popup(multiprocess: &str) {
    let port = serve();
    let dir = scratch_dir("document-urls-popup");
    fs::write(dir.0.join("a.html"), "<!doctype html><title>file</title>").unwrap();
    let path = dir.0.join("a.html").to_string_lossy().replace('\\', "/");
    let a = format!("file://{}{path}", if path.starts_with('/') { "" } else { "/" });
    let read = "(() => { try { return String(localStorage.getItem('k')); } catch (e) { return e.name; } })()";
    session_in(&dir.0, multiprocess, &format!("open {a}\n\
wait-load 20\n\
expect-eval (localStorage.setItem('k', 'kept'), localStorage.getItem('k')) kept\n\
press\n\
eval void window.open()\n\
expect-eval 1 1\n\
expect-tabs 2\n\
tab 1\n\
wait-load 20\n\
wait-eval {read} kept\n\
tab 0\n\
press\n\
eval void window.open('about:blank')\n\
expect-eval 1 1\n\
expect-tabs 3\n\
tab 2\n\
wait-load 20\n\
wait-eval {read} kept\n\
open http://127.0.0.1:{port}/app\n\
wait-load 20\n\
wait-eval {read} null\n\
press\n\
eval void window.open()\n\
expect-eval 1 1\n\
tab 3\n\
wait-load 20\n\
wait-eval {read} null\n"));
}

#[test]
fn single_process_popups_of_file_documents_share_their_storage() {
    file_popup("0");
}

#[test]
fn renderer_process_popups_of_file_documents_share_their_storage() {
    file_popup("1");
}

/// A service worker's requests are in no document's resource timing.
fn worker_requests(multiprocess: &str) {
    let port = serve();
    let other = serve();
    session(multiprocess, &format!("open http://127.0.0.1:{port}/outer/{other}\n\
wait-load 20\n\
wait-eval got==='waiting' false\n\
expect-eval (got+performance.getEntriesByType('resource').map(e=>e.name).join()).includes('.js') false\n"));
}

#[test]
fn single_process_service_worker_requests_are_in_no_timing() {
    worker_requests("0");
}

#[test]
fn renderer_process_service_worker_requests_are_in_no_timing() {
    worker_requests("1");
}
