//! Who a request is made for: SameSite cookies, `Sec-Fetch-Site` and `Origin`
//! of what documents with and without a web origin start.

use rabbithole_engine::net::{CookieJar, Initiator, Url};
use rabbithole_engine::{Engine, Page, Viewport};
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const VIEW: Viewport = Viewport { width: 800.0, height: 600.0 };

#[derive(Clone, Debug, Default)]
struct Seen {
    path: String,
    cookie: String,
    site: String,
    origin: Option<String>,
}

struct Server {
    port: u16,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Server {
    fn start(pages: fn(&str, u16) -> String) -> Server {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let log = log.clone();
                std::thread::spawn(move || {
                    let mut head = Vec::new();
                    let mut byte = [0u8; 1];
                    while !head.ends_with(b"\r\n\r\n") {
                        if stream.read(&mut byte).unwrap_or(0) == 0 {
                            return;
                        }
                        head.push(byte[0]);
                    }
                    let head = String::from_utf8_lossy(&head).into_owned();
                    let get = |name: &str| head.lines().find_map(|line| line.split_once(':').filter(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim().to_string()));
                    let path = head.split_whitespace().nth(1).unwrap_or_default().to_string();
                    let length: usize = get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
                    let _ = stream.read_exact(&mut vec![0; length]);
                    log.lock().unwrap().push(Seen { path: path.clone(), cookie: get("cookie").unwrap_or_default(), site: get("sec-fetch-site").unwrap_or_default(), origin: get("origin") });
                    let body = pages(&path, port);
                    // `->URL` is a redirect.
                    let (status, location) = match body.strip_prefix("->") {
                        Some(to) => ("302 Found", format!("Location: {to}\r\n")),
                        None => ("200 OK", String::new()),
                    };
                    let _ = write!(stream, "HTTP/1.1 {status}\r\n{location}Content-Type: text/html\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len());
                });
            }
        });
        Server { port, seen }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    /// An engine holding a Strict, a Lax and a None cookie of the server.
    fn engine(&self) -> Engine {
        let mut engine = Engine::new_bundled_fonts_only();
        let jar = Arc::new(Mutex::new(CookieJar::new()));
        jar.lock().unwrap().store_from_headers(&Url::parse(&self.url("/")).unwrap(), &["s=1; SameSite=Strict; Path=/".into(), "l=1; SameSite=Lax; Path=/".into(), "n=1; SameSite=None; Secure; Path=/".into()]);
        engine.loader.fetcher.cookies = Some(jar);
        engine
    }

    fn saw(&self, path: &str) -> Seen {
        let seen = self.seen.lock().unwrap().clone();
        seen.iter().find(|s| s.path == path).cloned().unwrap_or_else(|| panic!("{path} not requested: {seen:?}"))
    }

    /// Tick the page until `path` was requested.
    fn wait(&self, engine: &mut Engine, page: &mut Page, path: &str) -> Seen {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !self.seen.lock().unwrap().iter().any(|s| s.path == path) && Instant::now() < deadline {
            engine.tick(page);
            std::thread::sleep(Duration::from_millis(5));
        }
        self.saw(path)
    }

    /// Send the navigation the page asked for.
    fn follow(&self, engine: &mut Engine, page: &mut Page) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let out = engine.tick(page);
            if let Some(nav) = engine.take_page_navigation(page).or(out.navigation) {
                engine.loader.fetcher.request(&nav.request).expect("navigation");
                return;
            }
            assert!(Instant::now() < deadline, "no navigation");
        }
    }
}

fn data_page(engine: &mut Engine, html: &str) -> Page {
    engine.load_html(html, Url::parse("data:text/html,x").unwrap(), VIEW)
}

#[test]
fn navigations_from_a_data_document_are_cross_site() {
    let server = Server::start(|_, _| String::new());
    let mut engine = server.engine();
    for (path, html) in [
        ("/href", format!("<script>location.href='{}'</script>", server.url("/href"))),
        ("/refresh", format!("<meta http-equiv=refresh content='0;url={}'>", server.url("/refresh"))),
    ] {
        let mut page = data_page(&mut engine, &html);
        server.follow(&mut engine, &mut page);
        let seen = server.saw(path);
        assert_eq!((seen.cookie.as_str(), seen.site.as_str()), ("l=1; n=1", "cross-site"), "{path}");
    }
    let mut page = data_page(&mut engine, &format!("<form method=post action='{}'><input name=a></form><script>document.forms[0].submit()</script>", server.url("/post")));
    server.follow(&mut engine, &mut page);
    let seen = server.saw("/post");
    assert_eq!((seen.cookie.as_str(), seen.site.as_str(), seen.origin.as_deref()), ("n=1", "cross-site", Some("null")));
}

#[test]
fn requests_of_a_data_document_are_cross_site() {
    let server = Server::start(|_, _| String::new());
    let mut engine = server.engine();
    let mut page = data_page(&mut engine, &format!("<script>fetch('{}',{{mode:'no-cors',credentials:'include'}})</script>", server.url("/fetch")));
    let seen = server.wait(&mut engine, &mut page, "/fetch");
    assert_eq!((seen.cookie.as_str(), seen.site.as_str()), ("n=1", "cross-site"));
}

#[test]
fn a_sandboxed_frame_moving_the_top_page_is_cross_site() {
    let server = Server::start(|path, _| match path {
        "/parent" => "<iframe sandbox='allow-scripts allow-top-navigation' srcdoc=\"<script>top.location.href='/top'</script>\"></iframe>".into(),
        _ => String::new(),
    });
    let mut engine = server.engine();
    let mut page = engine.load(&server.url("/parent"), VIEW).unwrap();
    server.follow(&mut engine, &mut page);
    let seen = server.saw("/top");
    assert_eq!((seen.cookie.as_str(), seen.site.as_str()), ("l=1; n=1", "cross-site"));
}

#[test]
fn a_sandboxed_frame_moving_itself_is_cross_site() {
    let server = Server::start(|path, _| match path {
        "/parent" => "<iframe sandbox=allow-scripts src=/child></iframe>".into(),
        "/child" => "<script>location.href='/next'</script>".into(),
        _ => String::new(),
    });
    let mut engine = server.engine();
    let mut page = engine.load(&server.url("/parent"), VIEW).unwrap();
    let seen = server.wait(&mut engine, &mut page, "/next");
    assert_eq!((seen.cookie.as_str(), seen.site.as_str()), ("n=1", "cross-site"));
}

#[test]
fn an_about_blank_frame_asks_for_its_creator() {
    let server = Server::start(|path, port| match path {
        "/blank" => format!("<body><script>var f=document.createElement('iframe');document.body.append(f);f.contentDocument.body.innerHTML='<img src=http://127.0.0.1:{port}/img>'</script>"),
        _ => String::new(),
    });
    let mut engine = server.engine();
    let mut page = engine.load(&format!("http://localhost:{}/blank", server.port), VIEW).unwrap();
    let seen = server.wait(&mut engine, &mut page, "/img");
    assert_eq!((seen.cookie.as_str(), seen.site.as_str()), ("n=1", "cross-site"));
}

#[test]
fn only_the_browsers_own_pages_act_for_the_user() {
    let mut engine = Engine::new_bundled_fonts_only();
    let mut client = |url: &str| engine.load_html("<p>x</p>", Url::parse(url).unwrap(), VIEW).client();
    assert_eq!(client("about:newtab"), Initiator::Browser);
    assert_eq!(client("about:blank"), Initiator::default());
}

#[test]
fn a_popup_of_a_sandboxed_opener_is_cross_site() {
    // A sandboxed opener cannot script its popup, so the popup loads a page
    // whose own request shows who the popup's document asks as.
    let server = Server::start(|path, _| {
        let open = |name: &str| format!("<script>window.open('/popup-{name}')</script>");
        match path {
            "/sandboxed" => format!("<iframe sandbox='allow-scripts allow-popups' srcdoc=\"{}\"></iframe>", open("opaque")),
            "/plain" => open("own"),
            "/popup-opaque" => "<script>new Image().src='/opaque'</script>".into(),
            "/popup-own" => "<script>new Image().src='/own'</script>".into(),
            _ => String::new(),
        }
    });
    let mut engine = server.engine();
    engine.aux_windows = true;
    for (page, image, want) in [("/plain", "/own", ("s=1; l=1; n=1", "same-origin")), ("/sandboxed", "/opaque", ("n=1", "cross-site"))] {
        let mut page = engine.load(&server.url(page), VIEW).unwrap();
        let seen = server.wait(&mut engine, &mut page, image);
        assert_eq!((seen.cookie.as_str(), seen.site.as_str()), want, "{image}");
    }
}

#[test]
fn parsed_subresources_of_a_sandboxed_frame_are_cross_site() {
    let server = Server::start(|path, _| match path {
        "/parent" => "<iframe sandbox=allow-scripts src=/child></iframe>".into(),
        "/child" => "<link rel=stylesheet href=/css><script src=/js></script><img src=/parsed>".into(),
        _ => String::new(),
    });
    let mut engine = server.engine();
    let mut page = engine.load(&server.url("/parent"), VIEW).unwrap();
    for path in ["/css", "/js", "/parsed"] {
        let seen = server.wait(&mut engine, &mut page, path);
        assert_eq!((seen.cookie.as_str(), seen.site.as_str()), ("n=1", "cross-site"), "{path}");
    }
    let child = server.saw("/child");
    assert_eq!((child.cookie.as_str(), child.site.as_str()), ("s=1; l=1; n=1", "same-origin"));
}

#[test]
fn typed_and_same_site_loads_keep_strict_cookies() {
    let server = Server::start(|path, _| match path {
        "/page" => "<link rel=stylesheet href=/css><img src=/img><script src=/js></script><script>fetch('/api',{method:'POST'});setTimeout(function(){var l=document.createElement('link');l.rel='stylesheet';l.href='/late';document.head.append(l);new Image().src='/lateimg'})</script>".into(),
        "/go" => "<script>location.href='/same'</script>".into(),
        "/frames" => "<iframe srcdoc=\"<script>top.location.href='/fromframe'</script>\"></iframe>".into(),
        _ => String::new(),
    });
    let mut engine = server.engine();
    let mut page = engine.load(&server.url("/page"), VIEW).unwrap();
    let typed = server.saw("/page");
    assert_eq!((typed.cookie.as_str(), typed.site.as_str()), ("s=1; l=1; n=1", "none"));
    for path in ["/css", "/img", "/js", "/api", "/late", "/lateimg"] {
        let seen = server.wait(&mut engine, &mut page, path);
        assert_eq!((seen.cookie.as_str(), seen.site.as_str()), ("s=1; l=1; n=1", "same-origin"), "{path}");
    }
    let mut page = engine.load(&server.url("/go"), VIEW).unwrap();
    server.follow(&mut engine, &mut page);
    let same = server.saw("/same");
    assert_eq!((same.cookie.as_str(), same.site.as_str()), ("s=1; l=1; n=1", "same-origin"));
    let mut page = engine.load(&server.url("/frames"), VIEW).unwrap();
    server.follow(&mut engine, &mut page);
    let top = server.saw("/fromframe");
    assert_eq!((top.cookie.as_str(), top.site.as_str()), ("s=1; l=1; n=1", "same-origin"));
}

/// Signing in at an identity provider on another site and coming back.
#[test]
fn an_identity_provider_on_another_site_returns_to_its_session() {
    let server = Server::start(|path, port| match path {
        "/app" => "<script>location.href='/login'</script>".into(),
        "/login" => format!("->http://localhost:{port}/auth"),
        "/auth" => format!("->http://127.0.0.1:{port}/back"),
        "/form" => format!("<script>location.href='http://localhost:{port}/post'</script>"),
        "/post" => format!("<form method=post action='http://127.0.0.1:{port}/callback'><input name=code value=1></form><script>document.forms[0].submit()</script>"),
        "/link" => format!("<script>location.href='http://127.0.0.1:{port}/linked'</script>"),
        _ => String::new(),
    });
    let mut engine = server.engine();
    // By GET: Lax comes along, Strict does not.
    let mut page = engine.load(&server.url("/app"), VIEW).unwrap();
    server.follow(&mut engine, &mut page);
    let seen = server.saw("/back");
    assert_eq!((seen.cookie.as_str(), seen.site.as_str()), ("l=1; n=1", "cross-site"));
    // Typed, the same chain stays the user's own.
    server.seen.lock().unwrap().clear();
    engine.load(&server.url("/login"), VIEW).unwrap();
    let seen = server.saw("/back");
    assert_eq!((seen.cookie.as_str(), seen.site.as_str()), ("s=1; l=1; n=1", "none"));
    // By form POST: only None.
    let mut page = engine.load(&format!("http://localhost:{}/post", server.port), VIEW).unwrap();
    server.follow(&mut engine, &mut page);
    let seen = server.saw("/callback");
    let idp = format!("http://localhost:{}", server.port);
    assert_eq!((seen.cookie.as_str(), seen.site.as_str(), seen.origin.as_deref()), ("n=1", "cross-site", Some(idp.as_str())));
    // A link from another site.
    let mut page = engine.load(&format!("http://localhost:{}/link", server.port), VIEW).unwrap();
    server.follow(&mut engine, &mut page);
    let seen = server.saw("/linked");
    assert_eq!((seen.cookie.as_str(), seen.site.as_str(), seen.origin), ("l=1; n=1", "cross-site", None));
}

#[test]
fn a_window_a_subframe_opens_carries_the_frame() {
    let server = Server::start(|path, port| match path {
        "/sandboxed" => "<iframe sandbox='allow-scripts allow-popups' srcdoc=\"<script>window.open('/opened')</script>\"></iframe>".into(),
        "/cross" => format!("<iframe src='http://localhost:{port}/inner'></iframe>"),
        "/inner" => format!("<script>window.open('http://127.0.0.1:{port}/opened')</script>"),
        _ => String::new(),
    });
    for page in ["/sandboxed", "/cross"] {
        let mut engine = server.engine();
        let mut page = engine.load(&server.url(page), VIEW).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut asked = std::mem::take(&mut page.script.new_windows);
        while asked.is_empty() && Instant::now() < deadline {
            asked = engine.tick(&mut page).new_windows;
            std::thread::sleep(Duration::from_millis(5));
        }
        let request = asked.pop().expect("window.open");
        assert_ne!(*request.client(), Initiator::Browser);
        server.seen.lock().unwrap().clear();
        engine.loader.fetcher.request(&request).expect("the new window's load");
        let seen = server.saw("/opened");
        assert_eq!((seen.cookie.as_str(), seen.site.as_str()), ("l=1; n=1", "cross-site"), "{}", page.url);
    }
}

#[test]
fn a_sandboxed_frame_without_a_url_keeps_its_creator_and_gets_no_origin() {
    let mut engine = Engine::new_bundled_fonts_only();
    let nested = "<iframe sandbox='allow-scripts' srcdoc=\"<iframe></iframe>\"></iframe>";
    for frame in ["<iframe sandbox='allow-scripts' srcdoc='<p>x</p>'></iframe>", "<iframe sandbox='allow-scripts'></iframe>", nested] {
        let mut page = engine.load_html(frame, Url::parse("https://a.test/dir/page").unwrap(), VIEW);
        let deadline = Instant::now() + Duration::from_secs(10);
        let innermost = |page: &Page| {
            let (mut pages, mut depth) = (page.frame_pages(), 0);
            while let Some(&(_, child)) = pages.first() {
                depth += 1;
                let next = child.frame_pages();
                if next.is_empty() {
                    return Some((child.client(), depth));
                }
                pages = next;
            }
            None
        };
        let want = if frame == nested { 2 } else { 1 };
        while innermost(&page).is_none_or(|(_, depth)| depth < want) && Instant::now() < deadline {
            engine.tick(&mut page);
            std::thread::sleep(Duration::from_millis(5));
        }
        let (client, _) = innermost(&page).unwrap_or_else(|| panic!("{frame}: no frame"));
        assert_eq!(client.origin().as_deref(), Some("null"), "{frame}: {client:?}");
        assert!(client.is_secure(), "{frame}: {client:?}");
        assert_eq!(client.creator().map(|url| url.host.as_str()), Some("a.test"), "{frame}: {client:?}");
    }
}

#[test]
fn the_reader_view_acts_for_the_articles_origin_and_unknown_about_pages_for_nobody() {
    let client = |url: &str| {
        let mut engine = Engine::new_bundled_fonts_only();
        engine.load_html("<p>x</p>", Url::parse(url).unwrap(), VIEW).client()
    };
    assert_eq!(client("about:reader?url=https%3A%2F%2Fa.test%2Fstory%3Fq%3D1"), Initiator::of(&Url::parse("https://a.test/").unwrap()));
    assert_eq!(client("about:reader"), Initiator::default());
    assert_eq!(client("about:whatever"), Initiator::default());
    for own in ["about:home", "about:history", "about:settings", "rabbithole://settings"] {
        assert_eq!(client(own), Initiator::Browser, "{own}");
    }
}

fn opaque_requests(path: &str, port: u16) -> String {
    let script = |tag: &str| {
        format!(
            "fetch('http://127.0.0.1:{port}/{tag}-fetch',{{credentials:'include'}}).catch(function(){{}});\
             new EventSource('http://127.0.0.1:{port}/{tag}-events',{{withCredentials:true}});\
             new WebSocket('ws://127.0.0.1:{port}/{tag}-socket');"
        )
    };
    match path {
        "/data-worker" => format!("<script>new Worker(\"data:text/javascript,{}\")</script>", script("worker")),
        "/sandboxed-frame" => format!("<iframe sandbox='allow-scripts' srcdoc=\"<script>{}</script>\"></iframe>", script("frame")),
        _ => String::new(),
    }
}

#[test]
fn data_workers_and_sandboxed_frames_send_a_null_origin_and_no_strict_cookie() {
    for (page_path, tag) in [("/data-worker", "worker"), ("/sandboxed-frame", "frame")] {
        let server = Server::start(opaque_requests);
        let mut engine = server.engine();
        let mut page = engine.load(&server.url(page_path), VIEW).unwrap();
        for kind in ["fetch", "events", "socket"] {
            let seen = server.wait(&mut engine, &mut page, &format!("/{tag}-{kind}"));
            assert_eq!(seen.origin.as_deref(), Some("null"), "{tag} {kind}: {seen:?}");
            assert!(!seen.cookie.contains("s=1"), "{tag} {kind}: {seen:?}");
        }
    }
}

#[test]
fn an_empty_about_path_is_a_blank_document_like_about_blank() {
    let engine_client = |url: &str| {
        let mut engine = Engine::new_bundled_fonts_only();
        engine.load_html("<p>x</p>", Url::parse(url).unwrap(), VIEW).client()
    };
    assert_eq!(engine_client("about:"), Initiator::default());
    // Filled from outside, it still has its creator's policy and base.
    fn pages(path: &str, _: u16) -> String {
        let filled = |src: &str| {
            format!(
                "<meta http-equiv=Content-Security-Policy content=\"img-src 'none'\"><iframe src='{src}'></iframe>\
                 <script>onload = function() {{ var d = frames[0].document; d.body.innerHTML = '<img src=\"/image\">'; fetch('/done'); }}</script>"
            )
        };
        match path {
            "/blank" => filled("about:blank"),
            "/empty" => filled("about:"),
            _ => String::new(),
        }
    }
    for path in ["/blank", "/empty"] {
        let server = Server::start(pages);
        let mut engine = server.engine();
        let mut page = engine.load(&server.url(path), VIEW).unwrap();
        server.wait(&mut engine, &mut page, "/done");
        let until = Instant::now() + Duration::from_millis(300);
        while Instant::now() < until {
            engine.tick(&mut page);
            std::thread::sleep(Duration::from_millis(5));
        }
        let seen = server.seen.lock().unwrap().clone();
        assert!(seen.iter().all(|s| s.path != "/image"), "{path}: {seen:?}");
    }
}

#[test]
fn a_new_tab_link_in_a_frame_is_asked_for_by_the_frame() {
    use rabbithole_engine::Modifiers;
    fn pages(path: &str, port: u16) -> String {
        let at = "style='position:absolute;left:0;top:0;width:300px;height:200px;border:0;margin:0'";
        let link = |target: &str| format!("<a {target} href='/next' style='position:absolute;left:0;top:0;width:100px;height:40px'>go</a>");
        let frame = |src: &str| format!("<iframe {at} src='http://localhost:{port}{src}'></iframe>");
        match path {
            "/plain" => frame("/link"),
            "/blank" => frame("/blank-link"),
            "/nested" => frame("/plain"),
            "/sandboxed" => format!("<iframe {at} sandbox='allow-popups' srcdoc=\"{}\"></iframe>", link("target=_blank").replace("/next", &format!("http://localhost:{port}/next"))),
            "/link" => link(""),
            "/blank-link" => link("target=_blank"),
            _ => String::new(),
        }
    }
    let ctrl = Modifiers { ctrl: true, ..Modifiers::default() };
    // (page, button, modifiers); button 1 is the middle one.
    for (path, button, modifiers) in [("/plain", 0, ctrl), ("/plain", 1, Modifiers::default()), ("/blank", 0, Modifiers::default()), ("/nested", 0, ctrl), ("/sandboxed", 0, Modifiers::default())] {
        let server = Server::start(pages);
        let mut engine = server.engine();
        let mut page = engine.load(&server.url(path), VIEW).unwrap();
        let until = Instant::now() + Duration::from_millis(700);
        while Instant::now() < until {
            engine.tick(&mut page);
            std::thread::sleep(Duration::from_millis(5));
        }
        engine.pointer_down(&mut page, 10.0, 10.0, button, modifiers);
        let up = engine.pointer_up(&mut page, 10.0, 10.0, button, modifiers);
        let request = up.outcome.new_windows.first().unwrap_or_else(|| panic!("{path} {button}: {:?} left to the top page", up.action));
        assert_eq!(request.url.path, "/next", "{path}");
        let want = if path == "/sandboxed" {
            Some("null".to_string())
        } else {
            Some(format!("http://localhost:{}", server.port))
        };
        assert_eq!(request.client().origin(), want, "{path} {button}");
        assert!(request.referer.is_some(), "{path} {button}");
    }
}

#[test]
fn an_automatic_click_on_a_frames_link_opens_no_tab() {
    fn pages(path: &str, port: u16) -> String {
        let at = "style='position:absolute;left:0;top:0;width:300px;height:200px;border:0;margin:0'";
        match path {
            "/top" => format!("<iframe id=f {at} src='http://localhost:{port}/link'></iframe>"),
            "/link" => "<a id=a target=_blank href='/next' style='position:absolute;left:0;top:0;width:100px;height:40px'>go</a><script>a.onclick=function(){window.open('/asked')}</script>".into(),
            _ => String::new(),
        }
    }
    let server = Server::start(pages);
    let mut engine = server.engine();
    let mut page = engine.load(&server.url("/top"), VIEW).unwrap();
    let until = Instant::now() + Duration::from_millis(700);
    while Instant::now() < until {
        engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(5));
    }
    let frame = page.doc.element_by_id("f").unwrap();
    let link = page.frames.get(frame).and_then(|c| c.page.as_ref()).unwrap().doc.element_by_id("a").unwrap();
    let (_, out, real) = engine.consent_click(&mut page, &[frame], link);
    assert!(real, "the click goes through the pointer path");
    let paths: Vec<&str> = out.new_windows.iter().map(|r| r.url.path.as_str()).collect();
    assert_eq!(paths, ["/asked"]);
}

/// Only the referrer follows `history`: a document's requests are made for
/// the same origin, with the same cookies, before and after `pushState`.
#[test]
fn push_state_changes_neither_the_client_nor_the_cookies_of_navigations() {
    let server = Server::start(|path, port| {
        let Some(query) = path.strip_prefix("/from?") else { return String::new() };
        let mut parts = query.split('-');
        let (act, host, push) = (parts.next().unwrap(), parts.next().unwrap(), parts.next().unwrap());
        let host = if host == "same" { "127.0.0.1" } else { "localhost" };
        let target = format!("http://{host}:{port}/to/{query}");
        let push = if push == "pushed" { "history.pushState(null, '', '/elsewhere?x=1');" } else { "" };
        let act = match act {
            "link" => "a.click()",
            "framelink" => "a.target = 'f'; a.click()",
            "location" => "frames.f.location = a.href",
            _ => "fm.submit()",
        };
        format!("<iframe name=f></iframe><a id=a href='{target}'>x</a><form id=fm method=post target=f action='{target}'><input name=k value=v></form><script>onload = () => {{ {push} {act} }}</script>")
    });
    for act in ["link", "framelink", "location", "post"] {
        for host in ["same", "cross"] {
            let sent: Vec<_> = ["loaded", "pushed"].into_iter().map(|push| {
                let mut engine = server.engine();
                engine.loader.fetcher.cookies.as_ref().unwrap().lock().unwrap().store_from_headers(
                    &Url::parse(&format!("http://localhost:{}/", server.port)).unwrap(),
                    &["s=2; SameSite=Strict; Path=/".into(), "l=2; SameSite=Lax; Path=/".into()]);
                let query = format!("{act}-{host}-{push}");
                let mut page = engine.load(&server.url(&format!("/from?{query}")), VIEW).unwrap();
                let path = format!("/to/{query}");
                let deadline = Instant::now() + Duration::from_secs(10);
                while !server.seen.lock().unwrap().iter().any(|s| s.path == path) && Instant::now() < deadline {
                    let out = engine.tick(&mut page);
                    if let Some(nav) = engine.take_page_navigation(&mut page).or(out.navigation) {
                        engine.loader.fetcher.request(&nav.request).expect("navigation");
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                let seen = server.saw(&path);
                (seen.cookie, seen.site, seen.origin)
            }).collect();
            assert_eq!(sent[0], sent[1], "{act} to the {host} site");
            assert_eq!(sent[0].0.contains("s="), host == "same", "{act} to the {host} site: {sent:?}");
        }
    }
}
