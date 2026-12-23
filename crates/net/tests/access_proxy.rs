//! Behind an HTTP proxy from the environment the target is still checked.
//! Own binary: the variables are process-wide.

mod support;

use rabbithole_net::transport::{connect_with, Alpn};
use rabbithole_net::{AccessPolicy, FetchError, Fetcher, NetContext, Request, Url};
use std::time::Duration;
use support::*;

#[test]
fn local_targets_never_reach_the_proxy() {
    isolate_cache();
    let proxy = Forbidden::new();
    let address = format!("http://127.0.0.1:{}", proxy.port());
    // In this order: names ignore case on Windows.
    for name in ["http_proxy", "https_proxy", "ALL_PROXY", "all_proxy", "NO_PROXY", "no_proxy"] {
        std::env::remove_var(name);
    }
    for name in ["HTTP_PROXY", "HTTPS_PROXY"] {
        std::env::set_var(name, &address);
    }
    std::env::set_var("RH_HOST_RESOLVER_RULES", "MAP inside.example.test 10.0.0.1, MAP outside.example.test 8.8.8.8");
    let policy = AccessPolicy::new(false, false, Vec::new());
    for (scheme, host) in [("http", "10.0.0.1"), ("https", "10.0.0.1"), ("http", "inside.example.test"), ("https", "inside.example.test"), ("http", "169.254.169.254"), ("https", "[fd00::1]"), ("http", "localhost")] {
        let direct = connect_with(scheme, host, 80, Alpn::Http1, Duration::from_secs(5), Some(&policy));
        let error = direct.err().unwrap_or_else(|| panic!("{scheme} {host} connected"));
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied, "{scheme} {host}: {error}");
    }
    let mut fetcher = Fetcher::default().with_context(NetContext::restricted(policy));
    fetcher.block_trackers = false;
    let get = |target: &str| fetcher.request(&Request::get(Url::parse_absolute(target).unwrap()));
    for target in ["http://inside.example.test/", "https://inside.example.test/"] {
        match get(target) {
            Err(FetchError::Other(m)) => assert!(m.contains("--allow-local"), "{m}"),
            other => panic!("{target}: {other:?}"),
        }
    }
    proxy.untouched();
    // A public name goes to the proxy, which the operator chose although its
    // own address is local.
    let proxy = serve_on(proxy.0, |line| if line.starts_with("CONNECT") { reply("502 Bad Gateway", "", "") } else { ok("proxied") });
    assert_eq!(get("http://outside.example.test/").unwrap().body, b"proxied");
    assert!(get("https://outside.example.test/").is_err());
    let requests = proxy.requests.lock().unwrap().clone();
    assert!(requests[0].starts_with("GET http://outside.example.test/ "), "{requests:?}");
    assert!(requests[1].starts_with("CONNECT outside.example.test:443 "), "{requests:?}");
}
