//! End-to-end desktop iframe isolation through the real UI and renderer IPC.
//! Two loopback names on one listener form distinct sites. No external content.
#![cfg(any(target_os = "linux", target_os = "macos", windows))]

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn sites(template: &str, port: u16) -> String {
    template.replace("$A", &format!("http://127.0.0.1:{port}")).replace("$B", &format!("http://localhost:{port}"))
}

const OWNER: &str = r#"<!doctype html><title>owner</title>
<style>iframe{display:block;width:300px;height:90px;border:0}</style>
<script>
localStorage.setItem('slot','owner');
window.received = 'pending';
window.replies = 0;
window.failed = false;
window.addEventListener('load', function() { window.loaded = true; });
window.addEventListener('message', function(e) {
    var peer = document.getElementById('peer');
    if (!peer || e.source !== peer.contentWindow || e.origin !== (e.data === 'landed' ? '$A' : '$B')) {
        window.failed = true;
        return;
    }
    if (e.data === 'ready') {
        try { if (peer.contentWindow.document && peer.contentWindow.document.body) window.failed = true; } catch (_) {}
        peer.contentWindow.postMessage('wrong-target', '$A');
        peer.contentWindow.postMessage('probe', '$B');
    } else if (e.data === 'reply' || e.data === 'again' || e.data === 'fresh' || e.data === 'landed') {
        window.replies++;
        window.received = e.data;
    } else {
        window.failed = true;
    }
});
</script><body>"#;

const FIRST: &str = r#"<!doctype html><body style="margin:0;background:#16c784">remote
<script>
var clean = localStorage.getItem('slot') === null && document.cookie === '';
try { if (parent.document && parent.document.body) clean = false; } catch (_) {}
localStorage.setItem('slot','frame');
document.cookie = 'script_slot=frame; Path=/; Secure; SameSite=None';
window.addEventListener('message', function(e) {
    if (e.data !== 'probe' || e.source !== parent || e.origin !== '$A') clean = false;
    parent.postMessage(clean ? 'reply' : 'failed', '$A');
});
fetch('/audit-first').then(r => r.text()).then(text => {
    parent.postMessage(clean && text === 'ok' ? 'ready' : 'failed', '$A');
});
</script>"#;

const AGAIN: &str = r#"<!doctype html><body>same partition<script>
var retained = localStorage.getItem('slot') === 'frame' && document.cookie === 'script_slot=frame';
parent.postMessage(retained ? 'again' : 'failed', '$A');
</script>"#;

const FRESH: &str = r#"<!doctype html><body>new partition<script>
var clean = localStorage.getItem('slot') === null && document.cookie === '';
parent.postMessage(clean ? 'fresh' : 'failed', '$A');
</script>"#;

const LANDING: &str = r#"<!doctype html><body>redirect target<script>
parent.postMessage(localStorage.getItem('slot') === null ? 'landed' : 'failed', '$A');
</script>"#;

const DENIED: &str = r#"<!doctype html><body>denied<script>
parent.postMessage('denied','*');
fetch('/denied-script-ran');
</script>"#;

#[derive(Debug)]
struct Request {
    path: String,
    host: String,
    cookies: Vec<String>,
}

fn respond(mut stream: TcpStream, port: u16, seen: &Mutex<Vec<Request>>) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut lines = BufReader::new((&stream).take(64 * 1024)).lines();
    let Some(start) = lines.next().transpose()? else { return Ok(()) };
    let path = start.split_whitespace().nth(1).unwrap_or("");
    let mut record = Request { path: path.into(), host: String::new(), cookies: Vec::new() };
    for line in lines {
        let line = line?;
        if line.is_empty() { break; }
        let Some((name, value)) = line.split_once(':') else { continue };
        if name.eq_ignore_ascii_case("host") {
            record.host = value.trim().to_owned();
        } else if name.eq_ignore_ascii_case("cookie") {
            record.cookies.extend(value.split(';').map(|s| s.trim().to_owned()));
        }
    }
    record.cookies.sort();
    seen.lock().unwrap().push(record);

    let mut status = "200 OK";
    let mut headers = "";
    let body = match path {
        "/seed" => {
            headers = "Set-Cookie: network_slot=top; Path=/; HttpOnly; Secure; SameSite=None\r\n";
            "<!doctype html><title>seed</title>".into()
        }
        "/owner" => format!(r#"{OWNER}
            <iframe id="peer" src="$B/first"></iframe>
            <iframe src="$B/xfo"></iframe>
            <iframe src="$B/csp"></iframe>"#),
        "/first" => {
            headers = "Set-Cookie: network_slot=frame; Path=/; HttpOnly; Secure; SameSite=None\r\n";
            FIRST.into()
        }
        "/audit-first" => "ok".into(),
        "/again" => AGAIN.into(),
        "/xfo" => {
            headers = "X-Frame-Options: DENY\r\n";
            DENIED.into()
        }
        "/csp" => {
            headers = "Content-Security-Policy: frame-ancestors 'none'\r\n";
            DENIED.into()
        }
        "/replacement" => format!(r#"{OWNER}<iframe id="peer" src="$B/fresh"></iframe>"#),
        "/fresh" => FRESH.into(),
        "/redirect" => {
            status = "302 Found";
            headers = "Location: $A/landing\r\n";
            String::new()
        }
        "/landing" => LANDING.into(),
        "/verify" => "<!doctype html><title>verify</title>".into(),
        _ => {
            status = "404 Not Found";
            String::new()
        }
    };
    let (body, headers) = (sites(&body, port), sites(headers, port));
    write!(stream, "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nCache-Control: no-store\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
}

// Keep B's original top-level process alive throughout. A fresh top document
// on A must lose its old embedded B partition, including both cookie paths.
// Replacing B with a redirected A must still use an embedded process.
const SCRIPT: &str = r#"open $B/seed
wait-load 20
expect-eval document.title seed
eval localStorage.setItem('slot','top');document.cookie='script_slot=top; Path=/; Secure; SameSite=None';true
expect-eval document.cookie script_slot=top
newtab $A/owner
wait-load 20
expect-tabs 2
expect-process-key http://127.0.0.1
wait-eval window.loaded true
wait-eval window.received reply
expect-frames 1
expect-eval window.failed false
expect-eval window.replies 1
eval document.getElementById('peer').src='$B/again';true
wait-eval window.received again
expect-frames 1
expect-eval window.replies 2
expect-eval window.failed false
eval document.getElementById('peer').remove();true
expect-frames 0
open $A/replacement
wait-load 20
wait-eval window.loaded true
wait-eval window.received fresh
expect-frames 1
eval document.getElementById('peer').src='$B/redirect';true
wait-eval window.received landed
expect-frames 1
expect-url $A/replacement
expect-eval window.replies 2
expect-eval window.failed false
expect-eval localStorage.getItem('slot') owner
expect-tabs 2
tabs
close-tab
expect-tabs 1
expect-frames 0
expect-eval localStorage.getItem('slot') top
expect-eval document.cookie script_slot=top
open $B/verify
wait-load 20
expect-eval document.title verify
expect-eval localStorage.getItem('slot') top
expect-eval document.cookie script_slot=top
expect-frames 0"#;

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
}

struct Browser(Child);
impl Drop for Browser {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

fn run_session(script_for: impl FnOnce(&std::path::Path) -> String) -> String {
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir = Scratch(std::env::temp_dir().join(format!("rh-isolated-frames-{}-{nonce}", std::process::id())));
    fs::create_dir(&dir.0).unwrap();
    let script = dir.0.join("script");
    fs::write(&script, script_for(&dir.0)).unwrap();
    let (out, err) = (dir.0.join("stdout"), dir.0.join("stderr"));
    let child = Command::new(env!("CARGO_BIN_EXE_rabbithole"))
        .arg("ui-session").arg(&script)
        .env("RH_MULTIPROCESS", "1")
        .env("RH_PROCESS_MODEL", "site")
        .env("RH_RENDERER_LIMIT", "12")
        .env("RH_DISK_CACHE", "0")
        .env_remove("RH_SANDBOX")
        .env_remove("RH_NO_CORS")
        .env("RABBITHOLE_PROFILE", dir.0.join("profile"))
        .env("TMPDIR", &dir.0).env("TEMP", &dir.0).env("TMP", &dir.0)
        .stdin(Stdio::null())
        .stdout(File::create(&out).unwrap())
        .stderr(File::create(&err).unwrap())
        .spawn().unwrap();
    let mut browser = Browser(child);
    let deadline = Instant::now() + Duration::from_secs(150);
    let status = loop {
        if let Some(status) = browser.0.try_wait().unwrap() { break status; }
        assert!(Instant::now() < deadline, "session timeout\n{}\n{}", fs::read_to_string(&out).unwrap(), fs::read_to_string(&err).unwrap());
        thread::sleep(Duration::from_millis(25));
    };
    let report = fs::read_to_string(out).unwrap();
    let errors = fs::read_to_string(err).unwrap();
    assert!(status.success(), "{status}\n{report}\n{errors}");
    assert!(report.lines().any(|line| line == "crashes: 0"), "{report}");
    for failure in ["DeleteAppContainerProfile failed", "did not confirm termination", "timed out waiting for", "timed out before Sandbox"] {
        assert!(!errors.contains(failure), "{errors}");
    }
    report
}

#[test]
fn desktop_frames_isolate_processes_messages_and_per_document_storage() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Mutex::new(Vec::new());
    let report = thread::scope(|scope| {
        let seen = &requests;
        let (_stop, stopped) = mpsc::channel::<()>();
        scope.spawn(move || {
            loop {
                match listener.accept() {
                    Ok((stream, _)) => {
                        scope.spawn(move || {
                            // A denied or redirected navigation may close its connection early.
                            let _ = respond(stream, port, seen);
                        });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        if !matches!(stopped.recv_timeout(Duration::from_millis(5)), Err(mpsc::RecvTimeoutError::Timeout)) { break; }
                    }
                    Err(e) => panic!("test server: {e}"),
                }
            }
        });
        run_session(|_| sites(SCRIPT, port))
    });
    let frames = report.lines().filter(|l| l.starts_with("  isolated-frame ")).collect::<Vec<_>>();
    assert_eq!(frames.len(), 4, "{report}");
    for (line, site) in frames.iter().zip(["localhost", "localhost", "localhost", "127.0.0.1"]) {
        assert!(line.contains(&format!(" site=http://{site} ")), "{report}");
        #[cfg(windows)]
        assert!(line.ends_with("sandbox=restricted token+LPAC+job+Win32k lockdown"), "{report}");
        #[cfg(target_os = "linux")]
        assert!(line.contains("sandbox=no_new_privs") && line.contains("seccomp"), "{report}");
        #[cfg(target_os = "macos")]
        assert!(line.ends_with("sandbox=seatbelt"), "{report}");
    }

    let requests = requests.into_inner().unwrap();
    let one = |path: &str| {
        let found = requests.iter().filter(|req| req.path == path).collect::<Vec<_>>();
        assert_eq!(found.len(), 1, "{path} must be fetched once, got {requests:?}");
        found[0]
    };
    for path in ["/seed", "/first", "/xfo", "/csp", "/audit-first", "/again", "/fresh", "/redirect", "/verify"] {
        assert_eq!(one(path).host, format!("localhost:{port}"), "{path}");
    }
    for path in ["/owner", "/replacement", "/landing"] {
        assert_eq!(one(path).host, format!("127.0.0.1:{port}"), "{path}");
    }
    assert!(requests.iter().all(|r| r.path != "/denied-script-ran"), "{requests:?}");
    for path in ["/first", "/fresh", "/redirect"] {
        assert!(one(path).cookies.is_empty(), "{path} received another document's cookies");
    }
    for path in ["/audit-first", "/again"] {
        assert_eq!(one(path).cookies, ["network_slot=frame", "script_slot=frame"], "{path}");
    }
    assert_eq!(one("/verify").cookies, ["network_slot=top", "script_slot=top"]);
}


#[test]
fn desktop_local_documents_only_access_the_explicit_selection() {
    let report = run_session(|dir| {
        let pages = dir.join("pages");
        fs::create_dir(&pages).unwrap();
        fs::write(pages.join("one.html"), r#"<!doctype html><title>one</title>
            <a href="two.html">sibling</a><script src="asset.js"></script>"#).unwrap();
        fs::write(pages.join("asset.js"), "window.included = 'yes';").unwrap();
        fs::write(pages.join("two.html"), "<!doctype html><title>two</title>").unwrap();
        let base = pages.canonicalize().unwrap().to_str().unwrap().replace('\\', "/");
        let base = base.strip_prefix("//?/").unwrap_or(&base).replace('%', "%25")
            .replace('#', "%23").replace('?', "%3F").replace(' ', "%20");
        #[cfg(windows)]
        let base = format!("/{base}");
        format!("open file://{base}/one.html
wait-load 20
expect-process-key file://
expect-eval document.title one
expect-eval typeof window.included undefined
click-text sibling
wait-load 20
expect-eval document.title one
expect-tabs 1
newtab file://{base}/two.html
wait-load 20
expect-eval document.title two
expect-tabs 2
tabs
tab 0
open file://{base}/two.html
wait-load 20
expect-eval document.title two
open file://{base}/
wait-load 20
click-text one.html
wait-load 20
expect-eval document.title one
expect-eval window.included yes
click-text sibling
wait-load 20
expect-eval document.title two
expect-tabs 2")
    });
    let pids: Vec<_> = report.lines().filter(|l| l.starts_with("  tab ") && l.contains(" site=file:// "))
        .filter_map(|line| line.split_once(" pid=")?.1.split_whitespace().next()?.parse::<u32>().ok()).collect();
    assert_eq!(pids.len(), 2, "{report}");
    assert_ne!(pids[0], pids[1], "{report}");
}
