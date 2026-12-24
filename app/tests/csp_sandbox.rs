//! A response with a `Content-Security-Policy: sandbox` header, through the
//! real UI, in one process and with renderer processes. Loopback only.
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

/// What the document may use, left in `window.result`.
const PROBE: &str = "<script>var result = 'pending'; (async () => {
  const t = f => { try { return String(f()); } catch (e) { return e.name; } };
  const out = [t(() => self.origin), t(() => localStorage.getItem('k')), t(() => document.cookie)];
  out.push(await (await fetch('/who')).text());
  out.push(t(() => window.open('/other')));
  out.push(asked);
  result = out.join('/');
})()</script>";

fn respond(mut stream: std::net::TcpStream) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let Some(start) = lines.next().transpose()? else { return Ok(()) };
    let path = start.split_whitespace().nth(1).unwrap_or("").to_string();
    let (mut origin, mut cookie) = ("-".to_string(), "-".to_string());
    for line in lines {
        let line = line?;
        if line.is_empty() {
            break;
        }
        let Some((name, value)) = line.split_once(':') else { continue };
        if name.eq_ignore_ascii_case("origin") { origin = value.trim().to_string(); }
        if name.eq_ignore_ascii_case("cookie") { cookie = value.trim().to_string(); }
    }
    let policy = |value: &str| format!("Content-Security-Policy: {value}\r\n");
    let html = "text/html";
    let (kind, headers, body) = match path.as_str() {
        "/login" => (html, "Set-Cookie: seen=1; Path=/\r\n".to_string(), "ok".to_string()),
        "/who" => ("text/plain", "Access-Control-Allow-Origin: *\r\n".to_string(), format!("{origin},{cookie}")),
        "/page" => (html, policy("sandbox allow-scripts allow-popups"), format!("<!doctype html><script crossorigin src='/asked.js'></script>{PROBE}")),
        // A CORS-mode script of the document's own URL, which says whether
        // cookies came with the request.
        "/asked.js" => ("text/javascript", "Access-Control-Allow-Origin: *\r\n".to_string(), format!("var asked = '{cookie}'")),
        "/still" => (html, policy("sandbox"), "<!doctype html><title>still</title><body><p>shown</p><script>document.title = 'ran'</script>".to_string()),
        // A document that opens another of its site, sandboxed by its header.
        "/opener" => (html, String::new(), "<!doctype html><script>var result = 'pending';\
let child; onmessage = e => { let r; try { r = String(child.document.title); } catch (x) { r = x.name; } result = e.origin + '/' + e.data + '/' + r; };\
function start() { child = window.open('/opened'); }</script>".to_string()),
        "/opened" => (html, policy("sandbox allow-scripts"), "<!doctype html><script>\
let r; try { r = String(opener.document.title); } catch (x) { r = x.name; } opener.postMessage(r, '*')</script>".to_string()),
        "/owner" => (html, String::new(), "<!doctype html><script>var result = 'pending'</script>\
<iframe src='/framed' onload='result = String(this.contentDocument)'></iframe>".to_string()),
        "/framed" => (html, policy("sandbox allow-scripts"), "<!doctype html><p>framed</p>".to_string()),
        _ => ("text/plain", String::new(), String::new()),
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
                let _ = respond(stream);
            });
        }
    });
    let dir = scratch_dir("csp-sandbox");
    let (script, out, err) = (dir.0.join("script"), dir.0.join("stdout"), dir.0.join("stderr"));
    let a = format!("http://127.0.0.1:{port}");
    fs::write(&script, format!(
        "open {a}/login\nwait-load 20\n\
         open {a}/page\nwait-load 20\nwait-eval window.result null/SecurityError/SecurityError/null,-/null/-\npress\nexpect-eval String(window.open('/other')) null\n\
         open {a}/still\nwait-load 20\ntabs\n\
         open {a}/opener\nwait-load 20\npress\neval start()\nwait 3\ntab 0\nwait-eval window.result null/SecurityError/SecurityError\n\
         open {a}/owner\nwait-load 20\nwait-eval window.result null\ntabs\n")).unwrap();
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
            let _ = child.wait();
            panic!("session did not end: {}", fs::read_to_string(&out).unwrap_or_default());
        }
        thread::sleep(Duration::from_millis(50));
    };
    let text = fs::read_to_string(&out).unwrap_or_default();
    // (The page without scripts is shown and its own did not run.)
    assert!(status.success() && !text.contains("FAIL") && text.contains("title=\"still\""), "RH_MULTIPROCESS={multiprocess} {status}\n{text}\n{}", fs::read_to_string(&err).unwrap_or_default());
}

#[test]
fn a_sandboxed_response_in_one_process() {
    check("0");
}

#[test]
fn a_sandboxed_response_with_renderer_processes() {
    check("1");
}
