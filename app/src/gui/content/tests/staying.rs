//! The page stays until the answer to a navigation brings another document:
//! a download, 204 and 205 leave it as it was, and `pagehide` and `unload`
//! run when it is replaced, not when the request goes out.
use super::*;

const PAGE: &str = "<!doctype html><title>first</title><body><script>\
    localStorage.log = ''; window.beats = 0; setInterval(function () { beats++; }, 20);\
    for (const name of ['beforeunload', 'pagehide', 'unload'])\
        addEventListener(name, function () { localStorage.log += name[0]; });\
    </script></body>";

/// `/next` and `/late.js` are answered when the test says so.
fn serve_answers() -> (String, std::sync::mpsc::Sender<()>) {
    let (release, held) = std::sync::mpsc::channel::<()>();
    let held = Arc::new(std::sync::Mutex::new(held));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let held = held.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let (status, extra, body) = match req.split_whitespace().nth(1).unwrap_or("/") {
                    "/none" => ("204 No Content", "", ""),
                    "/reset" => ("205 Reset Content", "", ""),
                    "/file" => ("200 OK", "Content-Disposition: attachment; filename=staying.bin\r\n", "bytes"),
                    "/next" => {
                        let _ = held.lock().unwrap().recv();
                        ("200 OK", "", "<!doctype html><title>second</title>")
                    }
                    "/late.js" => {
                        let _ = held.lock().unwrap().recv();
                        ("200 OK", "", "document.title = 'scripted';")
                    }
                    "/scripts" => ("200 OK", "", "<!doctype html><title>waiting</title><body><script src=/late.js></script>"),
                    _ => ("200 OK", "", PAGE),
                };
                let _ = write!(s, "HTTP/1.1 {status}\r\nContent-Type: text/html\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            });
        }
    });
    (format!("http://{addr}"), release)
}

fn go(h: &ContentHandle, address: &str) {
    h.send(ToContent::Navigate { request: Request::get(url(address)), push_history: true });
}

fn eval(h: &ContentHandle, rx: &Received, src: &str) -> String {
    h.send(ToContent::Eval(src.into()));
    let (_, r) = wait_for(rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::EvalResult(_))).expect("eval");
    let FromContent::EvalResult(r) = r else { unreachable!() };
    r.trim().trim_matches(['\'', '"']).to_string()
}

#[test]
fn only_a_new_document_makes_the_page_leave() {
    let (base, release) = serve_answers();
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    go(&h, &format!("{base}/"));
    wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::Loading { load: 1, phase: None })).expect("loaded");
    for (n, path) in [(2, "/none"), (3, "/reset"), (4, "/file")] {
        go(&h, &format!("{base}{path}"));
        let (_, m) = wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::NoDocument { .. } | FromContent::Committed { .. })).expect("an end");
        assert!(matches!(m, FromContent::NoDocument { load } if load == n), "{path}: {m:?}");
        wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::Loading { load, phase: None } if *load == n)).expect("the line ends");
        assert_eq!(eval(&h, &rx, "document.title"), "first", "{path}");
    }
    assert_eq!(eval(&h, &rx, "localStorage.log"), "bbb");
    // While the next page is on its way, this one lives and has not been told.
    go(&h, &format!("{base}/next"));
    let before = eval_number(&h, &rx, "beats");
    std::thread::sleep(Duration::from_millis(200));
    assert!(eval_number(&h, &rx, "beats") > before, "the page stopped");
    assert_eq!(eval(&h, &rx, "localStorage.log"), "bbbb");
    release.send(()).unwrap();
    wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::Committed { load: 5, .. })).expect("the next page");
    assert_eq!(eval(&h, &rx, "localStorage.log"), "bbbbpu");
}

/// A navigation that brings nothing while the page still waits for its own
/// scripts does not cost it those.
#[test]
fn a_page_that_stays_finishes_its_load() {
    let (base, release) = serve_answers();
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    go(&h, &format!("{base}/scripts"));
    wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::Committed { .. })).expect("commit");
    go(&h, &format!("{base}/none"));
    wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::NoDocument { load: 2 })).expect("no document");
    release.send(()).unwrap();
    let (_, m) = wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::Title(_))).expect("its script runs");
    assert!(matches!(m, FromContent::Title(ref t) if t == "scripted"), "{m:?}");
    wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::Loading { load: 2, phase: None })).expect("loaded");
}
