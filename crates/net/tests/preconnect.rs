//! `Fetcher::preconnect`: the connection a first request then takes, and
//! everything that keeps one from being made.

mod support;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::Ordering;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use rabbithole_net::{transport, AccessPolicy, Destination, Fetcher, Initiator, LocalNetworkBroker, NetContext, PreconnectBudget, Request, Url};

const TRACKER: &str = "doubleclick.net";
const PLAIN: &str = "preconnect.test";

/// Names that lead to this machine, the same for every test of the file.
fn names() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| transport::install_test_hosts(&[TRACKER, PLAIN]).unwrap());
}

fn url(s: &str) -> Url {
    Url::parse_absolute(s).unwrap()
}

fn fetcher() -> Fetcher {
    names();
    support::isolate_cache();
    let mut f = Fetcher::isolated();
    f.timeout = Duration::from_secs(10);
    f
}

fn page() -> Initiator {
    Initiator::of(&url("http://page.test/"))
}

fn server() -> support::Server {
    support::serve(|_| support::ok("here"))
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn get(f: &Fetcher, url: Url) {
    let r = f.request(&Request::get(url).with_dest(Destination::Empty).from_client(page())).unwrap();
    assert_eq!(r.body, b"here");
}

#[test]
fn the_first_request_takes_the_connection_made_ahead() {
    let server = server();
    let f = fetcher();
    assert!(f.preconnect(&server.url("/named"), &page(), &PreconnectBudget::default()));
    until("no connection ahead of the request", || server.connections.load(Ordering::SeqCst) == 1);
    assert_eq!(server.hits(), 0, "nothing is sent");
    get(&f, server.url("/a"));
    assert_eq!(server.connections.load(Ordering::SeqCst), 1);
    assert!(!f.preconnect(&server.url("/"), &page(), &PreconnectBudget::default()), "one is waiting");
}

#[test]
fn a_brokered_preconnect_reaches_the_brokers_pool() {
    let server = server();
    let mut f = fetcher();
    f.network_broker = Some(Arc::new(LocalNetworkBroker { fetcher: fetcher() }));
    assert!(f.preconnect(&server.url("/"), &page(), &PreconnectBudget::default()));
    until("no connection ahead of the request", || server.connections.load(Ordering::SeqCst) == 1);
    get(&f, server.url("/a"));
    assert_eq!(server.connections.load(Ordering::SeqCst), 1);
}

#[test]
fn a_connection_the_server_dropped_unused_is_replaced() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (dropped_tx, dropped) = mpsc::channel();
    std::thread::spawn(move || {
        drop(listener.accept().unwrap());
        dropped_tx.send(()).unwrap();
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap() > 0 && !line.ends_with("\r\n\r\n") {}
        (&stream).write_all(support::ok("here").as_bytes()).unwrap();
    });
    let f = fetcher();
    let target = url(&format!("http://{address}/"));
    assert!(f.preconnect(&target, &page(), &PreconnectBudget::default()));
    dropped.recv_timeout(Duration::from_secs(10)).expect("a connection ahead");
    get(&f, target);
}

#[test]
fn what_a_request_would_refuse_is_not_connected_to() {
    let server = server();
    let port = server.addr.port();
    let f = fetcher();
    let budget = PreconnectBudget::default();
    let secure = Initiator::of(&url("https://page.test/"));
    for (target, client) in [
        (format!("ws://127.0.0.1:{port}/"), page()),
        (format!("ftp://127.0.0.1:{port}/"), page()),
        ("http://127.0.0.1:25/".to_string(), page()),
        // Mixed content.
        (format!("http://{PLAIN}:{port}/"), secure),
        (format!("http://ad.{TRACKER}:{port}/"), page()),
    ] {
        assert!(!f.preconnect(&url(&target), &client, &budget), "{target}");
    }
    let mut restricted = fetcher();
    restricted.net = NetContext::restricted(AccessPolicy::new(false, false, Vec::new()));
    assert!(!restricted.preconnect(&server.url("/"), &page(), &budget), "a local address under a policy");
    // With the blocker off the same tracker is connected to: it was the reason.
    let mut open = fetcher();
    open.block_trackers = false;
    assert!(open.preconnect(&url(&format!("http://ad.{TRACKER}:{port}/")), &page(), &budget));
    until("no connection", || server.connections.load(Ordering::SeqCst) > 0);
    assert_eq!(server.connections.load(Ordering::SeqCst), 1);
}

#[test]
fn a_document_has_six() {
    let server = server();
    let port = server.addr.port();
    let f = fetcher();
    let budget = PreconnectBudget::default();
    let to = |n: usize| url(&format!("http://h{n}.{PLAIN}:{port}/"));
    for n in 0..6 {
        assert!(f.preconnect(&to(n), &page(), &budget), "{n}");
    }
    assert!(!f.preconnect(&to(6), &page(), &budget));
    assert!(f.preconnect(&to(6), &page(), &PreconnectBudget::default()), "another document");
}

/// The first byte of the next connection, or None when it said nothing.
fn first_byte(listener: &TcpListener) -> Option<u8> {
    let (mut stream, _) = listener.accept().unwrap();
    stream.set_read_timeout(Some(Duration::from_millis(700))).unwrap();
    let mut byte = [0u8; 1];
    stream.read_exact(&mut byte).ok().map(|()| byte[0])
}

/// A host that wants HTTPS is greeted by TLS or not at all, whoever connects
/// ahead; where the request itself would go in clear (another site's page
/// may not learn what is known of the host) so does its connection.
#[test]
fn a_connection_ahead_goes_where_its_request_will() {
    const TLS: Option<u8> = Some(0x16);
    let own = Initiator::of(&url(&format!("http://www.{PLAIN}/")));
    for (client, brokered, expected) in [(own.clone(), false, TLS), (own, true, TLS), (page(), false, None)] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut f = fetcher();
        f.hsts.note(&url(&format!("https://strict.{PLAIN}/")), "max-age=1000");
        if brokered {
            let browser = f.clone();
            f = fetcher();
            f.network_broker = Some(Arc::new(LocalNetworkBroker { fetcher: browser }));
        }
        let target = url(&format!("http://strict.{PLAIN}:{}/", listener.local_addr().unwrap().port()));
        assert!(f.preconnect(&target, &client, &PreconnectBudget::default()));
        assert_eq!(first_byte(&listener), expected, "brokered {brokered}");
    }
}

/// Neither do the connections that several requests make at once.
#[test]
fn no_connection_of_a_burst_of_requests_is_in_clear() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, bytes) = mpsc::channel();
    std::thread::spawn(move || {
        while tx.send(first_byte(&listener)).is_ok() {}
    });
    let f = fetcher();
    f.hsts.note(&url(&format!("https://strict.{PLAIN}/")), "max-age=1000");
    let requests: Vec<Request> = (0..8).map(|n| Request::get(url(&format!("http://strict.{PLAIN}:{port}/{n}"))).with_dest(Destination::Empty).from_client(Initiator::of(&url(&format!("http://www.{PLAIN}/"))))).collect();
    assert!(f.request_many_with_url_lists(&requests, 8).iter().all(Result::is_err));
    let first: Vec<_> = std::iter::from_fn(|| bytes.recv_timeout(Duration::from_secs(2)).ok()).collect();
    assert!(!first.is_empty() && first.iter().all(|b| *b == Some(0x16)), "{first:?}");
}
