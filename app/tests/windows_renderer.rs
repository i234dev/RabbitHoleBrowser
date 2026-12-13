//! Exercise the real renderer entry point and the site-scoped brokers.
#![cfg(windows)]

use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const SANDBOX: &str = "restricted token+LPAC+job+Win32k lockdown";

fn respond(mut stream: TcpStream) {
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
    let (headers, page) = if request.starts_with("get /set ") {
        ("Set-Cookie: session=broker; Path=/; HttpOnly\r\n", "<title>start</title><body>first")
    } else if request.starts_with("get /read ") && request.lines().any(|l| l.trim() == "cookie: session=broker") {
        ("", "<title>cookie</title><body>second")
    } else {
        ("", "<title>other</title>")
    };
    let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nCache-Control: no-store\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{page}", page.len());
}

fn with_server(test: impl FnOnce(SocketAddr)) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    thread::scope(|scope| {
        // Dropping the sender also stops the server on assertion failure.
        let (_stop, stopped) = channel::<()>();
        scope.spawn(move || {
            while let Err(RecvTimeoutError::Timeout) = stopped.recv_timeout(Duration::from_millis(10)) {
                match listener.accept() {
                    Ok((stream, _)) => respond(stream),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
                    Err(e) => panic!("test server: {e}"),
                }
            }
        });
        test(addr);
    });
}

struct Scratch(PathBuf);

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
    // Keep the benchmark and UI sessions from competing for resources.
    static SERIAL: Mutex<()> = Mutex::new(());
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("rh-renderer-{}-{nonce}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let scratch = Scratch(dir);
    let stdout = scratch.0.join("stdout");
    let stderr = scratch.0.join("stderr");
    let mut command = Command::new(env!("CARGO_BIN_EXE_rabbithole"));
    if let Some(value) = multiprocess {
        command.env("RH_MULTIPROCESS", value);
    } else {
        command.env_remove("RH_MULTIPROCESS");
    }
    command
        .env("RH_PROCESS_MODEL", "site")
        .env("RH_RENDERER_LIMIT", "12")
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
    let report = run_browser(&["ui-session"], Some(script), Some("1"));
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
