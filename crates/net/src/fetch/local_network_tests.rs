//! Exercise the real Fetch redirect loop against a memory cache. No DNS,
//! wall-clock sleeps or remote hosts are required.
use super::*;
use crate::local_network::{LocalNetwork, Permission};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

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
