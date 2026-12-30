//! Content Security Policy nonces of module imports: two same-origin
//! frames run the same script with different nonces and each imports a
//! module from code made by `new Function` (WPT
//! html/semantics/scripting-1/the-script-element/module/dynamic-import/code-cache-nonce.html).

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport};

const VIEW: Viewport = Viewport { width: 800.0, height: 600.0 };

const PAGE: &str = "<!doctype html><script>var done = [];
function settle(name, p) { p.then(() => done.push(name + ':ok'), () => done.push(name + ':refused')).then(() => {
  if (done.length == 2) document.title = done.sort().join(' ');
}); }
</script><iframe src='/frame?n=abc&name=a'></iframe><iframe src='/frame?n=def&name=b'></iframe>";

fn serve() -> String {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", server.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in server.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                continue;
            }
            let target = line.split_whitespace().nth(1).unwrap_or_default().to_string();
            loop {
                let mut h = String::new();
                if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                    break;
                }
            }
            let (path, query) = target.split_once('?').unwrap_or((&target, ""));
            let param = |k: &str| query.split('&').find_map(|kv| kv.strip_prefix(&format!("{k}="))).unwrap_or("").to_string();
            let (ct, body) = match path {
                "/page" => ("text/html", PAGE.to_string()),
                "/frame" => ("text/html", format!(
                    "<!doctype html><script>var tag = '{name}';</script><meta http-equiv=content-security-policy content=\"script-src 'unsafe-eval' 'nonce-{n}'\"><script nonce={n} src=/f.js></script>",
                    n = param("n"), name = param("name"))),
                "/f.js" => ("text/javascript", "parent.settle(tag, (new Function('x', 'return import(x)'))('/m.js'));".to_string()),
                "/m.js" => ("text/javascript", "export const m = 1;".to_string()),
                _ => ("text/plain", String::new()),
            };
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    origin
}

#[test]
fn imports_use_the_nonce_of_their_frames_script() {
    let origin = serve();
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let url = Url::parse(&format!("{origin}/page")).unwrap();
    let Ok(rabbithole_engine::Loaded::Page(loaded)) = engine.loader.load_request(&rabbithole_engine::Request::get(url), VIEW) else { panic!("page load failed") };
    let mut page = engine.build_page(loaded, VIEW);
    let end = Instant::now() + Duration::from_secs(10);
    while page.doc.title().unwrap_or_default().is_empty() && Instant::now() < end {
        let _ = engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(page.doc.title().unwrap_or_default(), "a:ok b:ok");
}

/// The nodes of a page have the numbers of those of the page before.
#[test]
fn a_nonce_set_by_a_script_stays_in_its_document() {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let url = Url::parse("https://example.test/").unwrap();
    for set in ["", "n", "other"] {
        let first = format!("<!doctype html><body><script>for (let i = 0; i < 40; i++) document.body.append(Object.assign(document.createElement('p'), {{ nonce: '{set}' }}));</script>");
        drop(engine.load_html(&first, url.clone(), VIEW));
        let mut page = engine.load_html(
            "<!doctype html><meta http-equiv=Content-Security-Policy content=\"script-src 'nonce-n'\"><body><p>a<p>b<p>c<script nonce=n>var ran = 'parsed ';</script><script>ran += 'plain ';</script><script nonce=n>
            for (const nonce of ['', 'n']) { const s = document.createElement('script'); s.textContent = `ran += 'made${nonce} '`; if (nonce) s.nonce = nonce; document.body.append(s); }</script>",
            url.clone(), VIEW);
        assert_eq!(engine.eval_in_page(&mut page, "ran").trim_matches('\''), "parsed maden ", "after a page that set {set:?}");
    }
}
