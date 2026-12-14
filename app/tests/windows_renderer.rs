//! Exercise the real renderer entry point and the site-scoped brokers.
#![cfg(windows)]

use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const SANDBOX: &str = "restricted token+LPAC+job+Win32k lockdown";

fn respond(mut stream: TcpStream, observe: &mut impl FnMut(&str)) {
    stream.set_nonblocking(false).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    stream.set_write_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut request = Vec::new();
    let mut buf = [0; 4096];
    while request.len() < 64 * 1024 && !request.windows(4).any(|p| p == b"\r\n\r\n") {
        let Ok(n) = stream.read(&mut buf) else { return };
        if n == 0 {
            return;
        }
        request.extend_from_slice(&buf[..n]);
    }
    let request = String::from_utf8_lossy(&request).to_ascii_lowercase();
    observe(&request);
    if request.starts_with("get /avc-") || request.starts_with("get /vp9-blue ") {
        let green = include_bytes!("../../crates/media/tests/fixtures/green-h264-frag.mp4");
        let mut unsupported;
        let (mime, data): (&str, &[u8]) = if request.starts_with("get /vp9-blue ") {
            ("video/webm", include_bytes!("../../crates/media/tests/fixtures/blue-vp9.webm"))
        } else if request.starts_with("get /avc-blue ") {
            ("video/mp4", include_bytes!("../../crates/media/tests/fixtures/blue-h264-bframes-frag.mp4"))
        } else if request.starts_with("get /avc-unsupported ") {
            // Same container, but the configuration claims the unsupported High 10 profile.
            unsupported = green.to_vec();
            let start = unsupported.windows(4).position(|v| v == b"avcC").unwrap() + 4;
            unsupported[start + 1] = 110;
            ("video/mp4", &unsupported)
        } else if request.starts_with("get /avc-green ") {
            ("video/mp4", green)
        } else {
            return;
        };
        let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", data.len());
        let _ = stream.write_all(data);
        return;
    }
    if request.starts_with("get /entry.js ") || request.starts_with("get /part.js ") {
        let code = if request.starts_with("get /part.js ") {
            "export { token } from './entry.js';"
        } else {
            r#"export const token = {};
            window.starts = (window.starts || 0) + 1;
            if (window.starts === 1) {
                import('./part.js').then(part => {
                    window.same = part.token === token;
                    const script = document.createElement('script');
                    script.type = 'module';
                    script.src = './entry.js';
                    script.onload = () => window.finished = true;
                    document.head.appendChild(script);
                });
            }"#
        };
        let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/javascript\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{code}", code.len());
        return;
    }
    let (headers, page) = if request.starts_with("get /module-page ") {
        ("", "<!doctype html><script type=module src='/entry.js'></script><body>module test")
    } else if request.starts_with("get /scroll ") {
        ("", "<!doctype html><style>
          body {margin:0; height:4000px}
          header {position:sticky; top:clamp(8px,5%,24px); height:50px; background:rgb(0,200,0)}
          main {margin-top:350px; height:20px; background:rgb(200,0,0)}
          aside {position:fixed; inset:0; background:rgba(0,0,0,.25); pointer-events:none; z-index:5}
          </style><header>heading</header><main></main><aside></aside>")
    } else if request.starts_with("get /set ") {
        ("Set-Cookie: session=broker; Path=/; HttpOnly\r\n", "<title>start</title><body>first")
    } else if request.starts_with("get /read ") && request.lines().any(|l| l.trim() == "cookie: session=broker") {
        ("", "<title>cookie</title><body>second")
    } else if request.starts_with("get / ") {
        ("", "<title>storage-probe</title>")
    } else {
        ("", "<title>other</title>")
    };
    let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nCache-Control: no-store\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{page}", page.len());
}

fn with_server(test: impl FnOnce(SocketAddr)) {
    with_server_observer(|_| {}, test);
}

fn with_server_observer(mut observe: impl FnMut(&str) + Send, test: impl FnOnce(SocketAddr)) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    thread::scope(|scope| {
        // Dropping the sender also stops the server on assertion failure.
        let (_stop, stopped) = channel::<()>();
        scope.spawn(move || {
            while let Err(RecvTimeoutError::Timeout) = stopped.recv_timeout(Duration::from_millis(10)) {
                match listener.accept() {
                    Ok((stream, _)) => respond(stream, &mut observe),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
                    Err(e) => panic!("test server: {e}"),
                }
            }
        });
        test(addr);
    });
}

struct Scratch(PathBuf);

fn scratch_dir(kind: &str) -> Scratch {
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("rh-{kind}-{}-{nonce}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    Scratch(dir)
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Browser(Child);

impl Drop for Browser {
    fn drop(&mut self) {
        // Renderer jobs are kill-on-close and owned by this browser.
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

fn run_browser(args: &[&str], script: Option<&str>, multiprocess: Option<&str>) -> String {
    run_browser_with_avc(args, script, multiprocess, false)
}

fn run_browser_with_avc(args: &[&str], script: Option<&str>, multiprocess: Option<&str>, experiment: bool) -> String {
    run_browser_limited(args, script, multiprocess, experiment, 12)
}

fn run_browser_limited(args: &[&str], script: Option<&str>, multiprocess: Option<&str>, experiment: bool, limit: usize) -> String {
    // Keep the benchmark and UI sessions from competing for resources.
    static SERIAL: Mutex<()> = Mutex::new(());
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let scratch = scratch_dir("renderer");
    let stdout = scratch.0.join("stdout");
    let stderr = scratch.0.join("stderr");
    let mut command = Command::new(env!("CARGO_BIN_EXE_rabbithole"));
    command.env_remove("RH_H264_LAB");
    if experiment {
        command.env("RH_H264_LAB", "1");
    }
    if let Some(value) = multiprocess {
        command.env("RH_MULTIPROCESS", value);
    } else {
        command.env_remove("RH_MULTIPROCESS");
    }
    command
        .env("RH_PROCESS_MODEL", "site")
        .env("RH_RENDERER_LIMIT", limit.to_string())
        .env("RABBITHOLE_PROFILE", scratch.0.join("profile"))
        .env("TMP", &scratch.0)
        .env("TEMP", &scratch.0)
        .args(args)
        .stdin(Stdio::null())
        // Files cannot fill up a pipe while the parent polls for exit.
        .stdout(File::create(&stdout).unwrap())
        .stderr(File::create(&stderr).unwrap());
    if let Some(script) = script {
        let path = scratch.0.join("session.txt");
        fs::write(&path, script).unwrap();
        command.arg(path);
    }
    let mut browser = Browser(command.spawn().unwrap());
    drop(command);
    let deadline = Instant::now() + Duration::from_secs(90);
    let status = loop {
        if let Some(status) = browser.0.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "{args:?} exceeded 90 s\n{}\n{}",
            fs::read_to_string(&stdout).unwrap_or_default(),
            fs::read_to_string(&stderr).unwrap_or_default()
        );
        thread::sleep(Duration::from_millis(25));
    };
    let report = fs::read_to_string(stdout).unwrap();
    let errors = fs::read_to_string(stderr).unwrap();
    assert!(status.success(), "{status}\n{report}\n{errors}");
    for failure in ["DeleteAppContainerProfile failed", "did not confirm termination", "timed out waiting for", "timed out before Sandbox"] {
        assert!(!errors.contains(failure), "{errors}");
    }
    report
}

fn session_pids(script: &str) -> Vec<u32> {
    protected_pids(&run_browser(&["ui-session"], Some(script), Some("1")))
}

fn protected_pids(report: &str) -> Vec<u32> {
    assert!(report.lines().any(|line| line == "crashes: 0"), "{report}");
    let frames = report.lines().find_map(|line| line.strip_prefix("frames received (current epochs): "));
    assert!(frames.and_then(|n| n.parse::<u64>().ok()).is_some_and(|n| n > 0), "{report}");
    let sandbox = format!(" sandbox={SANDBOX} rss=");
    report
        .lines()
        .filter(|line| line.starts_with("  tab "))
        .map(|line| {
            assert!(line.contains(&sandbox), "{report}");
            assert!(!line.contains(" rss=-"), "missing working set: {report}");
            line.split_once(" pid=")
                .and_then(|(_, rest)| rest.split_whitespace().next()?.parse().ok())
                .unwrap_or_else(|| panic!("missing renderer pid: {report}"))
        })
        .collect()
}

#[test]
fn full_pool_keeps_a_site_private_and_resumes_only_after_reload() {
    with_server(|addr| {
        let port = addr.port();
        let script = format!("open http://{addr}/set
wait-load 20
expect-eval document.title start
eval localStorage.setItem('test','original')
tabs
newtab http://{addr}/read
wait-load 20
open http://localhost:{port}/other
wait-load 20
expect-eval document.title cookie
expect-eval localStorage.getItem('test') original
expect-process-key http://127.0.0.1
newtab http://localhost:{port}/other
wait-load 20
expect-process-key -
expect-tabs 3
tab 0
close-tab
close-tab
wait 0.3
expect-process-key -
reload
wait-load 20
expect-eval document.title other
expect-eval localStorage.getItem('test') null
expect-process-key http://localhost
tabs
open http://{addr}/read
wait-load 20
expect-eval document.title cookie
expect-eval localStorage.getItem('test') original
expect-process-key http://127.0.0.1
tabs");
        let pids = protected_pids(&run_browser_limited(&["ui-session"], Some(&script), Some("1"), false, 1));
        assert_eq!(pids.len(), 3);
        assert_ne!(pids[0], pids[1]);
        assert_ne!(pids[1], pids[2]);
    });
}

#[test]
fn browser_retains_http_only_cookie_and_storage_across_site_swaps() {
    with_server(|addr| {
        let pids = session_pids(&format!(
            "open http://{addr}/set
wait-load 20
expect-process-key http://127.0.0.1
expect-eval document.title start
eval localStorage.setItem('test','persisted')
tabs
open about:home
wait-load 20
expect-process-key internal:
open http://{addr}/read
wait-load 20
expect-process-key http://127.0.0.1
expect-eval document.title cookie
expect-eval document.cookie.includes('session=broker') false
expect-eval localStorage.getItem('test') persisted
tabs"
        ));
        assert_eq!(pids.len(), 2);
        assert_ne!(pids[0], pids[1]);
    });
}

#[test]
fn external_module_runs_once_across_import_and_script_insertion_in_a_renderer() {
    with_server(|addr| {
        let url = format!("http://{addr}/module-page");
        let args = ["ui-bench", &url, "--seconds", "12", "--until", "window.finished===true", "--eval", "[window.starts,window.same].join('|')"];
        let report = run_browser(&args, None, Some("1"));
        assert!(report.contains(&format!("sandbox: {SANDBOX}")), "{report}");
        assert!(!report.contains("tab crashed:"), "{report}");
        assert!(report.contains("until: reached after "), "{report}");
        assert!(report.contains("eval: '1|true'"), "{report}");
    });
}

#[test]
fn wheel_scroll_reaches_the_renderer_and_preserves_a_sticky_heading() {
    with_server(|addr| {
        let shots = scratch_dir("scroll");
        let script = format!(
            "open http://{addr}/scroll
wait-load 20
tabs
expect-eval document.querySelector('header').getBoundingClientRect().top 24
shot start
wheel 200 300 0 240
shot down
wait 0.5
expect-eval window.scrollY 240
expect-eval document.querySelector('header').getBoundingClientRect().top 24
expect-eval document.querySelector('header').offsetTop 264
shot down-painted
wheel 200 300 0 -48
shot up
wait 0.5
expect-eval window.scrollY 192
expect-eval document.querySelector('header').getBoundingClientRect().top 24
expect-eval document.querySelector('header').offsetTop 216
shot up-painted
tabs"
        );
        let report = run_browser(&["ui-session", "--shots", shots.0.to_str().unwrap()], Some(&script), Some("1"));
        let pids = protected_pids(&report);
        assert_eq!(pids.len(), 2);
        assert_eq!(pids[0], pids[1]);

        // The viewport is 700 CSS pixels high. Its math inset resolves to
        // 24px in the renderer and must survive the trip to the browser.
        // Sample away from text and scrollbars. The fixed overlay darkens
        // both bands by 25%. Check the immediate scroll and the new frame
        // without assuming a particular height for the browser chrome.
        let mut top = None;
        for (name, scroll) in [("start", 0), ("down", 240), ("down-painted", 240), ("up", 192), ("up-painted", 192)] {
            let frame = image::open(shots.0.join(format!("{name}.png"))).unwrap().into_rgb8();
            let band = |color: [u8; 3]| {
                (0..frame.height())
                    .filter(|&y| frame.get_pixel(500, y).0.iter().zip(color).all(|(&c, expected)| c.abs_diff(expected) <= 1))
                    .collect::<Vec<_>>()
            };
            let header = band([0, 150, 0]);
            let marker = band([150, 0, 0]);
            assert_eq!(header.len(), 50, "{name}");
            let y = *top.get_or_insert(header[0]);
            assert_eq!(header, (y..y + 50).collect::<Vec<_>>(), "{name}");
            // In normal flow the marker starts at 50 + 350. The sticky
            // translation moves the header alone, leaving the marker there.
            let content_y = y + (400 - 24) - scroll;
            assert_eq!(marker, (content_y..content_y + 20).collect::<Vec<_>>(), "{name}");
        }
    });
}

#[test]
fn session_counts_a_repeated_browser_refusal_once_without_reporting_a_crash() {
    with_server(|addr| {
        let script = format!(
            "open http://{addr}/set
wait-load 20
expect-eval document.title start
eval document.cookie='large='+'x'.repeat(20000);true
eval document.cookie='large='+'y'.repeat(20000);true
expect-eval document.cookie.includes('large=') false
tabs"
        );
        let report = run_browser(&["ui-session"], Some(&script), Some("1"));
        for expected in ["browser refusal log lines: 1", "rejected renderer messages: 0", "crashes: 0"] {
            assert!(report.lines().any(|line| line == expected), "{report}");
        }
        assert!(report.contains(&format!(" sandbox={SANDBOX} ")), "{report}");
    });
}

#[test]
fn same_site_tabs_share_a_renderer_but_isolate_storage_by_origin() {
    // Two ports on one host share the site and cookies, but not localStorage.
    // Keep all three tabs alive for the PID comparison, including the internal page.
    with_server(|a| with_server(|b| {
        let pids = session_pids(&format!(
            "open http://{a}/set
wait-load 20
expect-process-key http://127.0.0.1
expect-eval document.title start
eval localStorage.setItem('key','first')
newtab http://{b}/read
wait-load 20
expect-process-key http://127.0.0.1
expect-eval document.title cookie
expect-eval document.cookie.includes('session=broker') false
expect-eval localStorage.getItem('key')===null true
eval localStorage.setItem('key','second')
expect-eval localStorage.getItem('key') second
newtab about:home
wait-load 20
expect-process-key internal:
expect-tabs 3
tabs
close-tab
close-tab
expect-tabs 1
expect-eval localStorage.getItem('key') first
open about:home
wait-load 20
open http://{b}/read
wait-load 20
expect-eval localStorage.getItem('key') second
open http://{a}/read
wait-load 20
expect-eval localStorage.getItem('key') first"
        ));
        assert_eq!(pids.len(), 3);
        assert_eq!(pids[0], pids[1], "the web tabs should share a renderer");
        assert_ne!(pids[0], pids[2], "the internal page should have its own renderer");
    }));
}

#[test]
fn benchmark_checks_renderer_selection_and_opt_out() {
    with_server(|addr| {
        let url = format!("http://{addr}/set");
        let probe = |multiprocess| {
            let args = ["ui-bench", &url, "--seconds", "8", "--until", "document.title==='start'", "--eval", "document.title"];
            let report = run_browser(&args, None, multiprocess);
            assert!(report.lines().any(|line| line.starts_with("eval: ") && line.contains("start")), "{report}");
            assert!(!report.contains("tab crashed:"), "{report}");
            report
        };

        // Exercise the shipped default on x64 MSVC even if the caller set an override.
        let default_on = cfg!(all(target_arch = "x86_64", target_env = "msvc"));
        let report = probe(if default_on { None } else { Some("1") });
        assert!(!report.contains("mode: content thread"), "{report}");
        assert!(report.contains("mode: renderer process, pid "), "{report}");
        assert!(report.contains(&format!("sandbox: {SANDBOX}")), "{report}");
        assert!(report.lines().any(|line| line.starts_with("renderer RSS after the run: ") && line.ends_with(" MB")), "{report}");

        let threads = probe(Some("0"));
        assert!(threads.contains("mode: content thread"), "{threads}");
        assert!(!threads.contains("mode: renderer process"), "{threads}");
        assert!(!threads.contains("sandbox:"), "{threads}");
        assert!(!threads.contains("renderer RSS"), "{threads}");
    });
}

/// Both site names resolve to loopback. Record the actual request on each
/// side of the redirect, including any accidental retry or conversion to GET.
fn serve_redirect(mut stream: TcpStream, port: u16, seen: &mut Vec<String>) -> std::io::Result<()> {
    use std::io::{BufRead, BufReader};

    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut reader = BufReader::new((&stream).take(64 * 1024));
    let mut headers = reader.by_ref().lines();
    let Some(line) = headers.next().transpose()? else { return Ok(()) };
    let mut parts = line.split_whitespace();
    let (Some(method), Some(path)) = (parts.next(), parts.next()) else { return Ok(()) };
    let mut host = String::new();
    let mut length = 0;
    for line in headers {
        let line = line?;
        if line.is_empty() {
            break;
        }
        let Some((name, value)) = line.split_once(':') else { continue };
        if name.eq_ignore_ascii_case("host") {
            host = value.trim().to_ascii_lowercase();
        } else if name.eq_ignore_ascii_case("content-length") {
            length = value.trim().parse().unwrap_or(0);
        }
    }
    let mut body = Vec::new();
    reader.take(length).read_to_end(&mut body)?;
    if matches!(path, "/post307" | "/landing") {
        seen.push(format!("{method} http://{host}{path} {}", String::from_utf8_lossy(&body)));
    }
    let page = match path {
        "/form" => format!(
            "<!doctype html><title>Form</title><body>\
             <form method=post action=\"http://localhost:{port}/post307\">\
             <input name=x value=1><input type=submit value=send></form>"
        ),
        "/post307" => {
            return write!(
                stream,
                "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1:{port}/landing\r\n\
                 Content-Length: 0\r\nConnection: close\r\n\r\n"
            );
        }
        "/landing" => "<!doctype html><title>Landing</title><body>done".to_string(),
        _ => return write!(stream, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nCache-Control: no-store\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{page}",
        page.len()
    )
}

#[test]
fn cross_site_307_preserves_post_body_and_returns_to_the_original_site() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = thread::scope(|scope| {
        let (stop, stopped) = channel::<()>();
        let server = scope.spawn(move || {
            let mut seen = Vec::new();
            while let Err(RecvTimeoutError::Timeout) = stopped.recv_timeout(Duration::from_millis(10)) {
                match listener.accept() {
                    Ok((stream, _)) => serve_redirect(stream, port, &mut seen).unwrap(),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
                    Err(e) => panic!("redirect server: {e}"),
                }
            }
            seen
        });
        let pids = session_pids(&format!(
            "open http://127.0.0.1:{port}/form
wait-load 20
expect-process-key http://127.0.0.1
expect-eval document.title Form
click-text send
wait-load 20
expect-url http://127.0.0.1:{port}/landing
expect-process-key http://127.0.0.1
expect-eval document.title Landing
expect-tabs 1
tabs"
        ));
        assert_eq!(pids.len(), 1);
        drop(stop);
        server.join().unwrap()
    });
    assert_eq!(seen, [
        format!("POST http://localhost:{port}/post307 x=1"),
        format!("POST http://127.0.0.1:{port}/landing x=1"),
    ]);
}

#[test]
fn cross_site_popup_messages_its_opener_and_blank_popup_shares_its_process() {
    let first_loads = AtomicUsize::new(0);
    let named_loads = AtomicUsize::new(0);
    with_server_observer(|request| {
        if request.starts_with("get /popup ") { first_loads.fetch_add(1, Ordering::Relaxed); }
        if request.starts_with("get /popup-named ") { named_loads.fetch_add(1, Ordering::Relaxed); }
    }, |addr| {
        let port = addr.port();
        let pids = session_pids(&format!(
            "open http://{addr}/set
wait-load 20
expect-eval document.title start
expect-process-key http://127.0.0.1
eval window.got='';window.addEventListener('message',function(e){{window.got=e.origin+'|'+e.data}})
eval window.popup=window.open('http://localhost:{port}/popup','auth')
wait-load 20
expect-tabs 2
tab 1
wait-load 20
expect-url http://localhost:{port}/popup
expect-process-key http://localhost
expect-eval document.title other
tabs
eval window.opener.postMessage('hi','http://{addr}')
tab 0
wait-load 20
expect-eval window.got http://localhost:{port}|hi
eval window.popup.location='about:blank'
tab 1
wait-load 20
expect-eval document.URL about:blank
expect-eval document.baseURI http://{addr}/set
expect-process-key http://127.0.0.1
tabs
tab 0
expect-eval window.open('http://localhost:{port}/popup-named','auth')===window.popup true
tab 1
wait-load 20
expect-url http://localhost:{port}/popup-named
expect-process-key http://localhost
expect-tabs 2
close-tab
expect-tabs 1
eval typeof window.open('about:blank')
wait-load 20
expect-tabs 2
tab 1
wait-load 20
expect-eval document.URL about:blank
expect-process-key http://127.0.0.1
tabs"
        ));
        assert_eq!(pids.len(), 6, "{pids:?}");
        assert_ne!(pids[0], pids[1], "the other site needs a distinct process");
        assert_eq!(pids[0], pids[2], "the opener should keep its process");
        assert_eq!(pids[2], pids[3], "an inherited blank returns to its opener's process");
        assert_eq!(pids[4], pids[5], "a new blank stays with its opener");
    });
    assert_eq!(first_loads.load(Ordering::Relaxed), 1, "the first cross-site document must only be requested by its destination process");
    assert_eq!(named_loads.load(Ordering::Relaxed), 1, "the named cross-site navigation must only be requested by its destination process");
}

#[test]
fn cache_storage_and_indexeddb_survive_renderer_replacement() {
    with_server(|addr| {
        for script in [
            include_str!("fixtures/windows-cache.txt"),
            include_str!("fixtures/windows-indexeddb.txt"),
        ] {
            let pids = session_pids(&script.replace("__PORT__", &addr.port().to_string()));
            assert_eq!(pids.len(), 3);
            assert_ne!(pids[0], pids[1]);
            assert_ne!(pids[1], pids[2]);
            assert_ne!(pids[0], pids[2]);
        }
    });
}

#[test]
fn probing_system_codecs_keeps_the_sandboxed_tab_alive() {
    with_server(|addr| {
        let pids = session_pids(&format!(
            r#"open http://{addr}/set
wait-load 20
expect-eval document.title start
eval window.video=document.createElement('video')
expect-eval ['', 'probably'].includes(video.canPlayType('video/mp4; codecs="avc1.42E01E"')) true
expect-eval video.canPlayType('video/webm; codecs="vp9"') probably
expect-eval MediaSource.isTypeSupported('video/webm; codecs="vp8"') false
expect-eval video.canPlayType('video/webm; codecs="av01.0.04M.08"') probably
expect-eval document.title start
tabs"#
        ));
        assert_eq!(pids.len(), 1);
    });
}

fn check_protected_video(addr: SocketAddr, experiment: bool, setup: &str, condition: &str) {
    let url = format!("http://{addr}/set");
    let check = format!(
        r#"(()=>{{
            if (document.title !== 'start' || !document.body) return false;
            if (!window.v) {{
                window.v = document.createElement('video');
                v.muted = true;
                {setup}
                document.body.appendChild(v);
                v.play().catch(e => {{ window.rejection = e.name; }});
                return false;
            }}
            let q = v.getVideoPlaybackQuality();
            return {condition};
        }})()"#
    );
    let probe = "[v.readyState,v.videoWidth,v.videoHeight,v.error&&v.error.code,v.currentTime,v.getVideoPlaybackQuality().totalVideoFrames,v.currentSrc,window.rejection,window.progress].join('|')";
    let args = ["ui-bench", &url, "--seconds", "12", "--until", &check, "--eval", probe];
    let mode = if cfg!(all(target_arch = "x86_64", target_env = "msvc")) { None } else { Some("1") };
    let report = run_browser_with_avc(&args, None, mode, experiment);
    assert!(report.contains("mode: renderer process, pid "), "{report}");
    assert!(report.contains(&format!("sandbox: {SANDBOX}")), "{report}");
    assert!(!report.contains("mode: content thread") && !report.contains("tab crashed:"), "{report}");
    assert!(report.contains("until: reached after "), "{condition}: {report}");
}

#[test]
fn protected_renderer_tries_webm_after_an_unavailable_source() {
    with_server(|addr| {
        // Unlabelled first candidate is opened even if the system has no H.264.
        check_protected_video(addr, false, r#"
            let first = document.createElement('source');
            first.src = v.canPlayType('video/mp4; codecs="avc1.42C00A"') ? '/unavailable' : '/avc-green';
            first.addEventListener('error', () => { window.progress = 'rejected'; });
            let next = document.createElement('source');
            next.src = '/vp9-blue';
            next.type = 'video/webm; codecs="vp9"';
            v.append(first, next);
        "#, "window.progress === 'rejected' && !v.error && v.currentSrc.endsWith('/vp9-blue') && v.ended && q.totalVideoFrames > 0");
    });
}

#[test]
#[cfg(feature = "lab-h264")]
fn protected_renderer_presents_avc_pictures() {
    with_server(|addr| {
        for (color, width, height) in [("green", 64, 48), ("blue", 66, 42)] {
            check_protected_video(addr, true, &format!("v.src = '/avc-{color}';"), &format!(
                "!v.error && v.videoWidth === {width} && v.videoHeight === {height} && v.ended && v.currentTime > 0.4 && q.totalVideoFrames - q.droppedVideoFrames >= 2"
            ));
        }
    });
}

#[test]
#[cfg(feature = "lab-h264")]
fn protected_renderer_rejects_unsupported_avc_and_selects_the_next_source() {
    with_server(|addr| {
        check_protected_video(addr, true, r#"
            let first = document.createElement('source');
            first.src = '/avc-unsupported';
            first.addEventListener('error', () => { window.progress = 'rejected'; });
            let next = document.createElement('source');
            next.src = '/avc-green';
            v.append(first, next);
        "#, r#"window.progress === 'rejected' && !v.error && v.ended && v.currentSrc.endsWith('/avc-green') && q.totalVideoFrames > 0
            && v.canPlayType('video/mp4; codecs="avc1.6e001f"') === ''
            && !MediaSource.isTypeSupported('video/mp4; codecs="avc3.42001e"')
            && MediaSource.isTypeSupported('video/mp4; codecs="avc1.42C00A"')
            && MediaSource.isTypeSupported('video/webm; codecs="vp9"')
            && MediaSource.isTypeSupported('video/webm; codecs="av01.0.04M.08"')"#);
        check_protected_video(addr, true, "v.src = '/avc-unsupported';",
            "v.error && v.error.code === 4 && v.readyState === 0 && window.rejection === 'NotSupportedError'");
    });
}

#[test]
#[cfg(feature = "lab-h264")]
fn protected_renderer_changes_mse_configuration() {
    with_server(|addr| {
        check_protected_video(addr, true, r#"
            let ms = new MediaSource();
            ms.addEventListener('sourceopen', () => {
                let b = ms.addSourceBuffer('video/mp4; codecs="avc1.42C00A"');
                let read = path => fetch(path).then(r => r.arrayBuffer()).then(a => b.appendBuffer(a));
                b.addEventListener('updateend', () => {
                    if (!window.progress) {
                        window.progress = 'green';
                        b.timestampOffset = b.buffered.end(0);
                        read('/avc-blue');
                    } else {
                        window.progress = 'blue';
                        ms.endOfStream();
                    }
                });
                read('/avc-green');
            });
            v.src = URL.createObjectURL(ms);
        "#, "window.progress === 'blue' && !v.error && v.ended && v.videoWidth === 66 && v.videoHeight === 42 && q.totalVideoFrames >= 6");
    });
}
