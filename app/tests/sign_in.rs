//! Signing in through other sites: an application sends the user to an access
//! page, that one to a provider, and the way leads back over the same sites to
//! the application and its session. With and without service workers, by every
//! kind of navigation. Loopback only. scripts/check-sign-in.py runs the same
//! pages in a built browser and on a phone.
#![cfg(any(target_os = "linux", target_os = "macos", windows))]

use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::ops::Range;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[path = "support/scratch.rs"]
mod scratch;
use scratch::scratch_dir;

const PAGES: &str = include_str!("support/sign_in.html");
const VERIFIER: usize = 8600;

struct Case {
    worker: &'static str,
    login: &'static str,
    code: u16,
    nav: &'static str,
    open: &'static str,
}

/// The cases, the ones in the same tab first; check-sign-in.py has the same.
fn cases() -> Vec<Case> {
    let mut all = Vec::new();
    for open in ["same", "popup"] {
        for worker in ["none", "id", "both", "app"] {
            for login in ["post", "get"] {
                for code in [302, 303, 307] {
                    for nav in ["script", "form", "link"] {
                        if open == "same" || code == 302 {
                            all.push(Case { worker, login, code, nav, open });
                        }
                    }
                }
            }
        }
    }
    all
}

struct Log {
    lines: Vec<String>,
    last: Instant,
    /// Cases that ended with the application's session.
    signed_in: Vec<usize>,
    failed: Option<String>,
    finished: bool,
}

struct Reply {
    status: u16,
    location: Option<String>,
    cookies: Vec<String>,
    body: String,
}

fn answer(host: &str, port: u16, target: &str, cookies: &str, body: &str, end: usize, log: &Mutex<Log>) -> Reply {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let field = |name: &str| query.split('&').find_map(|p| p.strip_prefix(name)?.strip_prefix('=')).unwrap_or("").to_string();
    let n: usize = field("c").parse().unwrap_or(0);
    let has = |name: &str| cookies.split("; ").any(|c| c == format!("{name}={n}"));
    let cases = cases();
    let case = &cases[n.min(cases.len() - 1)];
    let at = |host: &str, path: &str| format!("http://{host}.localhost:{port}{path}");
    let ok = |body: String| Reply { status: 200, location: None, cookies: Vec::new(), body };
    let page = |name: &str, problem: &str| {
        let next = if n + 1 < end { format!("/start?c={}", n + 1) } else { "/finished".into() };
        let facts = format!("{{n:{n},worker:'{}',login:'{}',code:{},nav:'{}',open:'{}',page:'{name}',next:'{next}',problem:'{problem}'}}", case.worker, case.login, case.code, case.nav, case.open);
        ok(PAGES.replacen("<script>", &format!("<script>const CASE = {facts};"), 1))
    };
    let to = |status: u16, location: String, cookies: &[String]| Reply { status, location: Some(location), cookies: cookies.to_vec(), body: String::new() };
    let refuse = |why: &str| {
        log.lock().unwrap().failed.get_or_insert(format!("case {n} at {host}{path}: {why}"));
        page("problem", why)
    };
    match (host, path) {
        (_, "/sw.js") => ok("oninstall = () => skipWaiting(); onactivate = e => e.waitUntil(clients.claim());\nonfetch = e => { if (e.request.mode === 'navigate') e.respondWith(fetch(e.request)); };".into()),
        ("app", "/start") => Reply { cookies: vec![format!("state={n}; Path=/; SameSite=Lax")], ..page("start", "") },
        ("app", "/press") => ok(String::new()),
        ("app", "/session-of") => ok(if has("session") { "yes" } else { "no" }.into()),
        ("app", "/finished") => {
            log.lock().unwrap().finished = true;
            page("finished", "")
        }
        ("access", "/enter") => to(302, at("id", &format!("/auth?c={n}")), &[format!("way={n}; Path=/; Domain=access.localhost; SameSite=Lax")]),
        ("id", "/auth") if field("verifier").is_empty() => to(302, format!("/login?c={n}"), &[format!("pending={n}; Path=/; SameSite=Lax")]),
        ("id", "/login") => page("login", ""),
        ("id", "/check") if !has("pending") => refuse("the cookie of the first visit is missing"),
        ("id", "/check") if case.login == "post" && body != "user=local" => refuse("the form came without its body"),
        ("id", "/check") => to(case.code, format!("/verified?c={n}"), &[format!("known={n}; Path=/; HttpOnly; SameSite=Lax")]),
        // (307 repeats the form, 302 and 303 do not.)
        ("id", "/verified") if (case.login == "post" && case.code == 307) != (body == "user=local") => refuse("the redirect of the form lost or kept its body"),
        ("id", "/verified") => page("verified", ""),
        ("id", "/auth") if !has("known") => refuse("the provider does not know the user any more"),
        ("id", "/auth") if field("verifier").len() != VERIFIER => refuse("the verifier is cut"),
        ("id", "/auth") => to(case.code, at("access", &format!("/back?c={n}&code=ok-{n}")), &[]),
        ("access", "/back") if !has("way") => refuse("the access page has lost its cookie"),
        ("access", "/back") => to(case.code, at("team.access", &format!("/on?{query}")), &[]),
        ("team.access", "/on") if !has("way") => refuse("the cookie of the domain is missing"),
        ("team.access", "/on") => to(302, at("app", &format!("/callback?{query}")), &[]),
        ("app", "/callback") if !has("state") || field("code") != format!("ok-{n}") => refuse("not the sign-in that was begun"),
        ("app", "/callback") => to(302, format!("/done?c={n}"), &[format!("session={n}; Path=/; HttpOnly; SameSite=Lax"), format!("shown={n}; Path=/")]),
        ("app", "/done") if !has("session") => refuse("the application has no session"),
        ("app", "/done") => {
            log.lock().unwrap().signed_in.push(n);
            page("done", "")
        }
        _ => Reply { status: 404, ..ok(String::new()) },
    }
}

fn serve(end: usize) -> (u16, Arc<Mutex<Log>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let log = Arc::new(Mutex::new(Log { lines: Vec::new(), last: Instant::now(), signed_in: Vec::new(), failed: None, finished: false }));
    let shared = log.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { break };
            let log = shared.clone();
            thread::spawn(move || one(stream, port, end, &log));
        }
    });
    (port, log)
}

fn one(mut stream: TcpStream, port: u16, end: usize, log: &Mutex<Log>) {
    let mut got = Vec::new();
    let mut chunk = [0u8; 16384];
    let (head, mut body) = loop {
        if let Some(i) = got.windows(4).position(|w| w == b"\r\n\r\n") {
            break (String::from_utf8_lossy(&got[..i]).into_owned(), got[i + 4..].to_vec());
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => got.extend_from_slice(&chunk[..n]),
        }
    };
    let field = |name: &str| head.lines().skip(1).find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim().to_string())).unwrap_or_default();
    let length: usize = field("content-length").parse().unwrap_or(0);
    while body.len() < length {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => body.extend_from_slice(&chunk[..n]),
        }
    }
    let target = head.split(' ').nth(1).unwrap_or("/").to_string();
    let host = field("host").split(':').next().unwrap_or("").trim_end_matches(".localhost").to_string();
    if !target.starts_with("/session-of") {
        let mut log = log.lock().unwrap();
        log.last = Instant::now();
        let short: String = target.chars().take(60).collect();
        log.lines.push(format!("{} {host} {short} cookies=[{}]", head.split(' ').next().unwrap(), field("cookie")));
    }
    let reply = answer(&host, port, &target, &field("cookie"), &String::from_utf8_lossy(&body), end, log);
    let kind = if target == "/sw.js" { "text/javascript" } else { "text/html" };
    let mut extra: String = reply.cookies.iter().map(|c| format!("Set-Cookie: {c}\r\n")).collect();
    if let Some(location) = reply.location {
        extra += &format!("Location: {location}\r\n");
    }
    let _ = write!(stream, "HTTP/1.1 {} X\r\nContent-Type: {kind}\r\nCache-Control: no-store\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{}", reply.status, reply.body.len(), reply.body);
}

/// The server decides: every case must reach the application with its session.
fn sign_in(multiprocess: &str, range: Range<usize>, popups: bool) {
    let (port, log) = serve(range.end);
    let dir = scratch_dir("sign-in");
    let dir = &dir.0;
    let (file, out) = (dir.join("script"), dir.join("out"));
    let mut script = format!("open http://app.localhost:{port}/start?c={}\n", range.start);
    if popups {
        for n in range.clone() {
            script += &format!("wait-eval document.title press-{n}\nclick 60 60\n");
        }
    }
    script += "wait 600\n";
    fs::write(&file, script).unwrap();
    let output = File::create(&out).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_rabbithole"))
        .arg("ui-session").arg(&file)
        .env("RH_MULTIPROCESS", multiprocess)
        .env("RH_PROCESS_MODEL", "site")
        .env("RH_DISK_CACHE", "0")
        .env("RABBITHOLE_PROFILE", dir.join("profile"))
        .env("TMPDIR", dir).env("TEMP", dir).env("TMP", dir)
        .stdin(Stdio::null()).stdout(output.try_clone().unwrap()).stderr(output)
        .spawn().unwrap();
    let stopped = loop {
        thread::sleep(Duration::from_millis(50));
        let log = log.lock().unwrap();
        if log.finished || log.failed.is_some() {
            break None;
        }
        if log.last.elapsed() > Duration::from_secs(45) {
            break Some("nothing more came");
        }
        if child.try_wait().unwrap().is_some() {
            break Some("the browser ended");
        }
    };
    let _ = child.kill();
    let _ = child.wait();
    let log = log.lock().unwrap();
    let said = fs::read_to_string(&out).unwrap_or_default();
    let tail = |lines: Vec<&str>| lines[lines.len().saturating_sub(25)..].join("\n");
    assert!(stopped.is_none() && log.failed.is_none(), "RH_MULTIPROCESS={multiprocess}: {stopped:?} {:?}\n{}\n{}", log.failed, tail(log.lines.iter().map(String::as_str).collect()), tail(said.lines().collect()));
    assert_eq!(log.signed_in, range.collect::<Vec<_>>());
}

fn same_tab() -> Range<usize> {
    0..cases().iter().filter(|c| c.open == "same").count()
}

fn in_popups() -> Range<usize> {
    same_tab().end..cases().len()
}

#[test]
fn sign_in_in_one_process() {
    sign_in("0", same_tab(), false);
}

#[test]
fn sign_in_with_a_process_per_site() {
    sign_in("1", same_tab(), false);
}

#[test]
fn sign_in_in_a_popup_in_one_process() {
    sign_in("0", in_popups(), true);
}

#[test]
fn sign_in_in_a_popup_with_a_process_per_site() {
    sign_in("1", in_popups(), true);
}
