//! A service worker answers a tab's navigation with a redirect to another
//! site, as at the end of a sign-in: the tab goes on there. Loopback only.
#![cfg(any(target_os = "linux", target_os = "macos", windows))]

use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[path = "support/scratch.rs"]
mod scratch;
use scratch::scratch_dir;

/// Every request: the host it named, its path, and what else matters.
type Seen = Arc<Mutex<Vec<String>>>;

/// How the worker answers a navigation.
const WORKERS: &[(&str, &str)] = &[
    ("pass", "onfetch = e => { if (e.request.mode === 'navigate') e.respondWith(fetch(e.request)); };"),
    ("idle", "onfetch = () => {};"),
    ("preload", "onfetch = e => { if (e.request.mode === 'navigate') e.respondWith((async () => (await e.preloadResponse) || fetch(e.request))()); };"),
];

const LOGIN: &str = r#"<!doctype html><title>login</title><body><script>
window.ready = 'no';
if (NAME === 'none') ready = 'yes';
else navigator.serviceWorker.register('/sw.js?' + NAME).then(async r => {
  await navigator.serviceWorker.ready;
  if (NAME === 'preload') await r.navigationPreload.enable();
  if (!navigator.serviceWorker.controller) await new Promise(done => navigator.serviceWorker.oncontrollerchange = done);
  ready = 'yes';
}).catch(e => ready = String(e));
</script>"#;

fn serve() -> (u16, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Seen::default();
    let log = seen.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let log = log.clone();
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
                let field = |name: &str| head.lines().skip(1).find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim().to_string())).unwrap_or_default();
                let short = path.split("&verifier=").next().unwrap().to_string();
                let host = field("host").split(':').next().unwrap_or("").to_string();
                log.lock().unwrap().push(format!("{} {host}{short} site={} user={} referer={} cookie={}", head.split(' ').next().unwrap(),
                    field("sec-fetch-site"), field("sec-fetch-user"), field("referer"), field("cookie")));
                let other = if host == "localhost" { "127.0.0.1" } else { "localhost" };
                let (status, extra, kind, body) = match path.split('?').next().unwrap() {
                    // To the other site, `hops` times there and back.
                    "/auth" => {
                        let hops: u32 = path.split("hops=").nth(1).and_then(|s| s.split('&').next()).and_then(|s| s.parse().ok()).unwrap_or(1);
                        let to = match hops {
                            0 => format!("http://{host}:{port}/end"),
                            1 => format!("http://{other}:{port}/end"),
                            n => format!("http://{other}:{port}/auth?hops={}", n - 1),
                        };
                        ("302 Found", format!("Location: {to}\r\n"), "text/html", String::new())
                    }
                    "/file" => ("302 Found", format!("Location: http://{other}:{port}/saved\r\n"), "text/html", String::new()),
                    "/saved" => ("200 OK", "Content-Disposition: attachment; filename=saved.bin\r\n".into(), "application/octet-stream", "saved".into()),
                    "/loop" => ("302 Found", format!("Location: http://{other}:{port}/loop\r\n"), "text/html", String::new()),
                    "/sw.js" => {
                        let name = path.split('?').nth(1).unwrap_or("");
                        let code = WORKERS.iter().find(|w| w.0 == name).map_or("", |w| w.1);
                        ("200 OK", String::new(), "text/javascript", format!("oninstall = () => skipWaiting(); onactivate = e => e.waitUntil(clients.claim()); {code}"))
                    }
                    "/login" => {
                        let name = path.split('?').nth(1).unwrap_or("");
                        ("200 OK", "Set-Cookie: lax=1; SameSite=Lax\r\nSet-Cookie: strict=1; SameSite=Strict\r\n".into(), "text/html", LOGIN.replace("NAME", &format!("'{name}'")))
                    }
                    "/before" => ("200 OK", String::new(), "text/html", "<!doctype html><title>before</title>".into()),
                    // (`?own`: the page lets no other site into its frames.)
                    "/frame" => ("200 OK", if path.ends_with("?own") { "Content-Security-Policy: frame-src 'self'\r\n".into() } else { String::new() }, "text/html", "<!doctype html><title>frame</title><script>onmessage = e => { window.got = e.data; };</script><iframe src='/auth?hops=1'></iframe>".into()),
                    _ => ("200 OK", String::new(), "text/html", "<!doctype html><title>end</title><body>end<script>if (parent !== window) parent.postMessage(location.host, '*');</script>".into()),
                };
                let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            });
        }
    });
    (port, seen)
}

fn session(multiprocess: &str, script: &str) -> String {
    let dir = scratch_dir("sw-redirects");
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
    said
}

/// The ways a page goes to the address that redirects.
fn ways(url: &str) -> [(&'static str, String); 4] {
    [
        ("href", format!("location.href = '{url}'")),
        ("replace", format!("location.replace('{url}')")),
        ("refresh", format!("document.head.insertAdjacentHTML('beforeend', '<meta http-equiv=refresh content=\"0;url={url}\">')")),
        ("form", "(() => { const f = document.createElement('form'); f.action = '/auth'; f.innerHTML = '<input name=hops value=1><input name=verifier value=v>'; document.body.append(f); f.submit(); })()".into()),
    ]
}

/// Sign in at `name`'s kind of site and go on to the other site by every way:
/// what the last request of each looked like.
fn arrivals(multiprocess: &str, name: &str) -> Vec<String> {
    let (port, seen) = serve();
    let (own, other) = (format!("http://127.0.0.1:{port}"), format!("http://localhost:{port}"));
    let long = format!("{own}/auth?hops=1&verifier={}", "v".repeat(9000));
    let mut script = format!("open {other}/login?none\nwait-load 20\n");
    for (way, code) in ways(&long) {
        script += &format!("open {own}/before\nwait-load 20\nopen {own}/login?{name}\nwait-load 20\nwait-eval window.ready yes\neval void ({code})\nwait-eval document.title end\nexpect-url {other}/end\n");
        // One entry: Back is the sign-in page, or what came before it.
        script += &format!("back\nwait-eval document.title {}\n", if matches!(way, "replace" | "refresh") { "before" } else { "login" });
    }
    session(multiprocess, &script);
    let seen = seen.lock().unwrap();
    seen.iter().filter(|line| line.contains("localhost/end ")).map(|line| line.replace(&port.to_string(), "PORT")).collect()
}

/// With a worker the tab arrives as it does without one: the same address and
/// history, and a request that tells the same about who asked.
fn like_without_a_worker(multiprocess: &str) {
    let plain = arrivals(multiprocess, "none");
    assert!(plain.len() >= 4, "{plain:?}");
    assert!(plain[0].contains("site=cross-site") && plain[0].contains("lax=1") && !plain[0].contains("strict=1"), "{plain:?}");
    for (name, _) in WORKERS {
        assert_eq!(arrivals(multiprocess, name), plain, "{name}");
    }
}

#[test]
fn a_worker_may_redirect_the_tab_to_another_site() {
    like_without_a_worker("0");
}

#[test]
fn a_worker_may_redirect_the_tab_to_another_sites_process() {
    like_without_a_worker("1");
}

/// Workers on both sites, a chain that crosses between them, one that never
/// ends, a redirect of the same site, and a download at the end.
fn chains(multiprocess: &str) {
    let (port, seen) = serve();
    let (one, two) = (format!("http://127.0.0.1:{port}"), format!("http://localhost:{port}"));
    let login = |at: &str| format!("open {at}/login?pass\nwait-load 20\nwait-eval window.ready yes\n");
    let said = session(multiprocess, &[
        login(&two), login(&one),
        format!("eval void (location.href = '/auth?hops=6')\nwait-eval document.title end\nexpect-url {one}/end\n"),
        login(&one),
        format!("eval void (location.href = '/auth?hops=0')\nwait-eval document.title end\nexpect-url {one}/end\n"),
        login(&one),
        "eval void (location.href = '/file')\nwait 3\n".into(),
        login(&one),
        "eval void (location.href = '/loop')\nwait 5\ntabs\n".into(),
    ].concat());
    let seen = seen.lock().unwrap();
    assert_eq!(seen.iter().filter(|line| line.contains("/saved ")).count(), 1, "{seen:?}\n{said}");
    let turns = seen.iter().filter(|line| line.contains("/loop ")).count();
    assert!((10..=60).contains(&turns), "{turns} turns\n{said}");
}

#[test]
fn a_chain_of_workers_crosses_sites_and_ends() {
    chains("0");
}

#[test]
fn a_chain_of_workers_crosses_processes_and_ends() {
    chains("1");
}

/// The same for a frame of the page.
fn frame(multiprocess: &str) {
    let (port, _) = serve();
    let own = format!("http://127.0.0.1:{port}");
    session(multiprocess, &format!("open {own}/login?pass\nwait-load 20\nwait-eval window.ready yes\nopen {own}/frame\nwait-load 20\nwait-eval window.got localhost:{port}\n"));
}

/// The page's policy holds for the address a worker redirects its frame to.
#[test]
fn a_worker_cannot_redirect_a_frame_past_the_pages_policy() {
    for name in ["none", "pass"] {
        let (port, seen) = serve();
        let own = format!("http://127.0.0.1:{port}");
        session("1", &format!("open {own}/login?{name}\nwait-load 20\nwait-eval window.ready yes\nopen {own}/frame?own\nwait-load 20\nwait 3\nexpect-eval String(window.got) undefined\n"));
        let seen = seen.lock().unwrap();
        assert!(seen.iter().any(|line| line.contains("/auth?hops=1 ")) && !seen.iter().any(|line| line.contains("/end ")), "{name}: {seen:?}");
    }
}

#[test]
fn a_worker_may_redirect_a_frame_to_another_site() {
    frame("0");
}

#[test]
fn a_worker_may_redirect_a_frame_to_another_sites_process() {
    frame("1");
}
