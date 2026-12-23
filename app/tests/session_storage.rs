//! `sessionStorage` lasts as long as its tab: it is still there after every
//! way a tab goes to another document, with one process and with renderer
//! processes. Loopback only.
#![cfg(any(target_os = "linux", target_os = "macos", windows))]

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

#[path = "support/scratch.rs"]
mod scratch;
use scratch::scratch_dir;

/// Every page notes what the area holds when its first script runs.
const PAGE: &str = "<!doctype html><title>p</title><script>window.atLoad = sessionStorage.getItem('k');</script>\
<a id=link href='/p?link'>l</a><form id=form method=post action='/p?post'><input name=x value=1></form>";

/// Two origins of this server: `127.0.0.1` and `localhost` are different sites.
fn serve() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let (mut first, mut line, mut length) = (String::new(), String::new(), 0);
                if reader.read_line(&mut first).is_err() { return; }
                while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
                    if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") { length = n.trim().parse().unwrap_or(0); }
                    line.clear();
                }
                let _ = std::io::copy(&mut reader.take(length), &mut std::io::sink());
                let target = first.split_whitespace().nth(1).unwrap_or("/");
                let redirect = match target {
                    "/hop" => Some(format!("http://localhost:{port}/back")),
                    "/back" => Some(format!("http://127.0.0.1:{port}/p?redirected")),
                    _ => None,
                };
                let body = match target {
                    // Writes only while it is being left, to an area it never read.
                    "/leave" => "<!doctype html><title>leave</title><script>\
addEventListener('pagehide', () => sessionStorage.setItem('hidden', 'h'));\
addEventListener('unload', () => sessionStorage.setItem('unloaded', 'u'));</script>".to_string(),
                    "/away" => format!("<!doctype html><title>away</title><script>window.seen = String(sessionStorage.getItem('k')); \
sessionStorage.setItem('k', 'other'); setTimeout(() => location.href = 'http://127.0.0.1:{port}/p?returned', 1500)</script>"),
                    _ => PAGE.to_string(),
                };
                let head = match redirect {
                    Some(to) => format!("302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\n"),
                    None => format!("200 OK\r\nContent-Type: text/html\r\nCache-Control: no-store\r\nContent-Length: {}\r\n", body.len()),
                };
                let _ = write!(stream, "HTTP/1.1 {head}Connection: close\r\n\r\n");
                if head.starts_with("200") { let _ = stream.write_all(body.as_bytes()); }
            });
        }
    });
    port
}

fn session(multiprocess: &str, script: &str) {
    session_in(&scratch_dir("session-storage").0, multiprocess, script);
}

/// A session with the profile under `dir`.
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

/// The tab has arrived at the document whose query is `query`, and that
/// document found the value from its first script on.
fn arrived(query: &str) -> String {
    format!("wait-eval location.search ?{query}\nwait-load 20\n\
expect-eval String(window.atLoad) v\n\
expect-eval String(sessionStorage.getItem('k')) v\n")
}

fn kept_across_navigations(multiprocess: &str) {
    let port = serve();
    let mut script = format!("open http://127.0.0.1:{port}/p?start\nwait-load 20\n\
expect-eval (sessionStorage.setItem('k','v'),sessionStorage.getItem('k')) v\n");
    let mut go = |action: &str, query: &str| {
        script.push_str(&format!("eval setTimeout(()=>{{{action}}},0)\n{}", arrived(query)));
    };
    go("document.getElementById('link').click()", "link");
    go("document.getElementById('form').submit()", "post");
    go("location.href='/p?assigned'", "assigned");
    go("location.replace('/p?replaced')", "replaced");
    go("location.href='/hop'", "redirected");
    go("location.href='/p?second'", "second");
    go("history.back()", "redirected");
    // The browser's own forward button.
    script.push_str(&format!("forward\n{}", arrived("second")));
    // A reload keeps the query, so tell the new document by a lost global.
    script.push_str("eval window.old = 1\neval setTimeout(()=>location.reload(),0)\nwait-eval String(window.old) undefined\n");
    script.push_str(&arrived("second"));
    script.push_str(&format!("open http://127.0.0.1:{port}/p?typed\n{}", arrived("typed")));
    // A page of another site finds nothing of this origin's, and what it
    // stores for itself stays apart.
    script.push_str(&format!("open http://localhost:{port}/away\nwait-eval String(window.seen) null\n{}", arrived("returned")));
    script.push_str(&format!("open http://localhost:{port}/p?again\nwait-eval location.search ?again\nwait-load 20\n\
expect-eval String(sessionStorage.getItem('k')) other\n"));
    session(multiprocess, &script);
}

#[test]
fn a_tab_keeps_session_storage_across_navigations() {
    kept_across_navigations("0");
}

#[test]
fn a_tab_keeps_session_storage_across_navigations_between_renderers() {
    kept_across_navigations("1");
}

/// A tab opened from the browser starts its own session.
fn not_shared_between_tabs(multiprocess: &str) {
    let port = serve();
    session(multiprocess, &format!("open http://127.0.0.1:{port}/p?start\nwait-load 20\n\
expect-eval (sessionStorage.setItem('k','v'),sessionStorage.getItem('k')) v\n\
newtab http://127.0.0.1:{port}/p?other\nwait-eval location.search ?other\nwait-load 20\n\
expect-eval String(sessionStorage.getItem('k')) null\n\
expect-eval (sessionStorage.setItem('k','second'),sessionStorage.getItem('k')) second\n\
tab 0\nwait-eval location.search ?start\n\
expect-eval sessionStorage.getItem('k') v\n\
open http://127.0.0.1:{port}/p?later\n{}", arrived("later")));
}

#[test]
fn another_tab_has_its_own_session_storage() {
    not_shared_between_tabs("0");
}

#[test]
fn another_tab_has_its_own_session_storage_in_renderers() {
    not_shared_between_tabs("1");
}

/// A window the page opens with an opener starts with a copy of its area; one
/// without starts empty.
fn copied_to_windows_with_an_opener(multiprocess: &str) {
    let port = serve();
    let set = "expect-eval (sessionStorage.setItem('k','v'),sessionStorage.getItem('k')) v\n";
    // The copy is taken when `open` returns: the opener's next write stays.
    let mut script = format!("open http://127.0.0.1:{port}/p?start\nwait-load 20\n{set}\
eval setTimeout(()=>{{window.open('/p?popup','named');sessionStorage.setItem('k','after')}},0)\nwait-tabs 2\ntab 1\n{}", arrived("popup"));
    script.push_str(&format!("expect-eval (sessionStorage.setItem('k','own'),sessionStorage.getItem('k')) own\n\
tab 0\nexpect-eval sessionStorage.getItem('k') after\n\
eval setTimeout(()=>{{window.open('/p?again','named')}},0)\nwait-eval location.search ?start\ntab 1\n\
wait-eval location.search ?again\nwait-load 20\nexpect-eval sessionStorage.getItem('k') own\n"));
    // noopener, and a `_blank` link without rel=opener. The new tab is the one shown.
    script.push_str("tab 0\neval setTimeout(()=>{window.open('/p?alone','_blank','noopener')},0)\n\
wait-tabs 3\nwait-eval location.search ?alone\nwait-load 20\nexpect-eval String(window.atLoad) null\n");
    // A real click: the new tab goes next to this one, behind it.
    script.push_str("tab 0\neval document.body.insertAdjacentHTML('afterbegin','<a href=\"/p?blank\" target=_blank style=\"position:fixed;left:0;top:0;width:300px;height:200px\">b</a>')\n\
wait-eval document.elementFromPoint(50,50).target _blank\nclick 50 50\nwait-tabs 4\ntab 1\nwait-eval location.search ?blank\nwait-load 20\nexpect-eval String(window.atLoad) null\n");
    session(multiprocess, &script);
}

#[test]
fn a_popup_copies_the_openers_session_storage() {
    copied_to_windows_with_an_opener("0");
}

#[test]
fn a_popup_copies_the_openers_session_storage_in_renderers() {
    copied_to_windows_with_an_opener("1");
}

/// A duplicate starts with a copy; a closed tab's area is gone, so reopening
/// it starts empty. Nothing of an area is written under the profile.
fn duplicated_closed_and_reopened(multiprocess: &str) {
    let port = serve();
    let scratch = scratch_dir("session-storage-tabs");
    session_in(&scratch.0, multiprocess, &format!("open http://127.0.0.1:{port}/p?start\nwait-load 20\n\
expect-eval (sessionStorage.setItem('k','v'),sessionStorage.setItem('secret','only-in-memory-7f3a'),sessionStorage.getItem('k')) v\n\
duplicate-tab\nexpect-tabs 2\nwait-eval location.search ?start\nwait-load 20\n\
expect-eval String(window.atLoad) v\n\
expect-eval (sessionStorage.setItem('k','copy'),sessionStorage.getItem('k')) copy\n\
tab 0\nexpect-eval sessionStorage.getItem('k') v\n\
tab 1\nclose-tab\nreopen-tab\nexpect-tabs 2\nwait-eval location.search ?start\nwait-load 20\n\
expect-eval String(window.atLoad) null\n"));
    let mut left = vec![scratch.0.join("profile")];
    while let Some(path) = left.pop() {
        if path.is_dir() {
            left.extend(fs::read_dir(&path).unwrap().map(|entry| entry.unwrap().path()));
        } else if let Ok(bytes) = fs::read(&path) {
            assert!(!bytes.windows(19).any(|w| w == b"only-in-memory-7f3a"), "{} holds session storage", path.display());
        }
    }
}

/// What a document stores while it is being left is there when the tab comes
/// back, also when another site took its renderer's place.
fn kept_while_leaving(multiprocess: &str) {
    let port = serve();
    session(multiprocess, &format!("open http://127.0.0.1:{port}/leave\nwait-load 20\n\
open http://localhost:{port}/p?other\nwait-eval location.search ?other\nwait-load 20\n\
open http://127.0.0.1:{port}/p?back\nwait-eval location.search ?back\nwait-load 20\n\
wait-eval String(sessionStorage.getItem('hidden')) h\n\
wait-eval String(sessionStorage.getItem('unloaded')) u\n"));
}

#[test]
fn what_a_page_stores_while_leaving_is_kept() {
    kept_while_leaving("0");
}

#[test]
fn what_a_page_stores_while_leaving_is_kept_across_renderers() {
    kept_while_leaving("1");
}

#[test]
fn a_duplicate_copies_and_a_reopened_tab_starts_empty() {
    duplicated_closed_and_reopened("0");
}

#[test]
fn a_duplicate_copies_and_a_reopened_tab_starts_empty_in_renderers() {
    duplicated_closed_and_reopened("1");
}
