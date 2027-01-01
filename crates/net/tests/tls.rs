//! TLS against local servers: handshakes, ALPN, certificate decisions (the
//! same verdicts whichever backend is built) and the shape of the
//! ClientHello. Each test process creates its own loopback authority.

use rabbithole_net::transport::{self, Alpn};
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, DnType, IsCa, KeyPair};
use rustls::pki_types::PrivatePkcs8KeyDer;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::Duration;

fn authority(name: &str) -> CertifiedIssuer<'static, KeyPair> {
    let mut params = CertificateParams::default();
    params.distinguished_name.push(DnType::CommonName, name);
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    CertifiedIssuer::self_signed(params, KeyPair::generate().unwrap()).unwrap()
}

fn trusted() -> &'static CertifiedIssuer<'static, KeyPair> {
    static ROOT: OnceLock<CertifiedIssuer<'static, KeyPair>> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = authority("Loopback test CA");
        let body = transport::base64_encode(root.der());
        let pem = format!("-----BEGIN CERTIFICATE-----\n{body}\n-----END CERTIFICATE-----\n");
        transport::install_loopback_ca(pem.as_bytes()).unwrap();
        root
    })
}

/// Serve one TLS connection with the requested certificate and echo a reply.
fn serve(cert: &str, alpn: &[&[u8]]) -> (u16, JoinHandle<()>) {
    serve_then(cert, alpn, &[])
}

/// [`serve`], with `after` behind the end of the session in the same write.
fn serve_then(cert: &str, alpn: &[&[u8]], after: &[u8]) -> (u16, JoinHandle<()>) {
    let after = after.to_vec();
    let root = trusted();
    let name = if cert == "wrong-name" { "other.test" } else { "localhost" };
    let mut params = CertificateParams::new(vec![name.to_owned()]).unwrap();
    params.distinguished_name.push(DnType::CommonName, name);
    if cert == "expired" {
        params.not_after = rcgen::date_time_ymd(2001, 1, 1);
    }
    let unknown;
    let issuer = if cert == "unknown-issuer" {
        unknown = authority("Untrusted test CA");
        &unknown
    } else {
        root
    };
    let pair = KeyPair::generate().unwrap();
    let chain = vec![params.signed_by(&pair, issuer).unwrap().der().clone()];
    let key = PrivatePkcs8KeyDer::from(pair.serialize_der()).into();
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut cfg = rustls::ServerConfig::builder_with_provider(provider).with_safe_default_protocol_versions().unwrap().with_no_client_auth().with_single_cert(chain, key).unwrap();
    cfg.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let h = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut conn = rustls::ServerConnection::new(Arc::new(cfg)).unwrap();
        let mut tls = rustls::Stream::new(&mut conn, &mut s);
        let mut b = [0u8; 4];
        if tls.read_exact(&mut b).is_ok() {
            assert_eq!(&b, b"ping");
            conn.writer().write_all(b"pong").unwrap();
            conn.send_close_notify();
            let mut out = Vec::new();
            while conn.wants_write() {
                conn.write_tls(&mut out).unwrap();
            }
            out.extend_from_slice(&after);
            s.write_all(&out).unwrap();
        }
    });
    (port, h)
}

#[test]
fn handshake_alpn_and_roundtrip() {
    let (port, h) = serve("good", &[b"h2", b"http/1.1"]);
    let mut c = transport::connect("https", "localhost", port, Alpn::H2OrHttp1, Duration::from_secs(10)).unwrap();
    assert!(c.h2);
    c.stream.write_all(b"ping").unwrap();
    let mut got = Vec::new();
    c.stream.read_to_end(&mut got).unwrap();
    assert_eq!(got, b"pong");
    h.join().unwrap();

    // http/1.1 only: the server must not pick h2.
    let (port, h) = serve("good", &[b"h2", b"http/1.1"]);
    let c = transport::connect("https", "localhost", port, Alpn::Http1, Duration::from_secs(10)).unwrap();
    assert!(!c.h2);
    drop(c);
    let _ = h.join();
}

#[test]
fn split_halves_roundtrip() {
    let (port, h) = serve("good", &[]);
    let c = transport::connect("https", "localhost", port, Alpn::H2OrHttp1, Duration::from_secs(10)).unwrap();
    assert!(!c.h2);
    let (mut r, w) = c.stream.split().unwrap();
    w.send(b"ping").unwrap();
    let mut got = Vec::new();
    r.read_to_end(&mut got).unwrap();
    assert_eq!(got, b"pong");
    h.join().unwrap();
}

/// What follows close_notify is not part of the session.
#[test]
fn bytes_after_the_end_of_the_session_are_ignored() {
    for split in [false, true] {
        let (port, server) = serve_then("good", &[], b"more");
        let mut c = transport::connect("https", "localhost", port, Alpn::H2OrHttp1, Duration::from_secs(10)).unwrap();
        let mut got = Vec::new();
        if split {
            let (mut r, w) = c.stream.split().unwrap();
            w.send(b"ping").unwrap();
            r.read_to_end(&mut got).unwrap();
        } else {
            c.stream.write_all(b"ping").unwrap();
            c.stream.read_to_end(&mut got).unwrap();
        }
        assert_eq!(got, b"pong");
        server.join().unwrap();
    }
}

fn refused(cert: &str) -> String {
    let (port, h) = serve(cert, &[]);
    let e = transport::connect("https", "localhost", port, Alpn::H2OrHttp1, Duration::from_secs(10)).err().expect("handshake must fail");
    let _ = h.join();
    e.to_string()
}

#[test]
fn certificates_are_judged_by_webpki() {
    let e = refused("unknown-issuer");
    assert!(e.contains("TLS handshake with localhost") && e.contains("invalid peer certificate: UnknownIssuer"), "{e}");
    let e = refused("expired");
    assert!(e.contains("invalid peer certificate: certificate expired"), "{e}");
    let e = refused("wrong-name");
    assert!(e.contains("invalid peer certificate: certificate not valid for name"), "{e}");
}

// ------------------------------------------------------- ClientHello shape

struct Hello {
    ciphers: Vec<u16>,
    exts: Vec<(u16, Vec<u8>)>,
}

fn u16_at(b: &[u8], i: usize) -> u16 {
    u16::from_be_bytes([b[i], b[i + 1]])
}

fn parse_hello(rec: &[u8]) -> Hello {
    assert_eq!(rec[0], 22, "handshake record");
    assert_eq!(rec[5], 1, "ClientHello");
    let mut i = 5 + 4 + 2 + 32;
    i += 1 + rec[i] as usize; // session id
    let n = u16_at(rec, i) as usize;
    let ciphers = (0..n / 2).map(|k| u16_at(rec, i + 2 + 2 * k)).collect();
    i += 2 + n;
    i += 1 + rec[i] as usize; // compression
    let end = i + 2 + u16_at(rec, i) as usize;
    i += 2;
    let mut exts = Vec::new();
    while i < end {
        let (t, l) = (u16_at(rec, i), u16_at(rec, i + 2) as usize);
        exts.push((t, rec[i + 4..i + 4 + l].to_vec()));
        i += 4 + l;
    }
    Hello { ciphers, exts }
}

fn is_grease(v: u16) -> bool {
    v & 0x0f0f == 0x0a0a && (v >> 8) == (v & 0xff)
}

fn capture_hello(host: &str, alpn: Alpn) -> Hello {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let h = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        let mut head = [0u8; 5];
        s.read_exact(&mut head).unwrap();
        let mut body = vec![0u8; u16::from_be_bytes([head[3], head[4]]) as usize];
        s.read_exact(&mut body).unwrap();
        [head.to_vec(), body].concat()
        // dropping the socket fails the client's handshake
    });
    let _ = transport::connect("https", host, port, alpn, Duration::from_secs(10));
    parse_hello(&h.join().unwrap())
}

fn ext<'a>(h: &'a Hello, t: u16) -> &'a [u8] {
    &h.exts.iter().find(|(x, _)| *x == t).unwrap_or_else(|| panic!("extension {t} missing")).1
}

fn list16(d: &[u8], skip: usize) -> Vec<u16> {
    (skip..d.len()).step_by(2).map(|i| u16_at(d, i)).collect()
}

#[cfg(feature = "tls-boring")]
#[test]
fn client_hello_has_the_shape_of_a_chromium_browser() {
    let h = capture_hello("localhost", Alpn::H2OrHttp1);
    // Cipher suites in Chromium order, behind a GREASE value.
    assert!(is_grease(h.ciphers[0]));
    let real: Vec<u16> = h.ciphers.iter().copied().filter(|c| !is_grease(*c)).collect();
    assert_eq!(real, [4865, 4866, 4867, 49195, 49199, 49196, 49200, 52393, 52392, 49171, 49172, 156, 157, 47, 53]);
    // Extensions (any order: Chromium shuffles them), one GREASE entry among them.
    assert!(h.exts.iter().any(|(t, _)| is_grease(*t)));
    let mut ids: Vec<u16> = h.exts.iter().map(|(t, _)| *t).filter(|t| !is_grease(*t)).collect();
    ids.sort();
    // server_name, status_request, groups, point formats, sig algs, ALPN, SCT,
    // EMS, compress_certificate, session ticket, supported_versions, PSK modes,
    // key_share, ALPS (new codepoint), ECH, renegotiation_info.
    assert_eq!(ids, [0, 5, 10, 11, 13, 16, 18, 23, 27, 35, 43, 45, 51, 17613, 65037, 65281]);
    // Groups: hybrid post-quantum first.
    let groups: Vec<u16> = list16(ext(&h, 10), 2).into_iter().filter(|g| !is_grease(*g)).collect();
    assert_eq!(groups, [4588, 29, 23, 24]);
    // Key shares: GREASE, X25519MLKEM768 (1216 bytes) and X25519.
    let ks = ext(&h, 51);
    let (mut i, mut shares) = (2, Vec::new());
    while i < ks.len() {
        let (g, l) = (u16_at(ks, i), u16_at(ks, i + 2) as usize);
        shares.push((g, l));
        i += 4 + l;
    }
    assert!(is_grease(shares[0].0));
    assert!(shares.contains(&(4588, 1216)) && shares.contains(&(29, 32)), "{shares:?}");
    // Signature algorithms in Chromium order.
    assert!(is_grease(list16(ext(&h, 13), 2)[0]));
    assert_eq!(list16(ext(&h, 13), 2).into_iter().filter(|v| !is_grease(*v)).collect::<Vec<_>>(), [0x0403, 0x0804, 0x0401, 0x0503, 0x0805, 0x0501, 0x0806, 0x0601]);
    // Versions, ALPN, ALPS for h2 with no settings, brotli certificate compression.
    assert_eq!(list16(ext(&h, 43), 1).into_iter().filter(|v| !is_grease(*v)).collect::<Vec<_>>(), [0x0304, 0x0303]);
    assert_eq!(ext(&h, 16), b"\x00\x0c\x02h2\x08http/1.1");
    assert_eq!(ext(&h, 17613), b"\x00\x03\x02h2");
    assert_eq!(ext(&h, 27), [2, 0, 2]);
    assert_eq!(ext(&h, 0), b"\x00\x0c\x00\x00\x09localhost");
}

#[cfg(feature = "tls-boring")]
#[test]
fn http1_hello_offers_only_http1_and_an_ip_host_sends_no_sni() {
    let h = capture_hello("127.0.0.1", Alpn::Http1);
    assert_eq!(ext(&h, 16), b"\x00\x09\x08http/1.1");
    assert!(!h.exts.iter().any(|(t, _)| *t == 0), "no server_name for an IP address");
}
