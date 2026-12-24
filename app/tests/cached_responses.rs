//! A page that keeps the clone of a response in Cache Storage gives the next
//! page of its origin the same bytes, in the same renderer process and in one
//! process for the whole browser. Loopback only.
#![cfg(any(target_os = "linux", target_os = "macos", windows))]

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

#[path = "support/scratch.rs"]
mod scratch;
use scratch::scratch_dir;

const PICTURE: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 20 20\"><path fill=\"#f00\" d=\"M0 0h20v20H0z\"/></svg>";

/// Draws a picture from Cache Storage, else from the network, keeping a clone.
const PAGE: &str = "<!doctype html><title>p</title><body><script>(async () => {
const at = `http://localhost:${location.port}/picture.svg`, cache = await caches.open('pictures');
let from = 'cache', response = await cache.match(at), kept;
if (!response) { from = 'network'; response = await fetch(at); kept = cache.put(at, response.clone()); }
document.body.innerHTML = await response.clone().text();
await kept;
const path = document.querySelector('path');
window.result = from + '/' + (path ? getComputedStyle(path).fill.replaceAll(' ', '') : 'nothing');
})().catch(e => window.result = String(e))</script>";

fn serve() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let (mut first, mut line) = (String::new(), String::new());
                if reader.read_line(&mut first).is_err() { return; }
                while reader.read_line(&mut line).is_ok_and(|n| n > 2) { line.clear(); }
                let (kind, body) = if first.contains("/picture.svg") { ("image/svg+xml", PICTURE) } else { ("text/html", PAGE) };
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nAccess-Control-Allow-Origin: *\r\nCache-Control: no-store\r\n\
Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            });
        }
    });
    port
}

fn check(multiprocess: &str) {
    let port = serve();
    let scratch = scratch_dir("cached-responses");
    let dir = &scratch.0;
    let (script, out) = (dir.join("script"), dir.join("out"));
    fs::write(&script, format!("open http://127.0.0.1:{port}/first\nwait-load 20\nwait-eval window.result network/rgb(255,0,0)\n\
newtab http://127.0.0.1:{port}/second\nwait-load 20\nwait-eval window.result cache/rgb(255,0,0)\nexpect-tabs 2\n")).unwrap();
    let log = File::create(&out).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_rabbithole"))
        .arg("ui-session").arg(&script)
        .env("RH_MULTIPROCESS", multiprocess)
        .env("RH_PROCESS_MODEL", "site")
        .env("RH_DISK_CACHE", "0")
        .env("RABBITHOLE_PROFILE", dir.join("profile"))
        .env("TMPDIR", dir).env("TEMP", dir).env("TMP", dir)
        .stdin(Stdio::null()).stdout(log.try_clone().unwrap()).stderr(log)
        .spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(200);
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
fn a_second_page_reads_the_stored_clone_with_a_process_per_site() {
    check("1");
}

#[test]
fn a_second_page_reads_the_stored_clone_in_one_process() {
    check("0");
}
