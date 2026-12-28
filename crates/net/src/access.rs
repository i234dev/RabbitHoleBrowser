//! What a restricted network context may reach: used by agent mode so the
//! model driving the browser cannot be turned against the local machine or
//! network (SSRF). Browser windows separately mediate local connections
//! through the document's policy in [`crate::local_network`].

use crate::url::Url;
use crate::Initiator;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::RwLock;

/// Shown when local files are refused.
const NO_FILES: &str = "Local files are blocked in agent mode; whoever starts the server can allow them with --allow-file.";

const NOT_A_FILE: &str = "That file URL names a network or device path, which agent mode does not open.";

fn local_address(host: &str) -> String {
    format!("{host} is a local or private network address. Agent mode only reaches public addresses; whoever starts the server can allow it with --allow-local.")
}

fn not_listed(host: &str) -> String {
    format!("{host} is not in the domain allowlist (set by --allow or the call's allowlist).")
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(a == 0
        || a == 10
        || a == 127
        || a >= 224
        || (a == 100 && (64..128).contains(&b))
        || (a == 169 && b == 254)
        || (a == 172 && (16..32).contains(&b))
        || (a == 192 && b == 0 && (c == 0 || c == 2))
        || (a == 192 && b == 88 && c == 99)
        || (a == 192 && b == 168)
        || (a == 198 && (b == 18 || b == 19))
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113)
        // A cloud provider's host agent on a public-looking address.
        || ip == Ipv4Addr::new(168, 63, 129, 16))
}

fn public_v6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    let v4 = |hi: u16, lo: u16| public_v4(Ipv4Addr::from((u32::from(hi) << 16) | u32::from(lo)));
    // IPv4-mapped and NAT64 carry the address at the end, 6to4 after the prefix.
    if s[..6] == [0, 0, 0, 0, 0, 0xffff] || s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        return v4(s[6], s[7]);
    }
    if s[0] == 0x2002 {
        return v4(s[1], s[2]);
    }
    s[0] & 0xe000 == 0x2000
        && !(s[0] == 0x2001 && (s[1] < 0x0200 || s[1] == 0x0db8))
        && !(s[0] == 0x3fff && s[1] & 0xf000 == 0)
}

/// Whether `ip` is a globally reachable unicast address: not loopback,
/// private, link-local, multicast or otherwise reserved.
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => public_v4(v4),
        IpAddr::V6(v6) => public_v6(v6),
    }
}

/// Whether a packet from `source` to `destination` stays on this machine or
/// its IPv6 link: the same address, or two global ones in one /64.
fn near(source: IpAddr, destination: IpAddr) -> bool {
    let (source, destination) = (source.to_canonical(), destination.to_canonical());
    source == destination
        || matches!((source, destination), (IpAddr::V6(a), IpAddr::V6(b)) if public_v6(a) && public_v6(b) && a.segments()[..4] == b.segments()[..4])
}

/// The source address the system would use to reach `addr`. Connecting a UDP
/// socket only selects the route: nothing is sent.
fn route_source(addr: SocketAddr) -> Option<IpAddr> {
    let ip = addr.ip().to_canonical();
    let any: IpAddr = if ip.is_ipv4() { Ipv4Addr::UNSPECIFIED.into() } else { Ipv6Addr::UNSPECIFIED.into() };
    let socket = UdpSocket::bind((any, 0)).ok()?;
    socket.connect((ip, addr.port().max(1))).ok()?;
    Some(socket.local_addr().ok()?.ip())
}

/// A public address that is not on this machine or its link, as told by
/// `source` (see [`route_source`]). Without a route there is nothing more to
/// refuse: a connection fails by itself.
fn public_elsewhere(addr: SocketAddr, source: impl FnOnce(SocketAddr) -> Option<IpAddr>) -> bool {
    is_public_ip(addr.ip()) && !source(addr).is_some_and(|from| near(from, addr.ip()))
}

/// Lower case, one trailing dot ignored.
fn normal_host(host: &str) -> String {
    let h = host.strip_suffix('.').unwrap_or(host);
    h.to_ascii_lowercase()
}

/// Whether `host` (normalized) is one of `list` or a subdomain of one.
/// Blank entries match nothing, and IP literals only match exactly.
fn listed(list: &[String], host: &str) -> bool {
    let literal = host.starts_with('[') || host.parse::<IpAddr>().is_ok();
    list.iter().any(|entry| {
        let entry = entry.trim();
        let d = normal_host(entry.strip_prefix("*.").unwrap_or(entry));
        !d.is_empty() && (host == d || !literal && host.strip_suffix(d.as_str()).is_some_and(|rest| rest.ends_with('.')))
    })
}

/// Which `file:` URLs a fetcher may read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LocalFiles {
    /// The operator or the tool itself. An `about:` initiator is not enough:
    /// only the engine knows which document it inherits from.
    #[default]
    Operator,
    /// The requests of a local document, or of one inheriting from it.
    Document,
    /// The requests of any other document.
    Refused,
}

/// Whether a request made by `initiator` (none: the operator or the tool
/// itself) may load a `file:` URL, with or without an [`AccessPolicy`]. Web,
/// `data:`, `blob:` and opaque documents never may. An `about:` initiator passes
/// here, but [`crate::Fetcher`] also wants [`LocalFiles::Document`] for it.
pub fn may_load_file(client: &Initiator) -> bool {
    match client {
        Initiator::Browser => true,
        Initiator::Page(_) => false,
        Initiator::Opaque(from) => from.as_ref().is_some_and(|u| matches!(u.scheme.as_str(), "file" | "about" | "rabbithole")),
    }
}

/// The message for a refused `file:` load, as browsers word it.
pub fn local_refusal(url: &Url) -> String {
    format!("Not allowed to load local resource: {url}")
}

/// Whether the path of a `file:` URL can name something other than a file of
/// this machine on Windows: a network share or device namespace (`//host`,
/// `\\?\`, `\\.\`, also percent-encoded) or, with `devices`, a reserved device
/// name, which elsewhere is an ordinary file such as `aux.c`.
fn is_network_or_device_path(url: &Url, devices: bool) -> bool {
    if !url.host.is_empty() && !url.host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let path = crate::url::percent_decode(&url.path);
    let separator = ['/', '\\'];
    let rest = path.strip_prefix(separator).unwrap_or(&path);
    rest.starts_with(separator) || rest.starts_with("??") || devices && rest.split(separator).any(is_device_name)
}

fn is_device_name(component: &str) -> bool {
    let stem = component.split(['.', ':']).next().unwrap_or("").trim_end_matches(' ').to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT")).is_some_and(|n| {
            let mut chars = n.chars();
            chars.next().is_some_and(|c| c.is_ascii_digit() || matches!(c, '¹' | '²' | '³')) && chars.next().is_none()
        })
}

/// The restrictions of one [`crate::NetContext`].
#[derive(Debug, Default)]
pub struct AccessPolicy {
    allow_local: bool,
    allow_file: bool,
    /// Fixed at creation (command line). Empty = any domain.
    domains: Vec<String>,
    /// Set per tool call; applies on top of `domains`.
    narrowed: RwLock<Vec<String>>,
    /// Loopback endpoints that stand for public servers in tests.
    test_public: Vec<SocketAddr>,
}

impl AccessPolicy {
    pub fn new(allow_local: bool, allow_file: bool, domains: Vec<String>) -> AccessPolicy {
        AccessPolicy { allow_local, allow_file, domains, ..AccessPolicy::default() }
    }

    #[doc(hidden)]
    pub fn with_test_public(mut self, addrs: Vec<SocketAddr>) -> AccessPolicy {
        self.test_public = addrs;
        self
    }

    pub fn allows_local(&self) -> bool {
        self.allow_local
    }

    /// Restrict further to `domains` until the next call; empty returns to
    /// the fixed list. It can never widen the fixed list.
    pub fn narrow(&self, domains: Vec<String>) {
        *self.narrowed.write().unwrap() = domains;
    }

    fn allows_host(&self, host: &str) -> bool {
        let narrowed = self.narrowed.read().unwrap();
        (self.domains.is_empty() || listed(&self.domains, host)) && (narrowed.is_empty() || listed(&narrowed, host))
    }

    /// Whether a connection to this resolved address may be opened. A public
    /// address of this machine, or a neighbour's on its IPv6 /64, counts as
    /// local: a server learns it from our connection and could redirect there,
    /// past any external firewall.
    pub fn check_addr(&self, addr: SocketAddr) -> bool {
        self.allow_local
            || self.test_public.iter().any(|a| a.ip() == addr.ip() && a.port() == addr.port())
            || public_elsewhere(addr, route_source)
    }

    /// Whether a datagram may go to `addr`: there is no host name, so with a
    /// domain list the address itself has to be listed.
    pub fn check_datagram(&self, addr: SocketAddr) -> bool {
        let host = match addr.ip() {
            IpAddr::V4(ip) => ip.to_string(),
            IpAddr::V6(ip) => format!("[{ip}]"),
        };
        self.check_addr(addr) && self.allows_host(&host)
    }

    /// Check a URL before any use of the cache or the network. Addresses a
    /// name resolves to are checked again when connecting.
    pub fn check_url(&self, url: &Url) -> Result<(), String> {
        match url.scheme.as_str() {
            "http" | "https" | "ws" | "wss" => {}
            "file" => {
                return match () {
                    _ if !self.allow_file => Err(NO_FILES.into()),
                    _ if is_network_or_device_path(url, cfg!(windows)) => Err(NOT_A_FILE.into()),
                    _ => Ok(()),
                }
            }
            _ => return Ok(()),
        }
        let host = normal_host(&url.host);
        if !self.allows_host(&host) {
            return Err(not_listed(&url.host));
        }
        let port = url.port.or(url.default_port()).unwrap_or(0);
        let ip = if host == "localhost" || host.ends_with(".localhost") {
            Some(IpAddr::V4(Ipv4Addr::LOCALHOST))
        } else {
            host.trim_start_matches('[').trim_end_matches(']').parse().ok()
        };
        match ip {
            Some(ip) if !self.check_addr(SocketAddr::new(ip, port)) => Err(local_address(&url.host)),
            _ => Ok(()),
        }
    }

    /// Whether `client` (`Browser`: the operator or the tool itself) may load
    /// a `file:` URL. A web page never can.
    pub fn check_file_from(&self, client: &Initiator) -> Result<(), String> {
        if self.allow_file && may_load_file(client) {
            Ok(())
        } else {
            Err(NO_FILES.into())
        }
    }

    /// The refusal for a name whose addresses are all local.
    pub(crate) fn refused_address(host: &str) -> String {
        local_address(host)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse_absolute(s).unwrap()
    }

    #[test]
    fn public_addresses_exclude_every_reserved_range() {
        for ip in [
            "0.0.0.0", "0.255.255.255", "10.0.0.0", "10.255.255.255", "100.64.0.0", "100.127.255.255", "127.0.0.0", "127.255.255.255",
            "169.254.0.0", "169.254.169.254", "169.254.255.255", "172.16.0.0", "172.31.255.255", "192.0.0.0", "192.0.0.255", "192.0.2.0",
            "192.0.2.255", "192.88.99.0", "192.88.99.255", "192.168.0.0", "192.168.255.255", "198.18.0.0", "198.19.255.255", "198.51.100.0",
            "198.51.100.255", "203.0.113.0", "203.0.113.255", "224.0.0.0", "239.255.255.255", "240.0.0.0", "255.255.255.255", "168.63.129.16",
            "::", "::1", "::7f00:1", "::808:808", "::ffff:127.0.0.1", "::ffff:10.0.0.1", "::ffff:169.254.169.254", "64:ff9b::7f00:1",
            "64:ff9b::c0a8:1", "64:ff9b:1::808:808", "2002:7f00:1::", "2002:a00:1::1", "2002:c0a8:101::", "100::1", "1fff:ffff::1",
            "2001::1", "2001:1ff:ffff::1", "2001:db8::", "2001:db8:ffff::1", "3fff::1", "3fff:fff:ffff::1", "4000::1", "fc00::1",
            "fdff::1", "fe80::1", "febf::1", "fec0::1", "ff00::1", "ff02::1",
        ] {
            assert!(!is_public_ip(ip.parse().unwrap()), "{ip} must not be public");
        }
        for ip in [
            "1.0.0.0", "9.255.255.255", "11.0.0.0", "100.63.255.255", "100.128.0.0", "126.255.255.255", "128.0.0.0", "169.253.255.255",
            "169.255.0.0", "172.15.255.255", "172.32.0.0", "191.255.255.255", "192.0.1.0", "192.0.3.0", "192.88.98.255", "192.88.100.0",
            "192.167.255.255", "192.169.0.0", "198.17.255.255", "198.20.0.0", "198.51.99.255", "198.51.101.0", "203.0.112.255",
            "203.0.114.0", "223.255.255.255", "168.63.129.15", "168.63.129.17", "8.8.8.8", "::ffff:8.8.8.8", "64:ff9b::808:808",
            "2002:808:808::1", "2000::1", "2001:200::1", "2001:db7::1", "2001:db9::1", "2606:4700::1111", "3ffe::1", "3fff:1000::1",
        ] {
            assert!(is_public_ip(ip.parse().unwrap()), "{ip} must be public");
        }
    }

    #[test]
    fn this_machine_and_its_ipv6_link_are_near() {
        for (source, destination, expected) in [
            ("8.8.8.8", "8.8.8.8", true),
            ("8.8.8.8", "8.8.8.9", false),
            ("::ffff:8.8.8.8", "8.8.8.8", true),
            ("8.8.8.8", "::ffff:8.8.8.8", true),
            ("2606:4700:1:2::3", "2606:4700:1:2::3", true),
            ("2606:4700:1:2::3", "2606:4700:1:2:ffff:ffff:ffff:ffff", true),
            ("2606:4700:1:2::3", "2606:4700:1:3::3", false),
            ("fe80::1", "fe80::2", false),
            ("fd00::1", "fd00::2", false),
            ("10.0.0.2", "8.8.8.8", false),
        ] {
            assert_eq!(near(source.parse().unwrap(), destination.parse().unwrap()), expected, "{source} -> {destination}");
        }
    }

    #[test]
    fn public_addresses_routed_from_nearby_are_refused() {
        let allows = |to: &str, from: Option<&str>| public_elsewhere(to.parse().unwrap(), |_| from.map(|a| a.parse().unwrap()));
        assert!(!allows("8.8.8.8:80", Some("8.8.8.8")));
        assert!(!allows("[2606:4700:1:2::9]:80", Some("2606:4700:1:2::3")));
        assert!(allows("8.8.8.8:80", Some("192.168.1.2")));
        assert!(allows("[2606:4700:1:3::9]:80", Some("2606:4700:1:2::3")));
        assert!(allows("8.8.8.8:80", None));
        assert!(!allows("10.0.0.1:80", None));
    }

    #[test]
    fn every_spelling_of_a_local_address_is_refused_by_url() {
        let policy = AccessPolicy::new(false, false, Vec::new());
        for host in [
            "127.0.0.1", "127.1", "0x7f000001", "2130706433", "017700000001", "0.0.0.0", "0", "10.1", "192.168.1.1", "[::1]", "[::]",
            "[::ffff:127.0.0.1]", "[fd00::1]", "localhost", "LOCALHOST", "localhost.", "a.localhost", "a.b.LocalHost.",
        ] {
            for scheme in ["http", "https", "ws", "wss"] {
                let e = policy.check_url(&url(&format!("{scheme}://{host}/"))).expect_err(host);
                assert!(e.contains("--allow-local"), "{e}");
            }
        }
        for ok in ["http://example.test/", "https://8.8.8.8/", "data:text/plain,a", "about:blank", "blob:http://127.0.0.1/1"] {
            policy.check_url(&url(ok)).unwrap();
        }
        assert!(policy.check_url(&url("file:///etc/hosts")).unwrap_err().contains("--allow-file"));
        let open = AccessPolicy::new(true, false, Vec::new());
        open.check_url(&url("http://127.0.0.1/")).unwrap();
        assert!(open.check_url(&url("file:///etc/hosts")).is_err());
    }

    #[test]
    fn test_public_opens_exactly_one_endpoint() {
        let policy = AccessPolicy::new(false, false, Vec::new()).with_test_public(vec!["127.0.0.1:8001".parse().unwrap()]);
        policy.check_url(&url("http://127.0.0.1:8001/")).unwrap();
        policy.check_url(&url("http://localhost:8001/")).unwrap();
        assert!(policy.check_url(&url("http://127.0.0.1:8002/")).is_err());
        assert!(policy.check_url(&url("http://localhost:8002/")).is_err());
        assert!(!policy.check_addr("127.0.0.2:8001".parse().unwrap()));
    }

    #[test]
    fn web_documents_never_load_files_without_a_policy_either() {
        let target = url("file:///etc/hosts");
        for ok in [Initiator::Browser, Initiator::of(&url("file:///a.html")), Initiator::of(&url("about:srcdoc"))] {
            assert!(may_load_file(&ok), "{ok:?}");
        }
        let fetcher = crate::Fetcher::isolated();
        // `about:` passes only with the engine's mark.
        let mut about = crate::Request::get(target.clone()).with_referer(url("about:srcdoc"));
        assert!(fetcher.request(&about).unwrap_err().to_string().contains("Not allowed"));
        let mut local = fetcher.clone();
        local.local_files = LocalFiles::Document;
        about.set_client(Initiator::of(&url("about:blank")));
        assert!(!local.request(&about).map_or_else(|e| e.to_string(), |_| String::new()).contains("Not allowed"));
        for web in ["http://example.test/", "https://example.test/", "data:text/html,a", "blob:http://example.test/1"] {
            assert!(!may_load_file(&Initiator::of(&url(web))), "{web}");
            for request in [crate::Request::get(target.clone()).with_referer(url(web)), {
                let mut r = crate::Request::get(target.clone());
                r.set_client(Initiator::of(&url(web)));
                r
            }] {
                let refused = |e: crate::fetch::FetchError| assert!(e.to_string().contains("Not allowed to load local resource"), "{web}: {e}");
                refused(fetcher.request(&request).unwrap_err());
                refused(fetcher.fetch_api(&request).map(|_| ()).unwrap_err());
                refused(fetcher.request_stream(&request).map(|_| ()).unwrap_err());
            }
        }
        // A sandboxed document, and a fetcher the engine bound to a web page.
        let mut sandboxed = crate::Request::get(target.clone()).with_referer(url("file:///a.html"));
        sandboxed.set_client(Initiator::default());
        assert!(fetcher.request(&sandboxed).unwrap_err().to_string().contains("Not allowed"));
        let mut web = fetcher.clone();
        web.local_files = LocalFiles::Refused;
        assert!(web.fetch(&target).unwrap_err().to_string().contains("Not allowed"));
        assert!(web.request(&crate::Request::get(target).from_client(Initiator::Browser)).unwrap_err().to_string().contains("Not allowed"));
    }

    #[test]
    fn a_policy_refuses_network_and_device_file_paths() {
        let policy = std::sync::Arc::new(AccessPolicy::new(false, true, Vec::new()));
        let mut fetcher = crate::Fetcher::isolated();
        fetcher.net = crate::NetContext::restricted(policy.clone());
        // `.invalid` never resolves, and nothing below may reach the system.
        for bad in [
            "file:////example.invalid/share/x", "file://example.invalid/share/x", "file:///%5Cexample.invalid/share",
            "file:///%5C%5Cexample.invalid/share", "file:///%2Fexample.invalid/share", "file:////?/C:/x", "file:////./pipe/x",
            "file:///%3F%3F/C:/x",
        ] {
            let refused = |e: String| assert!(e.contains("network or device"), "{bad}: {e}");
            refused(policy.check_url(&url(bad)).unwrap_err());
            refused(fetcher.fetch(&url(bad)).unwrap_err().to_string());
            refused(fetcher.request(&crate::Request::get(url(bad)).from_client(Initiator::Browser)).unwrap_err().to_string());
        }
        for device in ["C:/dir/CON", "tmp/nul.txt", "C:/Aux%20/x", "tmp/com1", "C:/LPT9.log", "tmp/conin$"] {
            let device = url(&format!("file:///{device}"));
            assert!(is_network_or_device_path(&device, true), "{device}");
            assert_eq!(policy.check_url(&device).is_err(), cfg!(windows), "{device}");
        }
        for ok in ["file:///tmp/a.txt", "file:///C:/Users/x/console.txt", "file://localhost/tmp/a", "file:///tmp//double", "file:///tmp/com10", "file:///tmp/nullable"] {
            assert!(!is_network_or_device_path(&url(ok), true) && policy.check_url(&url(ok)).is_ok(), "{ok}");
        }
        // Without a policy a web page is refused all the same.
        let plain = crate::Fetcher::isolated();
        for bad in ["file:////example.invalid/share/x", "file:///%5C%5Cexample.invalid/share"] {
            let e = plain.request(&crate::Request::get(url(bad)).with_referer(url("http://example.test/"))).unwrap_err().to_string();
            assert!(e.contains("Not allowed to load local resource"), "{e}");
        }
    }

    #[test]
    fn file_urls_need_the_flag_and_a_file_or_operator_initiator() {
        let off = AccessPolicy::new(true, false, Vec::new());
        assert!(off.check_file_from(&Initiator::Browser).is_err());
        let on = AccessPolicy::new(false, true, Vec::new());
        on.check_file_from(&Initiator::Browser).unwrap();
        on.check_file_from(&Initiator::of(&url("file:///a.html"))).unwrap();
        // An about: document of a file: page; the engine stops those of web pages.
        on.check_file_from(&Initiator::of(&url("about:blank"))).unwrap();
        for web in ["http://example.test/", "https://example.test/", "data:text/html,a", "blob:http://example.test/1"] {
            assert!(on.check_file_from(&Initiator::of(&url(web))).is_err(), "{web}");
        }
        on.check_url(&url("file:///etc/hosts")).unwrap();
    }

    fn allows(policy: &AccessPolicy, host: &str) -> bool {
        policy.check_url(&url(&format!("http://{host}/"))).map_err(|e| assert!(e.contains("not in the domain allowlist"), "{e}")).is_ok()
    }

    #[test]
    fn allowlist_matches_domains_and_subdomains_only() {
        let policy = AccessPolicy::new(false, false, vec!["Example.Test.".into(), " *.other.test ".into(), "".into(), "  ".into(), "*.".into()]);
        for ok in ["example.test", "EXAMPLE.test", "example.test.", "www.example.test", "a.b.example.test", "other.test", "x.other.test"] {
            assert!(allows(&policy, ok), "{ok}");
        }
        for no in ["notexample.test", "example.test.evil.test", "test", "example.tes", "8.8.8.8"] {
            assert!(!allows(&policy, no), "{no}");
        }
        // A list with no usable entry matches nothing, never everything.
        assert!(!allows(&AccessPolicy::new(false, false, vec!["".into(), " ".into()]), "example.test"));
        // IP literals are not suffix-matched.
        let numbers = AccessPolicy::new(false, false, vec!["8.8".into()]);
        assert!(!allows(&numbers, "8.8.8.8"));
    }

    #[test]
    fn narrowing_cannot_widen_and_clears_back_to_the_fixed_list() {
        let policy = AccessPolicy::new(false, false, vec!["example.test".into()]);
        policy.narrow(vec!["other.test".into()]);
        assert!(!allows(&policy, "other.test"));
        assert!(!allows(&policy, "example.test"));
        policy.narrow(vec!["a.example.test".into(), "other.test".into()]);
        assert!(allows(&policy, "a.example.test"));
        assert!(!allows(&policy, "example.test"));
        assert!(!allows(&policy, "other.test"));
        policy.narrow(Vec::new());
        assert!(allows(&policy, "example.test"));
        assert!(!allows(&policy, "other.test"));
        let open = AccessPolicy::new(false, false, Vec::new());
        open.narrow(vec!["example.test".into()]);
        assert!(!allows(&open, "other.test"));
        open.narrow(Vec::new());
        assert!(allows(&open, "other.test"));
    }

    #[test]
    fn datagrams_to_listed_domains_need_a_listed_address() {
        let addr: SocketAddr = "8.8.8.8:3478".parse().unwrap();
        assert!(AccessPolicy::new(false, false, Vec::new()).check_datagram(addr));
        assert!(!AccessPolicy::new(false, false, vec!["example.test".into()]).check_datagram(addr));
        assert!(AccessPolicy::new(false, false, vec!["8.8.8.8".into()]).check_datagram(addr));
        assert!(!AccessPolicy::new(false, false, Vec::new()).check_datagram("192.168.1.1:3478".parse().unwrap()));
        assert!(AccessPolicy::new(true, false, Vec::new()).check_datagram("[::1]:3478".parse().unwrap()));
    }
}
