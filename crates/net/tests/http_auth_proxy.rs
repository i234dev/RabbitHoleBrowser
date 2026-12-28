//! A proxy that asks who the user is. One test: the proxy comes from the
//! environment of the process.

use rabbithole_net::{transport::base64_encode, AuthPrompt, AuthQuestion, Credentials, Destination, Fetcher, Initiator, Request, Url};
use rabbithole_net::local_network::{AddressSpace, LocalNetwork, Permission, PermissionScope};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Default)]
struct User(Mutex<Vec<Option<Credentials>>>, Mutex<Vec<AuthQuestion>>);

impl AuthPrompt for User {
    fn ask(&self, question: &AuthQuestion) -> Option<Credentials> {
        self.1.lock().unwrap().push(question.clone());
        self.0.lock().unwrap().pop().flatten()
    }
}

#[derive(Default)]
struct Grants(AtomicBool);

impl Permission for Grants {
    fn allows(&self, origin: &str, space: AddressSpace, _: bool, _: &PermissionScope) -> bool {
        origin == "https://page.example" && space == AddressSpace::Local && self.0.load(SeqCst)
    }
}

#[test]
fn a_proxy_is_answered_and_its_password_goes_to_it_alone() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen: Arc<Mutex<Vec<(String, Option<String>, bool)>>> = Arc::default();
    let log = seen.clone();
    let right = format!("Basic {}", base64_encode(b"ann:right"));
    let accepted = right.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut lines = Vec::new();
            loop {
                let mut line = String::new();
                if !matches!(reader.read_line(&mut line), Ok(n) if n > 0) || line.trim().is_empty() { break; }
                lines.push(line.trim().to_string());
            }
            let Some(first) = lines.first().cloned() else { continue };
            let header = |name: &str| lines.iter().find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim().to_string()));
            let login = header("proxy-authorization");
            // (Somebody on the way, or a proxy, that wants one kind or the other.)
            if let Some(kind) = ["Digest realm=\"d\", nonce=\"n\", qop=\"auth\"", "Basic realm=\"d\""].into_iter().find(|kind| first.contains(&format!("/{}-only", kind.split(' ').next().unwrap().to_ascii_lowercase()))) {
                let ok = login.as_deref().is_some_and(|login| login.starts_with(&kind[..5]));
                log.lock().unwrap().push((first, login, false));
                let _ = stream.write_all(if ok {
                    "HTTP/1.1 200 OK\r\nCache-Control: no-store\r\nContent-Length: 2\r\nConnection: close\r\n\r\nin".to_string()
                } else {
                    format!("HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: {kind}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                }.as_bytes());
                continue;
            }
            // (A server behind it that sends such an answer itself.)
            let ok = login.as_deref() == Some(&accepted) && !first.contains("/refuses");
            log.lock().unwrap().push((first.clone(), login, header("authorization").is_some()));
            let _ = stream.write_all(match (ok, first.starts_with("CONNECT")) {
                (false, _) => "HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"p\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                // The tunnel leads nowhere.
                (true, true) => "HTTP/1.1 200 OK\r\n\r\n",
                (true, false) => "HTTP/1.1 200 OK\r\nCache-Control: no-store\r\nContent-Length: 2\r\nConnection: close\r\n\r\nin",
            }.as_bytes());
        }
    });
    // (In this order: on Windows both spellings are one variable.)
    for name in ["NO_PROXY", "no_proxy", "http_proxy", "https_proxy"] { std::env::remove_var(name); }
    for name in ["HTTP_PROXY", "HTTPS_PROXY"] { std::env::set_var(name, format!("http://127.0.0.1:{port}")); }
    let user = Arc::new(User::default());
    let mut f = Fetcher::isolated();
    f.timeout = Duration::from_secs(5);
    f.auth_prompt = Some(user.clone());
    let typed = |url: &str| Request::get(Url::parse_absolute(url).unwrap()).from_client(Initiator::Browser);

    // Refused by the user: for a tunnel an error, never the proxy's page
    // under the site's name.
    let error = f.request(&typed("https://site.example/")).unwrap_err().to_string();
    assert!(error.contains("proxy asks"), "{error}");
    // A part of a page does not ask.
    user.1.lock().unwrap().clear();
    let image = typed("http://site.example/i.png").with_dest(Destination::Image);
    assert!(matches!(f.request(&image), Err(rabbithole_net::FetchError::Http(407))));
    assert!(user.1.lock().unwrap().is_empty());

    user.0.lock().unwrap().extend([Credentials::new("ann", "right"), Credentials::new("ann", "wrong")]);
    seen.lock().unwrap().clear();
    let page = f.request(&typed("http://me:mine@site.example/p")).unwrap();
    assert_eq!((page.status, page.body.as_slice()), (200, &b"in"[..]));
    let asked = std::mem::take(&mut *user.1.lock().unwrap());
    assert_eq!(asked.iter().map(|q| (q.proxy, q.again, q.host.clone())).collect::<Vec<_>>(), [(true, false, format!("127.0.0.1:{port}")), (true, true, format!("127.0.0.1:{port}"))]);
    // A page's picture whose server says the same undoes nothing.
    let picture = typed("http://site.example/refuses").with_dest(Destination::Image);
    assert!(matches!(f.request(&picture), Err(rabbithole_net::FetchError::Http(407))));
    assert_eq!(f.request(&typed("http://site.example/p")).unwrap().status, 200);
    assert!(user.1.lock().unwrap().is_empty());
    // Known now, for tunnels as well; and the address given to the proxy
    // has no password in it.
    let _ = f.request(&typed("https://site.example/"));
    assert!(user.1.lock().unwrap().is_empty());
    let log_in = seen.clone();
    let seen = seen.lock().unwrap();
    assert!(seen.iter().all(|(line, _, own)| !line.contains("mine") && !own), "{seen:?}");
    let last = seen.iter().rfind(|(line, _, _)| line.starts_with("CONNECT")).unwrap();
    assert_eq!((last.0.as_str(), last.1.as_deref()), ("CONNECT site.example:443 HTTP/1.1", Some(right.as_str())));
    drop(seen);

    // The rule for local addresses changes nothing of that: the proxy gets
    // the names, which mean nothing here, and plain requests as they are.
    let grants = Arc::new(Grants::default());
    let network = LocalNetwork::new(grants.clone());
    let mut page = f.clone();
    page.local_network = Some(network.clone());
    let lines = || std::mem::take(&mut *log_in.lock().unwrap()).into_iter().map(|(line, ..)| line).collect::<Vec<_>>();
    let shown = |url: &str| network.delivered(&Url::parse_absolute(url).unwrap(), Some("proxy:public".parse().unwrap()), true, true);
    let part = |of: &str, url: &str| page.request(&Request::get(Url::parse_absolute(url).unwrap()).from_client(Initiator::of(&Url::parse_absolute(of).unwrap())).with_dest(Destination::Image));
    lines();
    shown("http://page.example/");
    assert_eq!(part("http://page.example/", "http://site.example/i.png").unwrap().status, 200);
    let _ = part("http://page.example/", "https://site.example/i.png");
    assert!(part("http://page.example/", "http://10.0.0.9/i.png").is_err());
    let sent = lines();
    assert_eq!(sent[0], "GET http://site.example/i.png HTTP/1.1");
    assert!(sent.len() > 1 && sent[1..].iter().all(|line| line == "CONNECT site.example:443 HTTP/1.1"), "{sent:?}");
    // What the host itself says is still asked about.
    shown("https://page.example/");
    for url in ["http://10.0.0.9/i.png", "http://printer.local/i.png"] {
        grants.0.store(false, SeqCst);
        assert!(part("https://page.example/", url).is_err());
        assert!(lines().is_empty());
        grants.0.store(true, SeqCst);
        assert_eq!(part("https://page.example/", url).unwrap().status, 200);
        assert_eq!(lines(), [format!("GET {url} HTTP/1.1")]);
    }

    // Given for Digest, the password is not sent readable to whoever asks for
    // Basic: a picture gets the refusal, for a page the user is asked.
    log_in.lock().unwrap().clear();
    user.0.lock().unwrap().push(Credentials::new("ann", "digest-only"));
    assert_eq!(f.request(&typed("http://site.example/digest-only")).unwrap().status, 200);
    assert_eq!(user.1.lock().unwrap().len(), 1);
    let picture = typed("http://site.example/basic-only").with_dest(Destination::Image);
    assert!(matches!(f.request(&picture), Err(rabbithole_net::FetchError::Http(407))));
    assert_eq!(user.1.lock().unwrap().len(), 1);
    assert!(matches!(f.request(&typed("http://site.example/basic-only")), Err(rabbithole_net::FetchError::Http(407))));
    let asked = std::mem::take(&mut *user.1.lock().unwrap());
    assert_eq!(asked.iter().map(|q| (q.proxy, q.again)).collect::<Vec<_>>(), [(true, false); 2]);
    let readable = |login: &Option<String>| login.as_deref().is_some_and(|login| login.starts_with("Basic") && login != right);
    assert!(!log_in.lock().unwrap().iter().any(|(_, login, _)| readable(login)), "{:?}", log_in.lock().unwrap());
    // The refused question took nothing away.
    assert_eq!(f.request(&typed("http://site.example/digest-only")).unwrap().status, 200);
    assert!(user.1.lock().unwrap().is_empty());
    // Asked for Basic and given, it goes.
    user.0.lock().unwrap().push(Credentials::new("ann", "digest-only"));
    assert_eq!(f.request(&typed("http://site.example/basic-only")).unwrap().status, 200);
}
