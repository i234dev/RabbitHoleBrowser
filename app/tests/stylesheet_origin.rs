//! What script reads of linked stylesheets, through the real UI and renderer
//! processes. Loopback names on one listener form distinct sites.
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

/// `r(id)`: the number of rules the link gives to script, or the exception.
const READ: &str = "<script>function r(id) { var s = document.getElementById(id).sheet; if (!s) return 'none'; try { return s.cssRules.length } catch (e) { return e.name } }</script>";

fn respond(mut stream: std::net::TcpStream, port: u16) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let Some(start) = lines.next().transpose()? else { return Ok(()) };
    let path = start.split_whitespace().nth(1).unwrap_or("").to_string();
    for line in lines {
        if line?.is_empty() {
            break;
        }
    }
    let (a, b) = (format!("http://127.0.0.1:{port}"), format!("http://localhost:{port}"));
    let (kind, headers, body) = match path.split('?').next().unwrap_or("") {
        "/page" => ("text/html", "", format!(
            "<!doctype html>{READ}<link rel=stylesheet id=cors crossorigin href='{b}/open.css'><link rel=stylesheet id=plain href='{b}/closed.css'>\
<link rel=stylesheet id=refused crossorigin href='{b}/closed.css?cors'><link rel=stylesheet id=own href='/closed.css?own'>\
<script>var result = 'pending'; var loaded = new Promise(done => onload = done); var child = new Promise(done => onmessage = e => done(e.data));\
Promise.all([loaded, child]).then(v => result = [r('cors'), r('plain'), r('refused'), r('own'), v[1]].join('/'))</script>\
<iframe src='{b}/child'></iframe>")),
        // A document of the other site, in its own renderer.
        "/child" => ("text/html", "", format!(
            "<!doctype html>{READ}<link rel=stylesheet id=cors crossorigin href='{a}/open.css?child'><link rel=stylesheet id=plain href='{a}/closed.css?child'>\
<link rel=stylesheet id=own href='/closed.css?childown'><script>onload = () => parent.postMessage([r('cors'), r('plain'), r('own')].join('.'), '*')</script>")),
        "/open.css" => ("text/css", "Access-Control-Allow-Origin: *\r\n", ".a{}".to_string()),
        "/closed.css" => ("text/css", "", ".b{}.c{}".to_string()),
        _ => ("text/plain", "", String::new()),
    };
    write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\n{headers}Cache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
}

fn check(multiprocess: &str) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { break };
            thread::spawn(move || {
                let _ = respond(stream, port);
            });
        }
    });
    let dir = scratch_dir("stylesheet-origin");
    let (script, out, err) = (dir.0.join("script"), dir.0.join("stdout"), dir.0.join("stderr"));
    fs::write(&script, format!("open http://127.0.0.1:{port}/page\nwait-load 20\nwait-eval window.result 1/SecurityError/SecurityError/2/1.SecurityError.2\n")).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_rabbithole"))
        .arg("ui-session").arg(&script).arg("--shots").arg(&dir.0)
        .env("RH_MULTIPROCESS", multiprocess)
        .env("RH_PROCESS_MODEL", "site")
        .env("RH_DISK_CACHE", "0")
        .env_remove("RH_SANDBOX")
        .env_remove("RH_NO_CORS")
        .env("RABBITHOLE_PROFILE", dir.0.join("profile"))
        .env("TMPDIR", &dir.0).env("TEMP", &dir.0).env("TMP", &dir.0)
        .stdin(Stdio::null())
        .stdout(File::create(&out).unwrap())
        .stderr(File::create(&err).unwrap())
        .spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(120);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!("session timeout\n{}\n{}", fs::read_to_string(&out).unwrap(), fs::read_to_string(&err).unwrap());
        }
        thread::sleep(Duration::from_millis(25));
    };
    let (report, errors) = (fs::read_to_string(&out).unwrap(), fs::read_to_string(&err).unwrap());
    assert!(status.success() && report.lines().any(|line| line == "crashes: 0"), "{status}\n{report}\n{errors}");
}

#[test]
fn stylesheet_access_with_a_process_per_site() {
    check("1");
}

#[test]
fn stylesheet_access_in_one_process() {
    check("0");
}
