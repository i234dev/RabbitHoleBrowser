//! The GUI's cache may hold responses from private hosts: a restricted
//! context must not read it. Own binary: it sets `RH_CACHE_DIR`.

mod support;

use rabbithole_net::{AccessPolicy, Fetcher, NetContext, Request};
use support::*;

#[test]
fn a_public_only_context_does_not_read_the_shared_cache() {
    let dir = isolate_cache();
    let server = serve(|_| reply("200 OK", "Cache-Control: max-age=600\r\n", "cached"));
    let request = Request::get(server.url("/private"));
    let fetch = |net| {
        let mut f = Fetcher::default().with_context(net);
        f.block_trackers = false;
        assert_eq!(f.request(&request).unwrap().body, b"cached");
    };
    fetch(NetContext::shared());
    fetch(NetContext::shared());
    assert_eq!(server.hits(), 1);
    fetch(NetContext::restricted(AccessPolicy::new(true, false, Vec::new())));
    assert_eq!(server.hits(), 1);
    let public = AccessPolicy::new(false, false, Vec::new()).with_test_public(vec![server.addr]);
    fetch(NetContext::restricted(public));
    assert_eq!(server.hits(), 2);
    assert!(dir.with_file_name("http-public").is_dir());
    let _ = std::fs::remove_dir_all(dir.parent().unwrap());
}
