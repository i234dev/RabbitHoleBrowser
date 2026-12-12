//! Exercise the real renderer entry point and the site-scoped brokers.
#![cfg(windows)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Command;
use std::time::Duration;

fn respond(mut stream: TcpStream) {
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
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

#[test]
fn browser_retains_http_only_cookie_and_storage_across_site_swaps() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || respond(stream));
        }
    });
    let path = std::env::temp_dir().join(format!("rh-renderer-session-{}.txt", std::process::id()));
    let mut file = std::fs::File::create_new(&path).unwrap();
    writeln!(
        file,
        "open http://{addr}/set
wait-load 20
expect-process-key http://127.0.0.1*
expect-eval document.title start
eval localStorage.setItem('test','persisted')
tabs
open about:home
wait-load 20
expect-process-key internal:
open http://{addr}/read
wait-load 20
expect-process-key http://127.0.0.1*
expect-eval document.title cookie
expect-eval document.cookie.includes('session=broker') false
expect-eval localStorage.getItem('test') persisted
tabs"
    )
    .unwrap();
    drop(file);
    let output = Command::new(env!("CARGO_BIN_EXE_rabbithole"))
        .env("RH_MULTIPROCESS", "1")
        .env("RH_PROCESS_MODEL", "site")
        .env("RH_RENDERER_LIMIT", "12")
        .arg("ui-session")
        .arg(&path)
        .output();
    std::fs::remove_file(path).unwrap();
    let output = output.unwrap();
    let report = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{report}\n{}", String::from_utf8_lossy(&output.stderr));
    assert!(report.contains("sandbox=restricted token+LPAC+job+Win32k lockdown"), "{report}");
    assert!(report.contains("crashes: 0"), "{report}");
    assert!(!report.contains(" rss=-"), "missing working set: {report}");
    assert!(!report.contains("frames received (current epochs): 0"), "{report}");
    let pids: Vec<_> = report
        .lines()
        .filter(|s| s.contains(" sandbox="))
        .filter_map(|s| s.split_once(" pid=")?.1.split_whitespace().next()?.parse::<u32>().ok())
        .collect();
    assert_eq!(pids.len(), 2, "{report}");
    assert_ne!(pids[0], pids[1], "{report}");

    let output = Command::new(env!("CARGO_BIN_EXE_rabbithole"))
        .env("RH_MULTIPROCESS", "1")
        .args([
            "ui-bench",
            &format!("http://{addr}/set"),
            "--seconds",
            "8",
            "--until",
            "document.title==='start'",
            "--eval",
            "document.title",
        ])
        .output()
        .unwrap();
    let report = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{report}");
    assert!(report.contains("sandbox: restricted token+LPAC+job+Win32k lockdown"), "{report}");
    assert!(report.lines().any(|line| line.starts_with("eval: ") && line.contains("start")), "{report}");
    assert!(report.lines().any(|line| line.starts_with("renderer RSS after the run: ") && line.ends_with(" MB")), "{report}");
}
