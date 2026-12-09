//! `forbid_direct_network` also covers the UDP sockets of WebRTC. Own test
//! binary: the switch is process-wide.

use std::net::{IpAddr, Ipv4Addr};

#[test]
fn peer_bind_is_refused_after_forbid_direct_network() {
    let loopback = [IpAddr::V4(Ipv4Addr::LOCALHOST)];
    assert!(rabbithole_rtc::Peer::bind(&loopback).is_ok());
    rabbithole_net::transport::forbid_direct_network();
    let err = rabbithole_rtc::Peer::bind(&loopback).err().expect("refused");
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
    // The browser side (the thread the broker marks) may still bind.
    let _guard = rabbithole_net::transport::browser_side();
    assert!(rabbithole_rtc::Peer::bind(&loopback).is_ok());
}
