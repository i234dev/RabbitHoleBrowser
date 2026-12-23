//! A public-looking name that resolves to a local address (DNS rebinding).
//! Own binary: the resolver rules are process-wide.

mod support;

use rabbithole_net::{AccessPolicy, FetchError, Fetcher, NetContext, Request, Url, WebSocket, WsEvent};
use std::time::Duration;
use support::*;

#[test]
fn a_name_resolving_to_a_local_address_is_refused_at_connect() {
    isolate_cache();
    std::env::set_var("RH_HOST_RESOLVER_RULES", "MAP rebind.example.test 127.0.0.1");
    let forbidden = Forbidden::new();
    let target = Url::parse_absolute(&format!("http://rebind.example.test:{}/", forbidden.port())).unwrap();
    let policy = AccessPolicy::new(false, false, Vec::new());
    policy.check_url(&target).unwrap();
    let mut fetcher = Fetcher::default().with_context(NetContext::restricted(policy));
    fetcher.block_trackers = false;
    match fetcher.request(&Request::get(target.clone())) {
        Err(FetchError::Other(m)) => {
            assert!(m.starts_with("rebind.example.test is a local or private network address."), "{m}");
            assert!(!m.contains("127.0.0.1"), "{m}");
        }
        other => panic!("{other:?}"),
    }
    let socket = WebSocket::connect(&fetcher, &target, &[], &rabbithole_net::Initiator::Browser, None).unwrap();
    match socket.next_event(Duration::from_secs(10)) {
        Some(WsEvent::Error(m)) => assert!(m.contains("--allow-local"), "{m}"),
        other => panic!("{other:?}"),
    }
    forbidden.untouched();
}
