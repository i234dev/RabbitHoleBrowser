//! What was typed in a page's form is back with its history entry, through the
//! real `App` and renderer processes.

use super::*;
use crate::gui::ipc::host::tests::TestHost;
use crate::gui::ipc::host::ProcessModel;
use std::io::{Read, Write};
use std::net::TcpListener;

/// One server, two sites (`127.0.0.1` and `localhost`). `/away` and `/moved`
/// hold the form once and then redirect: to the other site, and to `/form`.
fn serve() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let mut seen: Vec<String> = Vec::new();
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 { head.push(byte[0]); }
            let path = String::from_utf8_lossy(&head).split_whitespace().nth(1).unwrap_or_default().to_string();
            let again = seen.contains(&path);
            seen.push(path.clone());
            let to = match path.as_str() {
                "/away" if again => Some(format!("http://localhost:{port}/form")),
                "/moved" if again => Some("/form".to_string()),
                _ => None,
            };
            let body = match path.split('?').next().unwrap_or_default() {
                "/long" => format!("<!doctype html><title>long</title><a href=/other style='position:fixed;top:0'>same site</a> <a href=http://localhost:{port}/other style='position:fixed;top:40px'>away site</a>\
                     <div style=height:1000px></div><p id=mid>x</p><div style=height:3000px></div>"),
                "/other" => "<!doctype html><title>other</title>other".to_string(),
                "/favicon.ico" => String::new(),
                _ => format!("<!doctype html><title>form</title><input id=q name=q><input id=p type=password name=p>\
                     <input id=c type=checkbox name=c><a href=/other>same site</a> <a href=http://localhost:{port}/other>away site</a>\
                     <script>window.shown='';addEventListener('pageshow',()=>shown=document.getElementById('q').value)</script>"),
            };
            let _ = match to {
                Some(to) => write!(stream, "HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
                None => write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len()),
            };
        }
    });
    port
}

const Q: &str = "document.getElementById('q').value";

fn ok(s: &mut Session, script: &str) {
    assert_eq!(s.run_script(script), 0, "{script}");
}

/// Type into the field `id` as the user does.
fn type_in(s: &mut Session, id: &str, text: &str) {
    ok(s, &format!("eval document.getElementById('{id}').focus()\ntype {text}\nwait-eval document.getElementById('{id}').value {text}"));
}

fn held(s: &mut Session, what: &str) -> bool {
    let idx = s.app.active;
    let want = rabbithole_engine::SavedState::Text(what.into());
    s.pump_until(Duration::from_secs(20), |s| s.app.tabs[idx].forms.entries().iter().any(|e| e.2.iter().any(|c| c.state == want)))
}

#[test]
fn form_entries_come_back_with_their_history_entry() {
    let _host = TestHost::new(ProcessModel::Site, 12);
    let port = serve();
    let mut s = Session::new(None, false).unwrap();
    s.app.options = GuiOptions { private: false, new_window: false, from_page: None };
    let form = format!("http://127.0.0.1:{port}/form");
    let idx = s.app.active;

    ok(&mut s, &format!("open {form}\nwait-load 20"));
    type_in(&mut s, "q", "typed-7f3a");
    type_in(&mut s, "p", "secret-9b1c");
    ok(&mut s, "eval document.getElementById('c').click()");
    // Told while the page stays, and the password never.
    assert!(held(&mut s, "typed-7f3a"));
    let names = |s: &Session| s.app.tabs[s.app.active].forms.entries().iter()
        .flat_map(|e| e.2.iter().map(|c| c.name.clone())).collect::<Vec<_>>();
    assert!(!names(&s).contains(&"p".to_string()));

    // Another page of the site, and back; then one of another site.
    for (link, host) in [("same site", "127.0.0.1"), ("away site", "localhost")] {
        ok(&mut s, &format!("click-text {link}\nwait-eval location.href http://{host}:{port}/other\nback\nwait-eval {Q} typed-7f3a"));
        ok(&mut s, "expect-eval document.getElementById('c').checked true\nexpect-eval document.getElementById('p').value.length 0\nwait-eval window.shown typed-7f3a");
    }

    // Forward to it as well.
    ok(&mut s, &format!("open {form}?second\nwait-load 20"));
    type_in(&mut s, "q", "forward-2c4d");
    ok(&mut s, &format!("back\nwait-eval location.search.length 0\nwait-eval {Q} typed-7f3a\nforward\nwait-eval {Q} forward-2c4d\nback\nwait-eval {Q} typed-7f3a"));

    // The tab is discarded and loaded again.
    assert!(held(&mut s, "typed-7f3a"));
    s.app.discard_tab(idx);
    assert!(s.app.tabs[idx].content.is_none());
    s.app.wake_tab(idx, true);
    ok(&mut s, &format!("wait-load 20\nwait-eval {Q} typed-7f3a"));

    // None of it is written to disk.
    s.app.save_session();
    assert!(s.app.profile.session_path().exists());
    let mut left = vec![s.app.profile.dir.clone()];
    while let Some(path) = left.pop() {
        if path.is_dir() {
            left.extend(std::fs::read_dir(&path).unwrap().map(|entry| entry.unwrap().path()));
        } else if let Ok(bytes) = std::fs::read(&path) {
            for secret in ["typed-7f3a", "forward-2c4d", "secret-9b1c"] {
                assert!(!bytes.windows(secret.len()).any(|w| w == secret.as_bytes()), "{} holds it", path.display());
            }
        }
    }

    // A reload by the user starts over.
    ok(&mut s, &format!("reload\nwait-load 20\nwait 1\nexpect-eval {Q}.length 0"));

    // An entry whose address now leads elsewhere gives nothing to what comes.
    for (path, ends) in [("away", "localhost"), ("moved", "127.0.0.1")] {
        ok(&mut s, &format!("open http://127.0.0.1:{port}/{path}\nwait-load 20"));
        type_in(&mut s, "q", "kept-5e6f");
        ok(&mut s, &format!("click-text same site\nwait-eval location.pathname /other\nback\nwait-eval location.href http://{ends}:{port}/form\nwait-load 20\nexpect-eval {Q}.length 0"));
        assert!(!held_now(&s, "kept-5e6f"), "{path}");
    }

    // Clearing browsing data takes what is held.
    type_in(&mut s, "q", "cleared-8a1b");
    assert!(held(&mut s, "cleared-8a1b"));
    s.app.clear_profile_storage(None).unwrap();
    assert!(s.app.tabs.iter().all(|t| t.forms.entries().is_empty()));
    assert_eq!(s.stats.crashes, 0);
    s.finish();
}

fn held_now(s: &Session, what: &str) -> bool {
    let want = rabbithole_engine::SavedState::Text(what.into());
    s.app.tabs.iter().any(|t| t.forms.entries().iter().any(|e| e.2.iter().any(|c| c.state == want)))
}

#[test]
fn a_page_is_scrolled_to_where_it_was_when_its_entry_is_shown_again() {
    let _host = TestHost::new(ProcessModel::Site, 12);
    let port = serve();
    let mut s = Session::new(None, false).unwrap();
    s.app.options = GuiOptions { private: false, new_window: false, from_page: None };
    let long = format!("http://127.0.0.1:{port}/long");
    let there = "wait-eval scrollY 700";
    let leave = |link: &str, host: &str| format!("click-text {link}\nwait-eval location.href http://{host}:{port}/other\nwait-eval scrollY 0\nback\nwait-eval location.pathname /long\n");
    let to = |y: u32| format!("eval scrollTo(0,{y})\nwait-eval scrollY {y}\nwait 0.3\n");
    ok(&mut s, &format!("open {long}\nwait-load 20\n{}", to(700)));
    // From a page of the site, from one of another, and forward to it.
    ok(&mut s, &(leave("same site", "127.0.0.1") + there));
    ok(&mut s, &(leave("away site", "localhost") + there));
    ok(&mut s, &format!("open {long}?second\nwait-load 20\nwait-eval scrollY 0\n{}back\nwait-eval location.search.length 0\n{there}\nforward\nwait-eval location.search ?second\nwait-eval scrollY 1500", to(1500)));
    ok(&mut s, "reload\nwait 1\nwait-load 20\nwait-eval scrollY 1500");
    // The place, not the fragment of the address.
    ok(&mut s, &format!("open {long}#mid\nwait-load 20\nwait-eval scrollY>900 true\n{}{}{there}", to(700), leave("same site", "127.0.0.1")));
    // A new visit starts at the top.
    ok(&mut s, &format!("open {long}\nwait-load 20\nwait 1\nexpect-eval scrollY 0"));
    assert_eq!(s.stats.crashes, 0);
    s.finish();
}
