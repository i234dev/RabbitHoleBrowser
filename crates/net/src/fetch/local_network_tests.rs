//! Exercise the real Fetch redirect loop against a memory cache. No DNS,
//! wall-clock sleeps or remote hosts are required.
use super::*;
use crate::local_network::{LocalNetwork, Permission};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};

fn url(text: &str) -> Url { Url::parse_absolute(text).unwrap() }

struct Grants(AtomicBool);

impl Permission for Grants {
    fn allows(&self, origin: &str, space: AddressSpace, _: bool, _: &crate::local_network::PermissionScope) -> bool {
        origin == "https://page.test" && space == AddressSpace::Local && self.0.load(SeqCst)
    }
}

fn fixture() -> (Fetcher, Arc<Grants>) {
    let grants = Arc::new(Grants(AtomicBool::new(false)));
    let policy = LocalNetwork::new(grants.clone());
    policy.delivered(&url("https://page.test/"), Some("192.0.2.1".parse().unwrap()), true, true);
    let mut fetcher = Fetcher::isolated();
    fetcher.local_network = Some(policy);
    fetcher.block_trackers = false;
    (fetcher, grants)
}

fn store(fetcher: &Fetcher, address: &str, peer: Option<&str>, to: Option<&str>) {
    let mut headers = vec![("cache-control".to_string(), "max-age=600".to_string())];
    if let Some(to) = to {
        headers.push(("location".into(), to.into()));
    }
    let now = cache::now_secs();
    assert!(fetcher.net.cache.as_ref().unwrap().store_request::<String>(
        address, "GET", if to.is_some() { 302 } else { 200 }, &[], &headers,
        b"body".to_vec(), now, now, peer.map(|s| s.parse().unwrap()),
    ));
}

fn ask(address: &str) -> Request {
    Request::get(url(address)).with_cache_mode(CacheMode::OnlyIfCached).from_client(Initiator::of(&url("https://page.test/")))
}

fn denied(fetcher: &Fetcher, req: &Request) {
    assert!(matches!(fetcher.run_hops(req, false), Err(FetchError::Other(why)) if why == DENIED));
}

#[test]
fn cache_hits_and_redirects_check_the_stored_peer_on_every_load() {
    let (fetcher, grants) = fixture();
    let first = "https://page.test/go";
    let last = "https://public-name.test/end";
    store(&fetcher, first, Some("192.0.2.1"), Some(last));
    store(&fetcher, last, Some("10.0.0.1"), None);
    for dest in [Destination::Empty, Destination::Image, Destination::Script, Destination::Frame,
        Destination::IFrame, Destination::Worker, Destination::SharedWorker, Destination::Document] {
        let request = ask(first).with_dest(dest);
        denied(&fetcher, &request);
        grants.0.store(true, SeqCst);
        let result = fetcher.run_hops(&request, false).unwrap();
        assert_eq!(result.peer, Some("10.0.0.1".parse().unwrap()));
        assert_eq!(result.url, url(last));
        grants.0.store(false, SeqCst);
        denied(&fetcher, &request);
    }
    let worker = ask(last).with_dest(Destination::Worker).with_metadata("serviceworker", None);
    denied(&fetcher, &worker);
    let script = ask(last).with_dest(Destination::Empty).with_mode(RequestMode::NoCors, CredentialsMode::Omit);
    denied(&fetcher, &script);
    grants.0.store(true, SeqCst);
    assert!(fetcher.run_hops(&script, false).is_ok());
    store(&fetcher, last, Some("::1"), None);
    denied(&fetcher, &script);
    store(&fetcher, last, None, None);
    assert!(matches!(fetcher.run_hops(&script, false), Err(FetchError::Other(why)) if why.contains("only-if-cached")));
}

#[test]
fn a_redirect_handoff_does_not_restore_the_privileges_of_a_typed_url() {
    let (fetcher, grants) = fixture();
    let page = "https://page.test/go";
    let local = "https://private.test/";
    store(&fetcher, page, Some("192.0.2.3"), Some(local));
    store(&fetcher, local, Some("fd00::7"), None);
    let mut request = ask(page).from_client(Initiator::Browser);
    denied(&fetcher, &request);
    let next = Arc::new(Mutex::new(None));
    let out = next.clone();
    request.redirect_handoff = Some(RedirectHandoff(Arc::new(move |step| {
        *out.lock().unwrap() = Some(step.request.clone());
        true
    })));
    assert!(matches!(fetcher.run_hops(&request, false), Err(FetchError::Other(s)) if s == REDIRECT_HANDED_OFF));
    let next = next.lock().unwrap().take().unwrap();
    denied(&fetcher, &next);
    grants.0.store(true, SeqCst);
    assert!(fetcher.run_hops(&next, false).is_ok());
    grants.0.store(false, SeqCst);
    assert!(fetcher.run_hops(&ask(local).from_client(Initiator::Browser), false).is_ok());
}

#[test]
fn the_document_of_a_tab_loads_whoever_asked_and_nothing_else_does() {
    let (fetcher, _) = fixture();
    let (first, local) = ("https://page.test/go", "https://private.test/");
    store(&fetcher, first, Some("192.0.2.3"), Some(local));
    store(&fetcher, local, Some("10.0.0.7"), None);
    let clients = [Initiator::Browser, Initiator::of(&url("https://page.test/")), Initiator::of(&url("https://other.test/")), Initiator::default()];
    for client in clients {
        for address in [first, local] {
            let mut request = ask(address).from_client(client.clone());
            request.main_navigation = true;
            assert!(fetcher.run_hops(&request, false).is_ok(), "{client:?} {address}");
            // Neither a part of a page nor another kind of request is one.
            let mut part = fetcher.clone();
            part.framed = true;
            denied(&part, &request);
            denied(&fetcher, &request.clone().with_dest(Destination::IFrame));
            denied(&fetcher, &request.with_dest(Destination::Image));
        }
    }
}

#[test]
fn a_frame_of_the_document_is_as_local_as_its_last_answer() {
    let (fetcher, _) = fixture();
    let network = fetcher.local_network.clone().unwrap();
    network.delivered(&url("https://page.test/"), Some("10.0.0.1".parse().unwrap()), true, true);
    let (start, frame, data) = ("https://start.test/", "https://frame.test/", "https://data.test/");
    store(&fetcher, start, Some("10.0.0.2"), Some(frame));
    store(&fetcher, frame, Some("10.0.0.3"), None);
    store(&fetcher, data, Some("10.0.0.4"), None);
    let by = |client: &str| ask(data).with_dest(Destination::Image).from_client(Initiator::of(&url(client)));
    denied(&fetcher, &by(frame));
    // Its text alone makes no document.
    fetcher.run_hops(&ask(frame).with_dest(Destination::Empty), false).unwrap();
    denied(&fetcher, &by(frame));
    fetcher.run_hops(&ask(start).with_dest(Destination::IFrame), false).unwrap();
    assert!(fetcher.run_hops(&by(frame), false).is_ok());
    denied(&fetcher, &by(start));
}

#[test]
fn a_redirect_followed_for_a_worker_counts_as_one_of_the_chain() {
    let (fetcher, _) = fixture();
    let local = "https://private.test/";
    store(&fetcher, local, Some("10.0.0.7"), None);
    let step = |from: &[AddressSpace]| {
        let mut request = ask("https://page.test/go").from_client(Initiator::Browser);
        for space in from { request.follow_known_redirect(&url(local), *space); }
        request
    };
    for from in [&[AddressSpace::Local][..], &[AddressSpace::Loopback, AddressSpace::Local]] {
        assert!(fetcher.run_hops(&step(from), false).is_ok(), "{from:?}");
    }
    for from in [&[AddressSpace::Public][..], &[AddressSpace::Public, AddressSpace::Local], &[AddressSpace::Local, AddressSpace::Public]] {
        denied(&fetcher, &step(from));
    }
}

#[test]
fn only_a_service_worker_script_says_where_a_worker_comes_from() {
    let (fetcher, _) = fixture();
    let network = fetcher.local_network.clone().unwrap();
    let origin = "https://page.test";
    let page = url("https://page.test/");
    network.delivered(&page, Some("10.0.0.1".parse().unwrap()), true, true);
    let script = "https://page.test/sw.js";
    let fetch = |path: &str, dest: Destination, header: bool| {
        let mut request = ask(path).with_dest(dest);
        if header { request = request.with_header("Service-Worker", "script"); }
        fetcher.run_hops(&request, false).unwrap();
        network.worker_space(origin)
    };
    store(&fetcher, script, Some("10.0.0.1"), None);
    assert_eq!(fetch(script, Destination::Script, false), AddressSpace::Public);
    assert_eq!(fetch(script, Destination::Empty, true), AddressSpace::Public);
    assert_eq!(fetch(script, Destination::Script, true), AddressSpace::Local);
    store(&fetcher, script, Some("192.0.2.1"), None);
    assert_eq!(fetch(script, Destination::Script, true), AddressSpace::Public, "an update");
}

#[test]
fn cleartext_exception_requires_a_local_address_and_an_actual_grant() {
    let (fetcher, grants) = fixture();
    for target in ["http://device.local/", "http://192.168.0.8/"] {
        let request = ask(target).with_dest(Destination::Empty);
        store(&fetcher, target, Some("192.168.0.8"), None);
        denied(&fetcher, &request);
        grants.0.store(true, SeqCst);
        assert!(fetcher.run_hops(&request, false).is_ok());
        store(&fetcher, target, Some("192.0.2.4"), None);
        denied(&fetcher, &request);
        grants.0.store(false, SeqCst);
    }
    let req = ask("http://device.local.test/").with_dest(Destination::Empty);
    assert!(matches!(fetcher.run_hops(&req, false), Err(FetchError::Other(s)) if s.contains("Mixed Content")));
}

#[test]
fn explicit_local_target_is_a_constraint_and_never_a_grant() {
    let (fetcher, grants) = fixture();
    for target in ["http://device.test/", "https://device.test/"] {
        let mut req = ask(target).with_dest(Destination::Empty);
        req.target_address_space = Some(AddressSpace::Local);
        store(&fetcher, target, Some("10.1.2.3"), None);
        denied(&fetcher, &req);
        grants.0.store(true, SeqCst);
        assert!(fetcher.run_hops(&req, false).is_ok());
        for peer in ["192.0.2.1", "::1"] {
            store(&fetcher, target, Some(peer), None);
            denied(&fetcher, &req);
        }
        grants.0.store(false, SeqCst);
    }
}

/// A user who is asked: `answer` says what happens then.
struct User<F> {
    asked: AtomicUsize,
    known: Mutex<Option<bool>>,
    answer: F,
}

impl<F: Fn() -> bool + Send + Sync> Permission for User<F> {
    fn decision(&self, _: &str, _: AddressSpace) -> Option<bool> { *self.known.lock().unwrap() }
    fn allows(&self, origin: &str, space: AddressSpace, may_prompt: bool, _: &crate::local_network::PermissionScope) -> bool {
        if let Some(known) = self.decision(origin, space) { return known; }
        if !may_prompt { return false; }
        self.asked.fetch_add(1, SeqCst);
        let answer = (self.answer)();
        *self.known.lock().unwrap() = Some(answer);
        answer
    }
}

fn visited<F: Fn() -> bool + Send + Sync + 'static>(answer: F) -> (Fetcher, LocalNetwork, Arc<User<F>>) {
    let user = Arc::new(User { asked: AtomicUsize::new(0), known: Mutex::new(None), answer });
    let policy = LocalNetwork::new(user.clone());
    policy.delivered(&url("https://page.test/"), Some("192.0.2.1".parse().unwrap()), true, true);
    let mut fetcher = Fetcher::isolated();
    fetcher.local_network = Some(policy.clone());
    fetcher.block_trackers = false;
    (fetcher, policy, user)
}

fn from_page(address: &str) -> Request {
    Request::get(url(address)).from_client(Initiator::of(&url("https://page.test/"))).with_dest(Destination::Image)
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// What each connection to a local server sent, up to the end of its headers.
fn listen(listener: std::net::TcpListener) -> Arc<Mutex<Vec<Vec<u8>>>> {
    use std::io::{Read as _, Write as _};
    let seen: Arc<Mutex<Vec<Vec<u8>>>> = Arc::default();
    let log = seen.clone();
    std::thread::spawn(move || for mut conn in listener.incoming().flatten() {
        let (mut got, mut byte) = (Vec::new(), [0; 1]);
        while !got.ends_with(b"\r\n\r\n") && matches!(conn.read(&mut byte), Ok(1)) { got.push(byte[0]); }
        let answers = !got.is_empty();
        log.lock().unwrap().push(got);
        if answers { let _ = conn.write_all(b"HTTP/1.1 200 OK\r\nCache-Control: max-age=600\r\nContent-Type: image/png\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"); }
    });
    seen
}

fn until(mut done: impl FnMut() -> bool) -> bool {
    let end = std::time::Instant::now() + Duration::from_secs(10);
    while !done() {
        if std::time::Instant::now() > end { return false; }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}

fn why<T>(result: Result<T, FetchError>) -> String {
    match result { Err(FetchError::Other(why)) => why, Err(other) => format!("other: {other}"), Ok(_) => "an answer".into() }
}

#[test]
fn nobody_at_the_address_is_no_question() {
    let (fetcher, _, user) = visited(|| true);
    let port = free_port();
    for host in ["localhost", "127.0.0.1"] {
        let address = format!("http://{host}:{port}/");
        assert_eq!(why(fetcher.request(&from_page(&address))), NOBODY);
        let socket = url(&address.replace("http", "ws"));
        let page = Initiator::of(&url("https://page.test/"));
        let error = crate::websocket::connect_raw(&fetcher, &socket, &[], &page, &crate::client::CancelToken::new()).err().unwrap();
        assert_eq!(error, NOBODY);
    }
    assert_eq!((user.asked.load(SeqCst), *user.known.lock().unwrap()), (0, None), "asked, or remembered");
}

#[test]
fn a_server_sees_an_empty_connection_before_the_answer_and_the_request_after() {
    for allow in [true, false] {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://127.0.0.1:{}/x", listener.local_addr().unwrap().port());
        let seen = listen(listener);
        let at_question = seen.clone();
        let (fetcher, _, user) = visited(move || {
            assert!(until(|| !at_question.lock().unwrap().is_empty()));
            assert_eq!(*at_question.lock().unwrap(), [Vec::<u8>::new()], "something was sent");
            allow
        });
        let result = fetcher.request(&from_page(&address));
        assert_eq!(user.asked.load(SeqCst), 1);
        if allow {
            assert_eq!(result.unwrap().body, b"ok");
            assert!(seen.lock().unwrap()[1].starts_with(b"GET /x "));
        } else {
            assert_eq!(why(result), DENIED);
            assert_eq!(seen.lock().unwrap().len(), 1);
        }
        // What the user said counts from then on: no more empty connections.
        let _ = fetcher.request(&from_page(&format!("{address}?again")));
        assert_eq!((user.asked.load(SeqCst), seen.lock().unwrap().iter().filter(|got| got.is_empty()).count()), (1, 1));
    }
}

#[test]
fn a_server_that_leaves_while_the_user_is_asked_is_an_ordinary_failure() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://127.0.0.1:{}/", listener.local_addr().unwrap().port());
    let held = Mutex::new(Some(listener));
    let (fetcher, _, user) = visited(move || { held.lock().unwrap().take(); true });
    assert!(matches!(fetcher.request(&from_page(&address)), Err(FetchError::Io(_))));
    assert_eq!(user.asked.load(SeqCst), 1);
}

#[test]
fn a_stored_answer_asks_only_while_its_server_is_there() {
    let (fetcher, _, user) = visited(|| false);
    let address = format!("https://public-name.test:{}/", free_port());
    store(&fetcher, &address, Some("127.0.0.1"), None);
    assert_eq!(why(fetcher.run_hops(&ask(&address), false)), NOBODY);
    assert_eq!(user.asked.load(SeqCst), 0);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("https://public-name.test:{}/", listener.local_addr().unwrap().port());
    let _seen = listen(listener);
    store(&fetcher, &address, Some("127.0.0.1"), None);
    assert_eq!(why(fetcher.run_hops(&ask(&address), false)), DENIED);
    assert_eq!(user.asked.load(SeqCst), 1);
}

#[test]
fn a_page_that_tries_many_ports_runs_out_of_connections() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let served = format!("http://127.0.0.1:{}/", listener.local_addr().unwrap().port());
    let seen = listen(listener);
    let (fetcher, policy, user) = visited(|| false);
    let ports: Vec<_> = (0..60).map(|_| std::net::TcpListener::bind("127.0.0.1:0").unwrap()).collect();
    let addresses: Vec<_> = ports.iter().map(|l| format!("http://127.0.0.1:{}/", l.local_addr().unwrap().port())).collect();
    drop(ports);
    std::thread::scope(|scope| for some in addresses.chunks(6) {
        let fetcher = &fetcher;
        scope.spawn(move || for address in some { assert_eq!(why(fetcher.request(&from_page(address))), NOBODY); });
    });
    // Too many already: one that does serve looks the same, also to a frame.
    let mut frame = fetcher.clone();
    frame.local_network = Some(policy.child());
    for fetcher in [&fetcher, &frame] { assert_eq!(why(fetcher.request(&from_page(&served))), NOBODY); }
    assert_eq!((user.asked.load(SeqCst), seen.lock().unwrap().len()), (0, 0));
    policy.delivered(&url("https://page.test/"), Some("192.0.2.1".parse().unwrap()), true, true);
    assert_eq!(why(fetcher.request(&from_page(&served))), DENIED);
    assert_eq!(user.asked.load(SeqCst), 1);
}

#[test]
fn a_page_that_leaves_connects_no_more() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://127.0.0.1:{}/", listener.local_addr().unwrap().port());
    let seen = listen(listener);
    let (fetcher, policy, user) = visited(|| true);
    let check = policy.request(&Initiator::of(&url("https://page.test/")), false, None);
    let turns: Vec<_> = (1..=2).map(|port| check.probe(([127, 0, 0, 1], port).into()).expect("a turn")).collect();
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| fetcher.request(&from_page(&address)));
        std::thread::sleep(Duration::from_millis(200));
        assert!(!waiting.is_finished(), "two at once");
        policy.forget_document();
        assert!(waiting.join().unwrap().is_err());
    });
    drop(turns);
    assert_eq!((user.asked.load(SeqCst), seen.lock().unwrap().len()), (0, 0));
}
