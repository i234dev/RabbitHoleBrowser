//! `Fetcher::preconnect`: the connection a first request then takes, and
//! everything that keeps one from being made.

mod support;

use std::io::{BufRead, BufReader, Write};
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
