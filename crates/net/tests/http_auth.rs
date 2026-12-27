//! Servers that ask who the user is: what is sent where, and when the user
//! is asked.

#[path = "support/dual.rs"]
mod dual;

use dual::{answer, fetcher, serve, Seen, Server};
use rabbithole_net::{transport::base64_encode, AuthPrompt, AuthQuestion, Body, CancelToken, CredentialsMode, Credentials, Destination, Fetcher, Initiator, Request, RequestMode, Url, WebSocket};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Answers from a list and writes down the questions.
#[derive(Default)]
struct User {
    answers: Mutex<VecDeque<Option<Credentials>>>,
    asked: Mutex<Vec<AuthQuestion>>,
}

impl AuthPrompt for User {
    fn ask(&self, question: &AuthQuestion) -> Option<Credentials> {
        self.asked.lock().unwrap().push(question.clone());
        self.answers.lock().unwrap().pop_front().flatten()
    }
}

impl User {
    fn asked(&self) -> Vec<AuthQuestion> {
        std::mem::take(&mut *self.asked.lock().unwrap())
    }
}

fn who(user: &str, password: &str) -> Option<Credentials> {
    Credentials::new(user, password)
}

fn with_user(answers: &[Option<Credentials>]) -> (Fetcher, Arc<User>) {
    let user = Arc::new(User { answers: Mutex::new(answers.iter().cloned().collect()), asked: Mutex::default() });
    let mut f = fetcher();
    f.auth_prompt = Some(user.clone());
    (f, user)
}

fn typed(url: Url) -> Request {
    Request::get(url).from_client(Initiator::Browser)
}

fn part(url: Url, page: &Url) -> Request {
    Request::get(url).with_dest(Destination::Image).from_client(Initiator::of(page))
}

fn basic(user: &str, password: &str) -> String {
    format!("Basic {}", base64_encode(format!("{user}:{password}").as_bytes()))
}

/// Lets `ann:right` in, everywhere but at `/open`.
fn guarded() -> Server {
    serve(|r| {
        if r.path == "/open" || r.header("authorization") == Some(&basic("ann", "right")) {
            answer("200 OK", &["Cache-Control: no-store"], "in")
        } else {
            answer("401 Unauthorized", &["WWW-Authenticate: Basic realm=\"r\""], "out")
        }
    })
}

fn sent(server: &Server) -> Vec<Option<String>> {
    server.seen().iter().map(|r| r.header("authorization").map(str::to_string)).collect()
}

#[test]
fn the_user_is_asked_until_the_password_is_right_and_not_again() {
    let server = guarded();
    let (f, user) = with_user(&[who("ann", "wrong"), who("ann", "right")]);
    let mut form = typed(server.url("http", "a.test", "/in/x"));
    form.method = "POST".into();
    form.body = Some(Body { content_type: "text/plain".into(), data: b"data".to_vec() });
    assert_eq!(f.request(&form).unwrap().status, 200);
    assert!(server.seen().iter().all(|r| r.body == "data"));
    let asked = user.asked();
    assert_eq!(asked.iter().map(|q| q.again).collect::<Vec<_>>(), [false, true]);
    assert_eq!(asked[0].host, format!("http://a.test:{}", server.port));
    assert!(!asked[0].encrypted && asked[0].navigation && asked[0].by_user && !asked[0].proxy);
    // Below the same directory it goes with the request, elsewhere it waits
    // for the server to ask: in the same realm without the user.
    f.request(&typed(server.url("http", "a.test", "/in/y/z"))).unwrap();
    assert_eq!(sent(&server), [Some(basic("ann", "right"))]);
    f.request(&typed(server.url("http", "a.test", "/open"))).unwrap();
    f.request(&typed(server.url("http", "a.test", "/other/"))).unwrap();
    assert_eq!(sent(&server), [None, None, Some(basic("ann", "right"))]);
    assert!(user.asked().is_empty());
    // Encrypted is another origin.
    assert_eq!(f.request(&typed(server.url("https", "a.test", "/in/x"))).unwrap().status, 401);
    let asked = user.asked();
    assert!(asked.len() == 1 && asked[0].encrypted);
    assert_eq!(sent(&server), [None]);
}

#[test]
fn a_no_shows_the_servers_page_and_questions_have_an_end() {
    let server = guarded();
    let (f, user) = with_user(&[None]);
    let page = f.request(&typed(server.url("http", "a.test", "/"))).unwrap();
    assert_eq!((page.status, page.body.as_slice()), (401, &b"out"[..]));
    assert_eq!(user.asked().len(), 1);
    let wrong: Vec<_> = (0..50).map(|i| who("ann", &i.to_string())).collect();
    let (f, user) = with_user(&wrong);
    assert_eq!(f.request(&typed(server.url("http", "a.test", "/"))).unwrap().status, 401);
    assert_eq!(user.asked().len(), 5);
    assert!(server.seen().len() < 12);
}

#[test]
fn only_a_page_and_its_own_parts_make_the_browser_ask() {
    let server = guarded();
    let (mut f, user) = with_user(&[]);
    let (a, b) = (server.url("http", "a.test", "/"), server.url("http", "b.test", "/"));
    f.top_page = Some(a.clone());
    let cors = |url: Url| part(url, &a).with_mode(RequestMode::Cors, CredentialsMode::Include);
    let mut frame = part(b.clone(), &a);
    frame.dest = Destination::IFrame;
    for (what, request) in [
        ("an image of another site", part(b.clone(), &a)),
        ("a frame of another site", frame),
        ("a part of such a frame", part(b.clone(), &b)),
        ("a page of another site, for this one's", part(a.clone(), &b)),
        ("its own header", part(a.clone(), &a).with_header("Authorization", "Basic eDp5")),
        ("an icon", part(a.clone(), &a).with_user_activation(false)),
        ("no credentials", part(a.clone(), &a).with_mode(RequestMode::SameOrigin, CredentialsMode::Omit)),
    ] {
        let _ = f.request(&request);
        assert!(user.asked().is_empty(), "{what}");
    }
    let _ = f.request(&cors(b.clone()));
    assert!(user.asked().is_empty(), "a request by CORS");
    f.request(&part(server.url("http", "x.a.test", "/i"), &a)).unwrap();
    let asked = user.asked();
    assert!(asked.len() == 1 && !asked[0].navigation && !asked[0].by_user);
}

#[test]
fn a_password_stays_with_its_origin_and_with_the_site_it_was_given_on() {
    let server = serve(|r| {
        let port = r.header("host").unwrap().split(':').nth(1).unwrap().to_string();
        match (r.path.as_str(), r.header("authorization")) {
            ("/in/go", Some(_)) => answer("302 Found", &[&format!("Location: http://b.test:{port}/in/x")], ""),
            (_, Some(_)) => answer("200 OK", &["Cache-Control: no-store"], "in"),
            _ => answer("401 Unauthorized", &["WWW-Authenticate: Basic realm=\"r\""], "out"),
        }
    });
    let (mut f, user) = with_user(&[who("ann", "right")]);
    // The same realm on another origin is another place.
    let end = f.request(&typed(server.url("http", "a.test", "/in/go"))).unwrap();
    assert_eq!((end.status, end.url.host.as_str()), (401, "b.test"));
    assert_eq!(user.asked().iter().map(|q| q.host.contains("b.test")).collect::<Vec<_>>(), [false, true]);
    let seen = server.seen();
    assert!(seen.iter().filter(|r| r.host() == "b.test").all(|r| r.header("authorization").is_none()), "{seen:?}");
    // Another site's page gets no use of it.
    let evil = server.url("http", "b.test", "/");
    f.top_page = Some(evil.clone());
    f.request(&part(server.url("http", "a.test", "/in/x"), &evil)).unwrap();
    assert_eq!(sent(&server), [None]);
    f.top_page = None;
    f.request(&part(server.url("http", "a.test", "/in/x"), &server.url("http", "a.test", "/"))).unwrap();
    assert_eq!(sent(&server), [Some(basic("ann", "right"))]);
    f.auth.clear();
    f.request(&typed(server.url("http", "a.test", "/in/x"))).unwrap();
    assert_eq!(sent(&server), [None]);
}

#[test]
fn a_password_in_an_address_is_used_when_asked_for_and_comes_back_in_no_url() {
    let server = serve(|r| match r.path.as_str() {
        "/go" => answer("302 Found", &[&format!("Location: http://ann:right@{}/in/", r.header("host").unwrap())], ""),
        "/open" => answer("200 OK", &[], "in"),
        _ if r.header("authorization") == Some(&basic("ann", "right")) => answer("200 OK", &["Cache-Control: no-store"], "in"),
        _ => answer("401 Unauthorized", &["WWW-Authenticate: Basic realm=\"r\""], "out"),
    });
    let (f, user) = with_user(&[]);
    let go = |path: &str| {
        let mut url = server.url("http", "a.test", path);
        (url.username, url.password) = ("ann".into(), "right".into());
        let mut request = typed(url);
        request.take_login();
        assert_eq!((request.url.username.as_str(), request.url.password.as_str()), ("", ""));
        request
    };
    // Nobody asked: it is gone with its navigation, and does not wait for a
    // later one that is asked.
    f.request(&go("/open")).unwrap();
    assert_eq!(f.request(&typed(server.url("http", "a.test", "/in/"))).unwrap().status, 401);
    assert_eq!(sent(&server), [None, None]);
    assert_eq!(user.asked().len(), 1);
    assert_eq!(f.request(&go("/in/")).unwrap().status, 200);
    assert_eq!(sent(&server), [None, Some(basic("ann", "right"))]);
    f.auth.clear();
    let end = f.request(&typed(server.url("http", "a.test", "/go"))).unwrap();
    assert_eq!((end.status, end.url.username.as_str(), end.url.password.as_str()), (200, "", ""));
    assert!(user.asked().is_empty());
}

fn md5_field<'a>(header: &'a str, name: &str) -> &'a str {
    let start = header.find(&format!(" {name}=")).map(|i| i + name.len() + 2).unwrap_or_else(|| panic!("{name} in {header}"));
    header[start..].trim_start_matches('"').split(['"', ',']).next().unwrap()
}

#[test]
fn a_digest_never_carries_the_password_and_an_old_nonce_is_no_wrong_password() {
    // The nonce is good for two requests.
    let count = Arc::new(Mutex::new(0u32));
    let server = serve(move |r: &Seen| {
        let mut count = count.lock().unwrap();
        let nonce = format!("n{}", *count / 2);
        let fresh = r.header("authorization").is_some_and(|h| h.starts_with("Digest ") && md5_field(h, "nonce") == nonce && md5_field(h, "uri") == r.path);
        if fresh {
            *count += 1;
            return answer("200 OK", &["Cache-Control: no-store"], "in");
        }
        let stale = if r.header("authorization").is_some() { ", stale=true" } else { "" };
        answer("401 Unauthorized", &["WWW-Authenticate: Basic realm=\"r\"", &format!("WWW-Authenticate: Digest realm=\"r\", qop=\"auth\", algorithm=SHA-256, nonce=\"{nonce}\"{stale}")], "out")
    });
    let (f, user) = with_user(&[who("ann", "right")]);
    for i in 0..6 {
        assert_eq!(f.request(&typed(server.url("https", "a.test", &format!("/d/{i}?q=1")))).unwrap().status, 200, "{i}");
    }
    assert_eq!(user.asked().len(), 1);
    let headers: Vec<String> = sent(&server).into_iter().flatten().collect();
    assert!(headers.iter().all(|h| h.starts_with("Digest ") && !h.contains("right") && !h.contains(&base64_encode(b"ann:right"))), "{headers:?}");
}

#[test]
fn a_server_that_plays_with_challenges_ends_with_its_own_page() {
    let turn = Mutex::new(0);
    let server = serve(move |r| {
        let mut turn = turn.lock().unwrap();
        *turn += 1;
        match r.path.as_str() {
            "/stale" => answer("401 Unauthorized", &[&format!("WWW-Authenticate: Digest realm=\"r\", stale=true, nonce=\"{turn}\"")], "out"),
            "/realms" => answer("401 Unauthorized", &[&format!("WWW-Authenticate: Basic realm=\"{}\"", *turn % 2)], "out"),
            "/new" => answer("401 Unauthorized", &[&format!("WWW-Authenticate: Basic realm=\"{turn}\"")], "out"),
            "/kept" => answer("401 Unauthorized", &["WWW-Authenticate: Basic realm=\"k\"", "Cache-Control: max-age=1000"], "out"),
            // Not a proxy, whatever it says.
            "/407" => answer("407 Proxy Authentication Required", &["Proxy-Authenticate: Basic realm=\"p\""], "out"),
            "/none" => answer("401 Unauthorized", &["WWW-Authenticate: Negotiate, Bearer realm=\"x\""], "out"),
            _ => answer("401 Unauthorized", &[], "out"),
        }
    });
    for (path, questions) in [("/stale", 5), ("/realms", 5), ("/new", 5), ("/kept", 5), ("/407", 0), ("/none", 0), ("/", 0)] {
        let (f, user) = with_user(&(0..50).map(|i| who("ann", &i.to_string())).collect::<Vec<_>>());
        let page = f.request(&typed(server.url("http", "a.test", path))).unwrap();
        assert!(matches!(page.status, 401 | 407) && page.body == b"out", "{path}");
        assert!(user.asked().len() <= questions, "{path}");
        assert!(server.seen().len() <= 12, "{path}");
    }
}

#[test]
fn without_someone_to_ask_the_refusal_is_the_answer() {
    let server = guarded();
    let f = fetcher();
    assert_eq!(f.request(&typed(server.url("http", "a.test", "/"))).unwrap().status, 401);
    assert_eq!(server.seen().len(), 1);
}

/// Whoever sits between can ask for Basic: the password given for a Digest is
/// not said aloud because of that.
#[test]
fn a_password_given_for_a_digest_is_never_sent_readable_unasked() {
    let basic_now = Arc::new(Mutex::new(false));
    let switch = basic_now.clone();
    let server = serve(move |r| {
        let digest = r.header("authorization").is_some_and(|h| h.starts_with("Digest "));
        match (*switch.lock().unwrap(), digest) {
            (false, true) => answer("200 OK", &["Cache-Control: no-store"], "in"),
            (false, false) => answer("401 Unauthorized", &["WWW-Authenticate: Digest realm=\"r\", qop=\"auth\", nonce=\"n\""], "out"),
            (true, _) => answer("401 Unauthorized", &["WWW-Authenticate: Basic realm=\"r\""], "out"),
        }
    });
    for path in ["/in/x", "/elsewhere/x"] {
        let (f, user) = with_user(&[who("ann", "right")]);
        *basic_now.lock().unwrap() = false;
        assert_eq!(f.request(&typed(server.url("http", "a.test", "/in/"))).unwrap().status, 200);
        *basic_now.lock().unwrap() = true;
        assert_eq!(f.request(&typed(server.url("http", "a.test", path))).unwrap().status, 401);
        assert_eq!(user.asked().len(), 2, "{path}: asked again");
        assert!(sent(&server).iter().flatten().all(|h| h.starts_with("Digest ")), "{path}");
    }
}

/// The cache answers whoever asks for an address, and writes to the disk.
#[test]
fn what_a_password_opened_is_not_in_the_cache() {
    let server = serve(|r| match r.header("authorization") {
        Some(_) => answer("200 OK", &["Cache-Control: public, max-age=1000", "Vary: Authorization"], "in"),
        None => answer("401 Unauthorized", &["WWW-Authenticate: Basic realm=\"r\"", "Cache-Control: no-store"], "out"),
    });
    let (mut f, _user) = with_user(&[who("ann", "right")]);
    let url = server.url("http", "a.test", "/in/x");
    assert_eq!(f.request(&typed(url.clone())).unwrap().body, b"in");
    // (Sent ahead now.)
    assert_eq!(f.request(&typed(url.clone())).unwrap().body, b"in");
    assert_eq!(server.seen().len(), 3, "nothing came from the cache");
    let other = server.url("http", "b.test", "/");
    f.top_page = Some(other.clone());
    assert_eq!(f.request(&part(url, &other)).unwrap().status, 401);
}

#[test]
fn a_page_does_not_sign_the_user_in_at_another_site() {
    let server = guarded();
    let (mut f, user) = with_user(&[]);
    let page = server.url("http", "b.test", "/");
    f.top_page = Some(page.clone());
    let mut url = server.url("http", "a.test", "/in/x");
    (url.username, url.password) = ("ann".into(), "right".into());
    f.request(&part(url.clone(), &page)).unwrap();
    assert_eq!(sent(&server), [None]);
    // `<embed>` asks for a document, and is still a part of the page.
    f.framed = true;
    let mut embed = part(url.without_fragment(), &page);
    embed.dest = Destination::Document;
    f.request(&embed).unwrap();
    assert_eq!(sent(&server), [None]);
    assert!(user.asked().is_empty());
    // Its own site may.
    f.top_page = Some(server.url("http", "a.test", "/"));
    f.request(&part(url, &server.url("http", "a.test", "/"))).unwrap();
    assert_eq!(sent(&server), [None, Some(basic("ann", "right"))]);
}

#[test]
fn a_password_in_the_address_goes_before_a_remembered_one_and_none_answers_a_cors_refusal() {
    // Lets anybody in who says a name, and tells which one it was.
    let server = serve(|r| match r.header("authorization") {
        Some(login) => answer("200 OK", &["Cache-Control: no-store", "Access-Control-Allow-Origin: *"], login),
        None => answer("401 Unauthorized", &["WWW-Authenticate: Basic realm=\"r\"", "Access-Control-Allow-Origin: *"], "out"),
    });
    let (f, user) = with_user(&[]);
    let page = server.url("http", "a.test", "/");
    let with = |user: &str, host: &str| {
        let mut url = server.url("http", host, "/in/x");
        (url.username, url.password) = (user.into(), "p".into());
        url
    };
    for name in ["ann", "bob", "ann"] {
        assert_eq!(f.request(&part(with(name, "a.test"), &page)).unwrap().body, basic(name, "p").as_bytes());
    }
    // (Without one of its own: the last that was right.)
    assert_eq!(f.request(&part(server.url("http", "a.test", "/in/y"), &page)).unwrap().body, basic("ann", "p").as_bytes());
    server.seen();
    let mut cors = part(with("ann", "x.a.test"), &page);
    cors.dest = Destination::Empty;
    let _ = f.request(&cors.with_mode(RequestMode::Cors, CredentialsMode::Include));
    assert!(sent(&server).iter().all(Option::is_none), "the refusal is the answer");
    assert!(user.asked().is_empty());
}

/// What the user gave to a site is for its own pages, as its cookies are: not
/// for a frame of another site in one of them, a sandboxed one, or a page that
/// came by HTTP (whoever is in between wrote that).
#[test]
fn only_the_pages_of_a_site_use_its_password() {
    let server = serve(|r| match r.header("authorization") {
        Some(_) => answer("200 OK", &["Cache-Control: no-store"], "in"),
        _ => answer("401 Unauthorized", &["WWW-Authenticate: Basic realm=\"r\""], "out"),
    });
    let (mut f, user) = with_user(&[who("ann", "right")]);
    let page = server.url("https", "a.test", "/in/");
    assert_eq!(f.request(&typed(page.clone())).unwrap().status, 200);
    server.seen();
    let own = Initiator::of(&page);
    let image = |host: &str, path: &str, client: &Initiator| Request::get(server.url("https", host, path)).with_dest(Destination::Image).from_client(client.clone());
    let mut socket = page.clone();
    socket.scheme = "wss".into();
    for (what, top, client) in [
        ("a frame of another site", &page, Initiator::of(&server.url("https", "b.test", "/"))),
        ("a sandboxed frame", &page, Initiator::Opaque(Some(page.clone()))),
        ("a page that came by HTTP", &server.url("http", "a.test", "/"), Initiator::of(&server.url("http", "a.test", "/"))),
        ("a frame of the site in another's page", &server.url("https", "b.test", "/"), own.clone()),
    ] {
        f.top_page = Some(top.clone());
        // Below the directory it is known for, and beside it.
        f.request(&image("a.test", "/in/i", &client)).unwrap();
        f.request(&image("a.test", "/other/i", &client)).unwrap();
        WebSocket::connect(&f, &socket, &[], &client, None).unwrap().next_event(Duration::from_secs(10)).expect("an answer");
        let seen = sent(&server);
        assert!(seen.len() >= 3 && seen.iter().all(Option::is_none), "{what}: {seen:?}");
    }
    user.asked();
    f.top_page = Some(page.clone());
    f.request(&image("a.test", "/in/i", &own)).unwrap();
    WebSocket::connect(&f, &socket, &[], &own, None).unwrap().next_event(Duration::from_secs(10)).expect("an answer");
    assert!(sent(&server).iter().all(|login| *login == Some(basic("ann", "right"))));
    // (Another host of the site is another origin: it asks for itself.)
    f.request(&image("x.a.test", "/in/i", &own)).unwrap();
    assert_eq!(sent(&server), [None]);
    assert_eq!(user.asked().len(), 1);
}

/// Gives the request up while the user thinks, and then answers.
struct TooLate(CancelToken, Mutex<usize>);

impl AuthPrompt for TooLate {
    fn ask(&self, _: &AuthQuestion) -> Option<Credentials> {
        *self.1.lock().unwrap() += 1;
        self.0.cancel();
        who("ann", "right")
    }
}

#[test]
fn a_request_given_up_asks_nobody_and_sends_no_password() {
    let server = guarded();
    let mut f = fetcher();
    let token = CancelToken::new();
    let user = Arc::new(TooLate(token.clone(), Mutex::default()));
    f.auth_prompt = Some(user.clone());
    let mut page = typed(server.url("http", "a.test", "/"));
    page.cancel = Some(token);
    assert!(f.request(&page).is_err());
    assert_eq!(*user.1.lock().unwrap(), 1);
    assert_eq!(sent(&server), [None]);

    // The page of a refusal that never ends does not hold it.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (refused, reading) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        let (mut stream, _) = listener.accept().unwrap();
        let (mut head, mut byte) = (Vec::new(), [0u8; 1]);
        while !head.ends_with(b"\r\n\r\n") && matches!(stream.read(&mut byte), Ok(1)) { head.push(byte[0]); }
        let _ = stream.write_all(b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"r\"\r\nContent-Length: 100\r\n\r\nout");
        let _ = refused.send(());
        // Until the other side closes.
        let _ = stream.read(&mut byte);
    });
    let (mut f, user) = with_user(&[who("ann", "right")]);
    f.timeout = Duration::from_secs(30);
    let token = CancelToken::new();
    let mut page = typed(Url::parse_absolute(&format!("http://127.0.0.1:{port}/")).unwrap());
    page.cancel = Some(token.clone());
    let stop = std::thread::spawn(move || {
        reading.recv().unwrap();
        std::thread::sleep(Duration::from_millis(300));
        token.cancel();
    });
    let started = std::time::Instant::now();
    assert!(f.request(&page).is_err());
    assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    assert!(user.asked().is_empty());
    stop.join().unwrap();
}
