//! A restricted `NetContext` against local servers: one loopback endpoint
//! stands for "the public site" (`test_public`), the others are forbidden and
//! must never see a connection.

mod support;

use rabbithole_net::fetch::{Destination, HeaderProfile};
use rabbithole_net::transport::{connect_with, Alpn};
use rabbithole_net::{AccessPolicy, CredentialsMode, EventSource, FetchError, Fetcher, NetContext, Request, RequestMode, SseEvent, Url, WebSocket, WsEvent};
use std::net::SocketAddr;
use std::time::Duration;
use support::*;

const WAIT: Duration = Duration::from_secs(10);

fn restricted(policy: AccessPolicy) -> Fetcher {
    isolate_cache();
    let mut f = Fetcher::default().with_context(NetContext::restricted(policy));
    f.block_trackers = false;
    f.timeout = Duration::from_secs(5);
    f
}

fn public_only(public: &[SocketAddr]) -> Fetcher {
    restricted(AccessPolicy::new(false, false, Vec::new()).with_test_public(public.to_vec()))
}

fn url(s: &str) -> Url {
    Url::parse_absolute(s).unwrap()
}

fn file_url(path: &std::path::Path) -> Url {
    url(&format!("file:///{}", path.display().to_string().replace('\\', "/").trim_start_matches('/')))
}

#[track_caller]
fn refused<T: std::fmt::Debug>(result: Result<T, FetchError>, flag: &str) {
    match result {
        Err(FetchError::Other(m)) => assert!(m.contains(flag), "{m}"),
        other => panic!("expected a refusal naming {flag}, got {other:?}"),
    }
}

/// A public server whose `/301`.. paths redirect to `target`.
fn redirector(target: String) -> Server {
    serve(move |line| {
        let status = line.split(['/', ' ']).nth(2).unwrap_or("");
        match status {
            "301" | "302" | "303" | "307" | "308" => reply(&format!("{status} Moved"), &format!("Cache-Control: no-store\r\nLocation: {target}\r\n"), ""),
            _ => ok("public"),
        }
    })
}

#[test]
fn every_spelling_of_loopback_is_refused_before_connecting() {
    let forbidden = Forbidden::new();
    let port = forbidden.port();
    let fetcher = public_only(&[]);
    let policy = AccessPolicy::new(false, false, Vec::new());
    for host in ["127.0.0.1", "127.1", "0x7f000001", "2130706433", "017700000001", "[::1]", "[::ffff:127.0.0.1]", "localhost", "localhost.", "a.localhost", "0.0.0.0"] {
        let target = url(&format!("http://{host}:{port}/"));
        refused(fetcher.request(&Request::get(target)), "--allow-local");
        // The connector decides on its own, on the address it would use.
        let direct = connect_with("http", host, port, Alpn::Http1, Duration::from_secs(5), Some(&policy));
        let error = direct.err().unwrap_or_else(|| panic!("{host} connected"));
        // The Windows resolver does not know the abbreviated forms at all.
        let unresolved = cfg!(windows) && host.starts_with(|c: char| c.is_ascii_digit()) && host.parse::<std::net::Ipv4Addr>().is_err();
        assert!(unresolved || error.kind() == std::io::ErrorKind::PermissionDenied, "{host}: {error}");
    }
    forbidden.untouched();
}

#[test]
fn redirects_to_a_forbidden_address_are_refused_on_every_path() {
    let forbidden = Forbidden::new();
    let public = redirector(format!("http://127.0.0.1:{}/secret", forbidden.port()));
    let fetcher = public_only(&[public.addr]);
    assert_eq!(fetcher.request(&Request::get(public.url("/page"))).unwrap().body, b"public");
    let dir = std::env::temp_dir().join(format!("rh-access-download-{}", std::process::id()));
    for status in ["301", "302", "303", "307", "308"] {
        let path = format!("/{status}");
        let navigation = Request::get(public.url(&path)).with_dest(Destination::Document);
        refused(fetcher.request(&navigation), "--allow-local");
        refused(fetcher.request_stream(&navigation).map(|r| r.status), "--allow-local");
        let script = Request::get(public.url(&path)).with_mode(RequestMode::Cors, CredentialsMode::SameOrigin).with_referer(public.url("/page"));
        refused(fetcher.fetch_api(&script), "--allow-local");
        refused(fetcher.download(&navigation, &dir, |_, _| true), "--allow-local");
        let events = EventSource::connect(&fetcher, &public.url(&path), false, Some(&public.url("/page")), &rabbithole_net::Initiator::of(&public.url("/page")), None).unwrap();
        match events.next_event(WAIT) {
            Some(SseEvent::Error { .. }) => {}
            other => panic!("{other:?}"),
        }
        events.close();
        forbidden.untouched();
    }
    assert!(!dir.exists());
}

#[test]
fn a_redirect_to_a_file_never_reads_it() {
    let secret = std::env::temp_dir().join(format!("rh-access-secret-{}", std::process::id()));
    std::fs::write(&secret, "secret").unwrap();
    let public = redirector(file_url(&secret).to_string());
    for allow_file in [false, true] {
        let fetcher = restricted(AccessPolicy::new(false, allow_file, Vec::new()).with_test_public(vec![public.addr]));
        let navigation = Request::get(public.url("/302")).with_dest(Destination::Document);
        if let Ok(r) = fetcher.request(&navigation) {
            assert_eq!((r.status, r.body.as_slice()), (302, &b""[..]));
        }
        let script = Request::get(public.url("/302")).with_referer(public.url("/page"));
        assert!(fetcher.fetch_api(&script).is_err());
    }
    std::fs::remove_file(secret).unwrap();
}

#[test]
fn file_urls_are_for_the_operator_and_file_documents_only() {
    let secret = std::env::temp_dir().join(format!("rh-access-file-{}", std::process::id()));
    std::fs::write(&secret, "secret").unwrap();
    let file = file_url(&secret);
    let web = Request::get(file.clone()).with_referer(url("http://example.test/"));
    let dest = secret.with_extension("copy");

    let off = restricted(AccessPolicy::new(true, false, Vec::new()));
    refused(off.fetch(&file), "--allow-file");
    refused(off.request(&Request::get(file.clone())), "--allow-file");

    let on = restricted(AccessPolicy::new(false, true, Vec::new()));
    assert_eq!(on.fetch(&file).unwrap().body, b"secret");
    assert_eq!(on.request(&Request::get(file.clone()).with_referer(file.clone())).unwrap().body, b"secret");
    refused(on.request(&web), "--allow-file");
    refused(on.fetch_api(&web), "--allow-file");
    refused(on.request_stream(&web).map(|r| r.status), "--allow-file");
    refused(on.download(&web, &dest, |_, _| true), "--allow-file");
    let mut opaque = Request::get(file.clone());
    opaque.set_client(rabbithole_net::Initiator::default());
    refused(on.request(&opaque), "--allow-file");
    assert!(!dest.exists());

    // Without a policy the operator still reads files and web documents never.
    let plain = Fetcher::isolated();
    refused(plain.request(&web), "Not allowed to load local resource");
    assert_eq!(plain.fetch(&file).unwrap().body, b"secret");
    std::fs::remove_file(secret).unwrap();
}

#[test]
fn websockets_are_refused_before_connecting() {
    let forbidden = Forbidden::new();
    let fetcher = public_only(&[]);
    for target in [format!("ws://127.0.0.1:{}/", forbidden.port()), format!("wss://localhost:{}/", forbidden.port())] {
        let socket = WebSocket::connect(&fetcher, &url(&target), &[], &rabbithole_net::Initiator::of(&url("http://example.test/")), None).unwrap();
        match socket.next_event(WAIT) {
            Some(WsEvent::Error(m)) => assert!(m.contains("--allow-local"), "{m}"),
            other => panic!("{other:?}"),
        }
    }
    forbidden.untouched();
}

#[test]
fn no_preflight_reaches_a_forbidden_host() {
    let forbidden = Forbidden::new();
    let public = serve(|_| ok("public"));
    let fetcher = public_only(&[public.addr]);
    let request = Request::get(url(&format!("http://127.0.0.1:{}/api", forbidden.port())))
        .with_mode(RequestMode::Cors, CredentialsMode::SameOrigin)
        .with_referer(public.url("/page"))
        .with_header("X-Custom", "1");
    refused(fetcher.fetch_api(&request), "--allow-local");
    forbidden.untouched();
}

#[test]
fn robots_fetches_obey_the_policy() {
    let forbidden = Forbidden::new();
    let target = format!("http://127.0.0.1:{}/robots.txt", forbidden.port());
    let public = serve(move |line| {
        if line.contains("/robots.txt") {
            reply("302 Found", &format!("Cache-Control: no-store\r\nLocation: {target}\r\n"), "")
        } else {
            ok("public")
        }
    });
    let mut fetcher = public_only(&[public.addr]);
    fetcher.set_header_profile(HeaderProfile::Bot);
    let page = Request::get(public.url("/page")).with_dest(Destination::Document);
    assert_eq!(fetcher.request(&page).unwrap().body, b"public");
    assert_eq!(public.hits(), 2);
    let local = Request::get(url(&format!("http://127.0.0.1:{}/", forbidden.port()))).with_dest(Destination::Document);
    refused(fetcher.request(&local), "--allow-local");
    forbidden.untouched();
}

#[test]
fn background_revalidation_stays_inside_the_policy() {
    let forbidden = Forbidden::new();
    let target = format!("http://127.0.0.1:{}/secret", forbidden.port());
    let served = std::sync::atomic::AtomicUsize::new(0);
    let public = serve(move |_| {
        if served.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            reply("200 OK", "Cache-Control: max-age=0, stale-while-revalidate=600\r\nETag: \"v1\"\r\n", "stale")
        } else {
            reply("302 Found", &format!("Cache-Control: no-store\r\nLocation: {target}\r\n"), "")
        }
    });
    let fetcher = public_only(&[public.addr]);
    let request = Request::get(public.url("/swr")).with_dest(Destination::Image);
    assert_eq!(fetcher.request(&request).unwrap().body, b"stale");
    assert_eq!(fetcher.request(&request).unwrap().body, b"stale");
    let started = std::time::Instant::now();
    while public.hits() < 2 {
        assert!(started.elapsed() < WAIT, "no revalidation");
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(500));
    forbidden.untouched();
}

#[test]
fn the_domain_allowlist_covers_redirects() {
    let other = Forbidden::new();
    let public = redirector(format!("http://localhost:{}/", other.port()));
    let fetcher = restricted(AccessPolicy::new(true, false, vec!["127.0.0.1".into()]));
    assert_eq!(fetcher.request(&Request::get(public.url("/page"))).unwrap().body, b"public");
    refused(fetcher.request(&Request::get(public.url("/302"))), "not in the domain allowlist");
    fetcher.net.access().unwrap().narrow(vec!["example.test".into()]);
    refused(fetcher.request(&Request::get(public.url("/page"))), "not in the domain allowlist");
    let socket = WebSocket::connect(&fetcher, &url(&format!("ws://{}/", public.addr)), &[], &rabbithole_net::Initiator::Browser, None).unwrap();
    match socket.next_event(WAIT) {
        Some(WsEvent::Error(m)) => assert!(m.contains("not in the domain allowlist"), "{m}"),
        other => panic!("{other:?}"),
    }
    other.untouched();
}

#[test]
fn a_refused_origin_is_not_remembered_as_having_no_robots_rules() {
    let public = serve(|line| ok(if line.contains("/robots.txt") { "User-agent: *\nDisallow: /" } else { "public" }));
    let mut fetcher = public_only(&[public.addr]);
    fetcher.set_header_profile(HeaderProfile::Bot);
    let page = Request::get(public.url("/page")).with_dest(Destination::Document);
    fetcher.net.access().unwrap().narrow(vec!["example.test".into()]);
    refused(fetcher.request(&page), "not in the domain allowlist");
    fetcher.net.access().unwrap().narrow(Vec::new());
    assert!(matches!(fetcher.request(&page), Err(FetchError::Robots(_))));
}

#[test]
fn pools_belong_to_their_context_and_no_policy_reaches_local_servers() {
    isolate_cache();
    let server = serve(|_| ok("local"));
    let mut plain = Fetcher::default();
    plain.block_trackers = false;
    let request = Request::get(server.url("/"));
    assert_eq!(plain.request(&request).unwrap().body, b"local");
    assert_eq!(plain.request(&request).unwrap().body, b"local");
    assert_eq!(server.connections.load(std::sync::atomic::Ordering::SeqCst), 1);
    refused(public_only(&[]).request(&request), "--allow-local");
    assert_eq!(public_only(&[server.addr]).request(&request).unwrap().body, b"local");
    assert_eq!(restricted(AccessPolicy::new(true, false, Vec::new())).request(&request).unwrap().body, b"local");
    assert_eq!(server.connections.load(std::sync::atomic::Ordering::SeqCst), 3);
    assert_eq!(server.hits(), 4);
}

/// Only on a machine with a public address of its own: a service listening on
/// every interface must not be reachable through it.
#[test]
fn a_public_address_of_this_machine_is_refused() {
    let mut ran = false;
    // Connecting a UDP socket to a documentation address sends nothing; it
    // only reveals the source address the default route would use.
    for (any, probe) in [("0.0.0.0:0", "192.0.2.1:9"), ("[::]:0", "[2001:db8::1]:9")] {
        let Ok(socket) = std::net::UdpSocket::bind(any) else { continue };
        if socket.connect(probe).is_err() {
            continue;
        }
        let own = socket.local_addr().unwrap().ip();
        if !rabbithole_net::is_public_ip(own) {
            continue;
        }
        let service = std::net::TcpListener::bind((own, 0)).unwrap();
        service.set_nonblocking(true).unwrap();
        let addr = service.local_addr().unwrap();
        let target = url(&format!("http://{addr}/"));
        refused(public_only(&[]).request(&Request::get(target)), "--allow-local");
        let direct = connect_with("http", &own.to_string(), addr.port(), Alpn::Http1, Duration::from_secs(5), Some(&AccessPolicy::new(false, false, Vec::new())));
        assert_eq!(direct.err().unwrap().kind(), std::io::ErrorKind::PermissionDenied);
        Forbidden(service).untouched();
        ran = true;
    }
    if !ran {
        eprintln!("not run: this machine has no public address of its own");
    }
}
