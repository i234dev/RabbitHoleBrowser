//! Only local documents, and those inheriting from one, use `file:` URLs.

use std::time::{Duration, Instant};

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

const VIEWPORT: Viewport = Viewport { width: 400.0, height: 300.0 };

struct Dir(std::path::PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn files(name: &str) -> (Dir, String) {
    let dir = std::env::temp_dir().join(format!("rh-engine-local-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), "SECRET").unwrap();
    std::fs::write(dir.join("a.css"), "#p{width:123px}").unwrap();
    std::fs::write(dir.join("a.js"), "window.fromScript=1;").unwrap();
    std::fs::write(dir.join("a.svg"), "<svg xmlns='http://www.w3.org/2000/svg' width='7' height='7'/>").unwrap();
    let path = dir.to_str().unwrap().replace('\\', "/");
    let url = format!("file://{}{path}", if path.starts_with('/') { "" } else { "/" });
    (Dir(dir), url)
}

fn url(s: &str) -> Url {
    Url::parse(s).unwrap()
}

fn run(engine: &mut Engine, page: &mut Page) {
    let until = Instant::now() + Duration::from_millis(700);
    while Instant::now() < until {
        engine.tick(page);
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The page and its srcdoc frame each try the files. The frame reports by
/// message: a `file:` page's origin is opaque, so it cannot look inside.
fn document(files: &str) -> String {
    format!(
        "<!doctype html><link rel=stylesheet href='{files}/a.css'><div id=p>x</div><img id=i src='{files}/a.svg'>\
         <script src='{files}/a.js'></script><script>var frame='';addEventListener('message',function(e){{frame=e.data}})</script>\
         <iframe width=20 height=20 srcdoc=\"<link rel=stylesheet href='{files}/a.css'><div id=p>y</div><img id=i src='{files}/a.svg'>\
         <script>onload=function(){{parent.postMessage([getComputedStyle(p).width==='123px',i.naturalWidth===7].join(),'*')}}</script>\"></iframe>"
    )
}

const PROBE: &str = "(function(f){function xhr(){try{var x=new XMLHttpRequest();x.open('GET',f+'/a.txt',false);x.send();return x.responseText}catch(e){return 'no'}}\
return [getComputedStyle(p).width==='123px', window.fromScript===1, document.getElementById('i').naturalWidth===7, xhr()==='SECRET', frame].join()})";

fn engine() -> Engine {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    engine
}

#[test]
fn only_a_local_document_uses_local_resources() {
    let (_dir, files) = files("load");
    let mut engine = engine();
    // The local document first: what it leaves in the shared caches is not
    // for the web page that follows.
    for (base, want) in [(format!("{files}/page.html"), "true"), ("http://example.test/".to_string(), "false")] {
        let mut page = engine.load_html(&document(&files), url(&base), VIEWPORT);
        run(&mut engine, &mut page);
        let got = engine.eval_in_page(&mut page, &format!("{PROBE}('{files}')"));
        let got = got.trim_matches(['"', '\'']);
        assert_eq!(got, [want; 6].join(","), "{base}: stylesheet, script, image, XHR, srcdoc stylesheet and image");
    }
}

#[test]
fn only_a_local_document_navigates_to_local_files() {
    let (_dir, files) = files("navigate");
    let target = format!("{files}/a.txt");
    let cases = [
        format!("<script>location='{target}'</script>"),
        format!("<script>location.replace('{target}')</script>"),
        format!("<a id=a href='{target}'>x</a><script>a.click()</script>"),
        format!("<meta http-equiv=refresh content='0;url={target}'>"),
        format!("<form id=f action='{target}'></form><script>f.submit()</script>"),
    ];
    for case in cases {
        for (base, allowed) in [("http://example.test/".to_string(), false), ("data:text/html,".to_string(), false), (format!("{files}/page.html"), true)] {
            let mut engine = engine();
            let mut page = engine.load_html(&format!("<!doctype html><head>{case}"), url(&base), VIEWPORT);
            let mut navigation = engine.take_page_navigation(&mut page);
            let until = Instant::now() + Duration::from_millis(500);
            while navigation.is_none() && Instant::now() < until {
                navigation = engine.tick(&mut page).navigation.or_else(|| engine.take_page_navigation(&mut page));
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(navigation.is_some(), allowed, "{base} {case}");
            let refused = page.take_console().iter().any(|(_, text)| text.starts_with("Not allowed to load local resource: file:"));
            assert_eq!(refused, !allowed, "{base} {case}");
        }
    }
}

#[test]
fn sheets_added_after_load_stay_local_only_without_a_referrer() {
    let (dir, files) = files("late");
    std::fs::write(dir.0.join("late.css"), "#q{width:321px}").unwrap();
    std::fs::write(dir.0.join("imported.css"), "#r{width:213px}").unwrap();
    let html = format!(
        "<!doctype html><head><meta name=referrer content=no-referrer></head><div id=q>q</div><div id=r>r</div><script>setTimeout(function(){{\
         var l=document.createElement('link');l.rel='stylesheet';l.referrerPolicy='no-referrer';l.href='{files}/late.css';document.head.appendChild(l);\
         var s=document.createElement('style');s.textContent='@import url(\"{files}/imported.css\");';document.head.appendChild(s)}},50)</script>"
    );
    for (base, want) in [(format!("{files}/page.html"), "true,true"), ("http://example.test/".to_string(), "false,false")] {
        let mut engine = engine();
        let mut page = engine.load_html(&html, url(&base), VIEWPORT);
        run(&mut engine, &mut page);
        let got = engine.eval_in_page(&mut page, "[getComputedStyle(q).width==='321px',getComputedStyle(r).width==='213px'].join()");
        assert_eq!(got.trim_matches(['"', '\'']), want, "{base}");
    }
}

const CONTEXTS: [&str; 4] = ["page", "srcdoc", "sandboxed", "blank"];
const KINDS: [&str; 3] = ["async", "defer", "module"];

/// Answers every script of the matrix, with permission for any origin.
fn serve_scripts() -> String {
    use std::io::{BufRead, BufReader, Write};
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", server.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in server.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                continue;
            }
            let name = line.split_whitespace().nth(1).unwrap_or_default().trim_start_matches('/').trim_end_matches(".js").to_string();
            loop {
                let mut h = String::new();
                if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                    break;
                }
            }
            let body = script_body(&name);
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/javascript\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    origin
}

fn script_body(name: &str) -> String {
    format!("parent.postMessage('{name}','*')")
}

/// Parser-inserted scripts of every kind, in the page and its local frames.
fn scripts_document(from: &str) -> String {
    let tags = |context: &str| {
        format!(
            "<script async src='{from}/{context}-async.js'></script><script defer src='{from}/{context}-defer.js'></script>\
             <script type=module src='{from}/{context}-module.js'></script>"
        )
    };
    format!(
        "<!doctype html><script>var got=[];addEventListener('message',function(e){{got.push(e.data)}})</script>{}\
         <iframe width=20 height=20 srcdoc=\"{}\"></iframe><iframe width=20 height=20 sandbox=allow-scripts srcdoc=\"{}\"></iframe>\
         <iframe id=b width=20 height=20></iframe>\
         <script>var d=document.getElementById('b').contentDocument;d.open();d.write(\"{}\".replace(/script>/g,'scr'+'ipt>'));d.close()</script>",
        tags("page"),
        tags("srcdoc"),
        tags("sandboxed"),
        tags("blank").replace("</script>", "<\\/script>"),
    )
}

#[test]
fn parser_scripts_of_local_frames_stay_local() {
    let (dir, files) = files("scripts");
    for context in CONTEXTS {
        for kind in KINDS {
            let name = format!("{context}-{kind}");
            std::fs::write(dir.0.join(format!("{name}.js")), script_body(&name)).unwrap();
        }
    }
    let http = serve_scripts();
    let page = format!("{files}/page.html");
    let web = "http://example.test/".to_string();
    let mut wrong = Vec::new();
    for (base, from) in [(&web, &http), (&web, &files), (&page, &files)] {
        let mut engine = engine();
        let mut page = engine.load_html(&scripts_document(from), url(base), VIEWPORT);
        run(&mut engine, &mut page);
        run(&mut engine, &mut page);
        let got = engine.eval_in_page(&mut page, "got.join()");
        let got: Vec<&str> = got.trim_matches(['"', '\'']).split(',').collect();
        for context in CONTEXTS {
            for kind in KINDS {
                // A web page reads no file; a sandboxed frame of a local one
                // is not local either.
                // (A local page's origin is opaque: it cannot write into its
                // own about:blank frame.)
                let want = from == &http || (base.starts_with("file:") && matches!(context, "page" | "srcdoc"));
                let name = format!("{context}-{kind}");
                if got.contains(&name.as_str()) != want {
                    wrong.push(format!("{base} from {from}: {name} ran = {}", !want));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Async scripts of a srcdoc frame are requested like its other scripts.
#[test]
fn async_scripts_of_a_srcdoc_frame_send_the_creators_headers() {
    use std::io::{BufRead, BufReader, Write};
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", server.local_addr().unwrap());
    let seen: std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>> = Default::default();
    let log = seen.clone();
    std::thread::spawn(move || {
        for stream in server.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                continue;
            }
            let path = line.split_whitespace().nth(1).unwrap_or_default().to_string();
            let mut headers = Vec::new();
            loop {
                let mut h = String::new();
                if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                    break;
                }
                let lower = h.to_ascii_lowercase();
                if ["referer:", "origin:", "sec-fetch-site:"].iter().any(|n| lower.starts_with(n)) {
                    headers.push(lower.trim().to_string());
                }
            }
            headers.sort();
            log.lock().unwrap().push((path, headers.join("|")));
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/javascript\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        }
    });
    let tags = |c: &str| {
        format!("<script src='{origin}/{c}-plain.js'></script><script async src='{origin}/{c}-async.js'></script>")
    };
    let html = format!("<!doctype html>{}<iframe width=20 height=20 srcdoc=\"{}\"></iframe>", tags("page"), tags("srcdoc"));
    let mut engine = engine();
    let mut page = engine.load_html(&html, url(&format!("{origin}/dir/page.html")), VIEWPORT);
    run(&mut engine, &mut page);
    let seen = seen.lock().unwrap();
    let of = |path: &str| seen.iter().find(|(p, _)| p == path).unwrap_or_else(|| panic!("{path} not requested: {seen:?}")).1.clone();
    for context in ["page", "srcdoc"] {
        assert_eq!(of(&format!("/{context}-async.js")), of(&format!("/{context}-plain.js")), "{context}");
    }
    assert_eq!(of("/srcdoc-async.js"), of("/page-async.js"));
}
