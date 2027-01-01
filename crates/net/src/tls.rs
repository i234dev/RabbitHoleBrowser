//! The TLS engine behind [`crate::transport`]: a sans-IO client connection
//! with two interchangeable backends.
//!
//! * `boring` (default): BoringSSL configured like Chromium, so the
//!   ClientHello has the shape of a Chromium-family browser (GREASE,
//!   permuted extensions, X25519MLKEM768, ALPS, brotli certificate
//!   compression, ECH GREASE, ...). BoringSSL does not judge the
//!   certificate chain: its verify callback hands the chain to the same
//!   rustls-webpki verifier the rustls backend uses, with the same roots.
//! * rustls (ring), when the `boring` feature is off.
//!
//! Both expose [`Core`]: ciphertext goes in through [`Core::feed`],
//! plaintext comes out of [`Core::take_plain`], and the bytes to put on
//! the wire are collected with [`Core::take_out`]. The caller owns the
//! socket, which is what lets a connection be split into independent
//! reading and writing halves.

use std::io;
use std::sync::{Arc, OnceLock};

use rustls::crypto::aws_lc_rs as lc;
use rustls::crypto::CryptoProvider;
use rustls::SignatureScheme;

/// The crypto provider (AWS-LC, which the workspace already builds for
/// WebRTC) arranged the way Chromium offers things: TLS 1.3 suites before
/// the TLS 1.2 ones, AES-128 before AES-256 before ChaCha, the X25519MLKEM768
/// hybrid first and then X25519, P-256, P-384, and the eight signature
/// schemes Chromium advertises in its order. Algorithms Chromium does not
/// offer stay available for verifying certificate chains.
fn provider() -> Arc<CryptoProvider> {
    static P: OnceLock<Arc<CryptoProvider>> = OnceLock::new();
    P.get_or_init(|| {
        let base = lc::default_provider();
        let mut algs = base.signature_verification_algorithms;
        const ORDER: [SignatureScheme; 8] = [
            SignatureScheme::ECDSA_NISTP256_SHA256,
            SignatureScheme::RSA_PSS_SHA256,
            SignatureScheme::RSA_PKCS1_SHA256,
            SignatureScheme::ECDSA_NISTP384_SHA384,
            SignatureScheme::RSA_PSS_SHA384,
            SignatureScheme::RSA_PKCS1_SHA384,
            SignatureScheme::RSA_PSS_SHA512,
            SignatureScheme::RSA_PKCS1_SHA512,
        ];
        let mapping: Vec<_> = ORDER.iter().filter_map(|want| algs.mapping.iter().find(|(s, _)| s == want).copied()).collect();
        algs.mapping = Box::leak(mapping.into_boxed_slice());
        use lc::cipher_suite::*;
        Arc::new(CryptoProvider {
            cipher_suites: vec![
                TLS13_AES_128_GCM_SHA256,
                TLS13_AES_256_GCM_SHA384,
                TLS13_CHACHA20_POLY1305_SHA256,
                TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256,
                TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256,
                TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384,
                TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384,
                TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256,
                TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256,
            ],
            kx_groups: vec![lc::kx_group::X25519MLKEM768, lc::kx_group::X25519, lc::kx_group::SECP256R1, lc::kx_group::SECP384R1],
            signature_verification_algorithms: algs,
            ..base
        })
    })
    .clone()
}

#[cfg(feature = "tls-boring")]
mod imp {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::io::{Read, Write};
    use std::sync::Mutex;

    use boring::ssl::{
        CertificateCompressionAlgorithm, CertificateCompressor, MidHandshakeSslStream, Ssl, SslAlert, SslContext, SslContextBuilder, SslMethod,
        SslSession, SslSessionCacheMode, SslSignatureAlgorithm, SslStream, SslVerifyError, SslVerifyMode, SslVersion, HandshakeError, NameType,
    };
    use foreign_types::ForeignType;
    use rustls::client::danger::ServerCertVerifier;
    use rustls::client::WebPkiServerVerifier;
    use rustls::pki_types::{CertificateDer, ServerName, UnixTime};

    rabbithole_tls::thread_local! {
        /// Why the certificate verifier refused the chain, for the handshake
        /// error (the verify callback runs on the connecting thread).
        static VERIFY_ERROR: RefCell<Option<String>> = const { RefCell::new(None) };
    }

    /// RFC 8879 brotli certificate compression (what Chromium offers).
    struct Brotli;

    impl CertificateCompressor for Brotli {
        const ALGORITHM: CertificateCompressionAlgorithm = CertificateCompressionAlgorithm::BROTLI;
        const CAN_COMPRESS: bool = false;
        const CAN_DECOMPRESS: bool = true;

        fn decompress<W: Write>(&self, input: &[u8], output: &mut W) -> io::Result<()> {
            let mut dec = brotli_decompressor::Decompressor::new(input, 4096);
            io::copy(&mut dec, output).map(|_| ())
        }
    }

    type Sessions = Arc<Mutex<HashMap<String, SslSession>>>;
    const MAX_SESSIONS: usize = 256;

    /// A client configuration (one per trust set and ALPN offer).
    pub struct Config {
        ctx: SslContext,
        sessions: Sessions,
        h2: bool,
    }

    fn alert_for(e: &rustls::Error) -> SslAlert {
        match e {
            rustls::Error::InvalidCertificate(rustls::CertificateError::Expired | rustls::CertificateError::NotValidYet) => SslAlert::CERTIFICATE_EXPIRED,
            rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer) => SslAlert::UNKNOWN_CA,
            rustls::Error::InvalidCertificate(rustls::CertificateError::Revoked) => SslAlert::CERTIFICATE_REVOKED,
            _ => SslAlert::BAD_CERTIFICATE,
        }
    }

    fn build_ctx(verifier: Arc<WebPkiServerVerifier>, h2: bool, sessions: Sessions) -> SslContext {
        let mut b = SslContextBuilder::new(SslMethod::tls()).expect("BoringSSL context");
        b.set_min_proto_version(Some(SslVersion::TLS1_2)).expect("TLS 1.2 minimum");
        b.set_max_proto_version(Some(SslVersion::TLS1_3)).expect("TLS 1.3 maximum");
        // Chromium's TLS 1.2 suites (BoringSSL's default list also has the two
        // ECDHE-ECDSA SHA-1 CBC suites, which Chromium dropped).
        b.set_cipher_list("ECDHE-ECDSA-AES128-GCM-SHA256:ECDHE-RSA-AES128-GCM-SHA256:ECDHE-ECDSA-AES256-GCM-SHA384:ECDHE-RSA-AES256-GCM-SHA384:ECDHE-ECDSA-CHACHA20-POLY1305:ECDHE-RSA-CHACHA20-POLY1305:ECDHE-RSA-AES128-SHA:ECDHE-RSA-AES256-SHA:AES128-GCM-SHA256:AES256-GCM-SHA384:AES128-SHA:AES256-SHA").expect("cipher list");
        // Chromium shape: GREASE values, shuffled extensions, OCSP and SCT
        // requests, brotli certificate compression. The signature
        // algorithms are Chromium's, in its order, minus the ML-DSA schemes
        // (we cannot verify them, so we do not offer them) and SHA-1.
        b.set_curves_list("X25519MLKEM768:X25519:P-256:P-384").expect("groups");
        b.set_verify_algorithm_prefs(&[
            SslSignatureAlgorithm::ECDSA_SECP256R1_SHA256,
            SslSignatureAlgorithm::RSA_PSS_RSAE_SHA256,
            SslSignatureAlgorithm::RSA_PKCS1_SHA256,
            SslSignatureAlgorithm::ECDSA_SECP384R1_SHA384,
            SslSignatureAlgorithm::RSA_PSS_RSAE_SHA384,
            SslSignatureAlgorithm::RSA_PKCS1_SHA384,
            SslSignatureAlgorithm::RSA_PSS_RSAE_SHA512,
            SslSignatureAlgorithm::RSA_PKCS1_SHA512,
        ])
        .expect("signature algorithms");
        b.set_grease_enabled(true);
        b.set_permute_extensions(true);
        b.enable_ocsp_stapling();
        b.enable_signed_cert_timestamps();
        b.add_certificate_compression_algorithm(Brotli).expect("certificate compression");
        b.set_alpn_protos(if h2 { b"\x02h2\x08http/1.1" } else { b"\x08http/1.1" }).expect("ALPN");
        // Trust is decided by rustls-webpki, not by BoringSSL.
        b.set_custom_verify_callback(SslVerifyMode::PEER, move |ssl| {
            let name = ssl.servername(NameType::HOST_NAME).map(str::to_string);
            let name = match &name {
                Some(n) => ServerName::try_from(n.as_str()).map_err(|_| SslVerifyError::Invalid(SslAlert::BAD_CERTIFICATE))?.to_owned(),
                None => match ssl.ex_data(ip_index()) {
                    Some(ip) => ServerName::IpAddress((*ip).into()),
                    None => return Err(SslVerifyError::Invalid(SslAlert::BAD_CERTIFICATE)),
                },
            };
            let chain: Vec<Vec<u8>> = match ssl.peer_cert_chain() {
                Some(c) => c.iter().filter_map(|x| x.to_der().ok()).collect(),
                None => return Err(SslVerifyError::Invalid(SslAlert::BAD_CERTIFICATE)),
            };
            let Some((leaf, rest)) = chain.split_first() else { return Err(SslVerifyError::Invalid(SslAlert::BAD_CERTIFICATE)) };
            let inter: Vec<CertificateDer<'_>> = rest.iter().map(|d| CertificateDer::from(d.as_slice())).collect();
            match verifier.verify_server_cert(&CertificateDer::from(leaf.as_slice()), &inter, &name, &[], UnixTime::now()) {
                Ok(_) => Ok(()),
                Err(e) => {
                    VERIFY_ERROR.with(|v| *v.borrow_mut() = Some(e.to_string()));
                    Err(SslVerifyError::Invalid(alert_for(&e)))
                }
            }
        });
        // Resumption: keep the tickets the server sends, per server name.
        b.set_session_cache_mode(SslSessionCacheMode::CLIENT | SslSessionCacheMode::NO_INTERNAL);
        let store = sessions.clone();
        b.set_new_session_callback(move |ssl, session| {
            let Some(name) = ssl.servername(NameType::HOST_NAME).map(str::to_string) else { return };
            let mut map = store.lock().unwrap();
            if map.len() >= MAX_SESSIONS && !map.contains_key(&name) {
                map.clear();
            }
            map.insert(name, session);
        });
        b.build()
    }

    fn ip_index() -> boring::ex_data::Index<Ssl, std::net::IpAddr> {
        static IDX: std::sync::OnceLock<boring::ex_data::Index<Ssl, std::net::IpAddr>> = std::sync::OnceLock::new();
        *IDX.get_or_init(|| Ssl::new_ex_index().expect("ex data index"))
    }

    /// Both configurations (`h2` + `http/1.1`, and `http/1.1` only) for a trust set.
    pub fn make_configs(roots: rustls::RootCertStore) -> (Arc<Config>, Arc<Config>) {
        let provider = provider();
        let verifier = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider).build().expect("certificate verifier");
        let mk = |h2| {
            let sessions: Sessions = Arc::default();
            Arc::new(Config { ctx: build_ctx(verifier.clone(), h2, sessions.clone()), sessions, h2 })
        };
        (mk(true), mk(false))
    }

    /// In-memory transport under the SSL object: ciphertext in, ciphertext out.
    #[derive(Default)]
    struct MemIo {
        inbuf: Vec<u8>,
        pos: usize,
        out: Vec<u8>,
        eof: bool,
    }

    impl Read for MemIo {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.pos >= self.inbuf.len() {
                self.inbuf.clear();
                self.pos = 0;
                return if self.eof { Ok(0) } else { Err(io::ErrorKind::WouldBlock.into()) };
            }
            let n = buf.len().min(self.inbuf.len() - self.pos);
            buf[..n].copy_from_slice(&self.inbuf[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    impl Write for MemIo {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.out.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    enum State {
        Handshaking(MidHandshakeSslStream<MemIo>),
        Ready(SslStream<MemIo>),
        /// Only while moving between the two states.
        Poisoned,
    }

    pub struct Core {
        state: State,
        plain: Vec<u8>,
        peer_closed: bool,
    }

    fn handshake_error(host_err: Option<String>, e: impl std::fmt::Display) -> io::Error {
        let why = host_err.unwrap_or_else(|| e.to_string());
        io::Error::new(io::ErrorKind::InvalidData, why)
    }

    impl Core {
        pub fn new(cfg: &Config, host: &str) -> io::Result<Core> {
            let mut ssl = Ssl::new(&cfg.ctx).map_err(io::Error::other)?;
            let key = match host.parse::<std::net::IpAddr>() {
                Ok(ip) => {
                    ssl.set_ex_data(ip_index(), ip);
                    None
                }
                Err(_) => {
                    ssl.set_hostname(host).map_err(io::Error::other)?;
                    Some(host.to_string())
                }
            };
            // Chromium offers ECH GREASE and the new ALPS codepoint with
            // empty settings for h2.
            ssl.set_enable_ech_grease(true);
            unsafe {
                boring_sys::SSL_set_alps_use_new_codepoint(ssl.as_ptr(), 1);
                if cfg.h2 {
                    boring_sys::SSL_add_application_settings(ssl.as_ptr(), b"h2".as_ptr(), 2, std::ptr::null(), 0);
                }
            }
            if let Some(k) = key {
                if let Some(s) = cfg.sessions.lock().unwrap().remove(&k) {
                    // The session came from this very context.
                    let _ = unsafe { ssl.set_session(&s) };
                }
            }
            let state = match ssl.connect(MemIo::default()) {
                Ok(s) => State::Ready(s),
                Err(HandshakeError::WouldBlock(m)) => State::Handshaking(m),
                Err(e) => return Err(handshake_error(VERIFY_ERROR.with(|v| v.borrow_mut().take()), e)),
            };
            Ok(Core { state, plain: Vec::new(), peer_closed: false })
        }

        fn io(&mut self) -> &mut MemIo {
            match &mut self.state {
                State::Handshaking(m) => m.get_mut(),
                State::Ready(s) => s.get_mut(),
                State::Poisoned => unreachable!(),
            }
        }

        pub fn is_handshaking(&self) -> bool {
            matches!(self.state, State::Handshaking(_))
        }

        pub fn is_h2(&self) -> bool {
            match &self.state {
                State::Ready(s) => s.ssl().selected_alpn_protocol() == Some(b"h2"),
                _ => false,
            }
        }

        /// Process ciphertext from the peer (an empty slice with `eof` set
        /// means the TCP connection ended).
        pub fn feed(&mut self, data: &[u8], eof: bool) -> io::Result<()> {
            {
                let io = self.io();
                io.inbuf.extend_from_slice(data);
                io.eof |= eof;
            }
            if let State::Handshaking(_) = self.state {
                let State::Handshaking(m) = std::mem::replace(&mut self.state, State::Poisoned) else { unreachable!() };
                match m.handshake() {
                    Ok(s) => self.state = State::Ready(s),
                    Err(HandshakeError::WouldBlock(m)) => {
                        self.state = State::Handshaking(m);
                        if eof {
                            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "connection closed during the TLS handshake"));
                        }
                        return Ok(());
                    }
                    Err(e) => return Err(handshake_error(VERIFY_ERROR.with(|v| v.borrow_mut().take()), e)),
                }
            }
            let State::Ready(s) = &mut self.state else { return Ok(()) };
            let mut chunk = [0u8; 16 * 1024];
            loop {
                match s.read(&mut chunk) {
                    Ok(0) => {
                        self.peer_closed = true;
                        return Ok(());
                    }
                    Ok(n) => self.plain.extend_from_slice(&chunk[..n]),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                    // A server that closes the socket without close_notify
                    // is a normal end of stream.
                    Err(_) if eof => {
                        self.peer_closed = true;
                        return Ok(());
                    }
                    Err(e) => return Err(io::Error::new(io::ErrorKind::InvalidData, e.to_string())),
                }
            }
        }

        pub fn take_plain(&mut self, out: &mut Vec<u8>) {
            out.append(&mut self.plain);
        }

        pub fn has_plain(&self) -> bool {
            !self.plain.is_empty()
        }

        pub fn peer_closed(&self) -> bool {
            self.peer_closed
        }

        pub fn write_plain(&mut self, data: &[u8]) -> io::Result<()> {
            match &mut self.state {
                State::Ready(s) => s.write_all(data),
                _ => Err(io::Error::new(io::ErrorKind::NotConnected, "TLS handshake not finished")),
            }
        }

        /// Move the pending ciphertext into `out`.
        pub fn take_out(&mut self, out: &mut Vec<u8>) {
            out.append(&mut self.io().out);
        }

        pub fn wants_write(&mut self) -> bool {
            !self.io().out.is_empty()
        }
    }

}

#[cfg(not(feature = "tls-boring"))]
mod imp {
    use super::*;
    use std::io::{Read, Write};
    use rustls::pki_types::ServerName;
    use rustls::{ClientConfig, ClientConnection};

    pub type Config = ClientConfig;

    pub fn make_configs(roots: rustls::RootCertStore) -> (Arc<Config>, Arc<Config>) {
        let provider = provider();
        let mut h1 = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("TLS protocol versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
        h1.alpn_protocols = vec![b"http/1.1".to_vec()];
        let mut both = h1.clone();
        both.alpn_protocols.insert(0, b"h2".to_vec());
        (Arc::new(both), Arc::new(h1))
    }

    pub struct Core {
        conn: ClientConnection,
        plain: Vec<u8>,
        peer_closed: bool,
    }

    impl Core {
        pub fn new(cfg: &Arc<Config>, host: &str) -> io::Result<Core> {
            let name = ServerName::try_from(host.to_string()).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.to_string()))?;
            let mut conn = ClientConnection::new(cfg.clone(), name).map_err(|e| io::Error::other(e.to_string()))?;
            conn.set_buffer_limit(None);
            Ok(Core { conn, plain: Vec::new(), peer_closed: false })
        }

        pub fn is_handshaking(&self) -> bool {
            self.conn.is_handshaking()
        }

        pub fn is_h2(&self) -> bool {
            self.conn.alpn_protocol() == Some(b"h2")
        }

        pub fn feed(&mut self, data: &[u8], eof: bool) -> io::Result<()> {
            let mut slice = data;
            if eof {
                // TCP EOF: let rustls see it.
                let _ = self.conn.read_tls(&mut slice);
            }
            loop {
                if !slice.is_empty() && self.conn.read_tls(&mut slice)? == 0 {
                    // The library takes no more input.
                    slice = &[];
                }
                let state = self.conn.process_new_packets().map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
                let avail = state.plaintext_bytes_to_read();
                if avail > 0 {
                    let start = self.plain.len();
                    self.plain.resize(start + avail, 0);
                    self.conn.reader().read_exact(&mut self.plain[start..])?;
                }
                if state.peer_has_closed() {
                    // Nothing after close_notify belongs to the session.
                    self.peer_closed = true;
                    slice = &[];
                }
                if slice.is_empty() {
                    break;
                }
            }
            if eof {
                self.peer_closed = true;
            }
            Ok(())
        }

        pub fn take_plain(&mut self, out: &mut Vec<u8>) {
            out.append(&mut self.plain);
        }

        pub fn has_plain(&self) -> bool {
            !self.plain.is_empty()
        }

        pub fn peer_closed(&self) -> bool {
            self.peer_closed
        }

        pub fn write_plain(&mut self, data: &[u8]) -> io::Result<()> {
            self.conn.writer().write_all(data)
        }

        pub fn take_out(&mut self, out: &mut Vec<u8>) {
            while self.conn.wants_write() {
                let _ = self.conn.write_tls(out);
            }
        }

        pub fn wants_write(&mut self) -> bool {
            self.conn.wants_write()
        }
    }
}

pub use imp::{make_configs, Config, Core};
