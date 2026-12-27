//! A local server that speaks HTTP and HTTPS on one port, as the upgrade of
//! an address with a port needs, for host names under `a.test` and `b.test`.
#![allow(dead_code)]

use rabbithole_net::{transport, Fetcher, Url};
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, DnType, IsCa, KeyPair};
use rustls::pki_types::PrivatePkcs8KeyDer;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex, OnceLock};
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
        let pem = format!("-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n", transport::base64_encode(root.der()));
        transport::install_loopback_ca(pem.as_bytes()).unwrap();
        transport::install_test_hosts(&["a.test", "b.test"]).unwrap();
        root
    })
}

#[derive(Debug, Clone)]
pub struct Seen {
    pub tls: bool,
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Seen {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    /// The host asked for, without the port.
    pub fn host(&self) -> &str {
        self.header("host").unwrap_or("").split(':').next().unwrap()
    }
}

pub struct Server {
    pub port: u16,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Server {
    pub fn url(&self, scheme: &str, host: &str, path: &str) -> Url {
        Url::parse_absolute(&format!("{scheme}://{host}:{}{path}", self.port)).unwrap()
    }

    /// The requests since the last call.
    pub fn seen(&self) -> Vec<Seen> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }
}

/// `status`, extra header lines and a body, as one response.
pub fn answer(status: &str, headers: &[&str], body: &str) -> String {
    let lines: String = headers.iter().map(|h| format!("{h}\r\n")).collect();
    format!("HTTP/1.1 {status}\r\n{lines}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
}

pub fn serve(respond: impl Fn(&Seen) -> String + Send + Sync + 'static) -> Server {
    serve_as(true, respond)
}

/// `good`: with a certificate of the trusted authority.
pub fn serve_as(good: bool, respond: impl Fn(&Seen) -> String + Send + Sync + 'static) -> Server {
    let root = trusted();
    let mut params = CertificateParams::new(["a.test", "*.a.test", "b.test", "*.b.test"].map(String::from).to_vec()).unwrap();
    params.distinguished_name.push(DnType::CommonName, "a.test");
    let pair = KeyPair::generate().unwrap();
    let certificate = if good { params.signed_by(&pair, root) } else { params.signed_by(&pair, &authority("Unknown")) }.unwrap();
    let key = PrivatePkcs8KeyDer::from(pair.serialize_der()).into();
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider).with_safe_default_protocol_versions().unwrap().with_no_client_auth()
        .with_single_cert(vec![certificate.der().clone()], key).unwrap();
    let (config, respond) = (Arc::new(config), Arc::new(respond));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
    let log = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let (config, respond, log) = (config.clone(), respond.clone(), log.clone());
            std::thread::spawn(move || {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
                let mut first = [0u8; 1];
                if !matches!(stream.peek(&mut first), Ok(1)) { return; }
                if first[0] == 0x16 {
                    let mut tls = rustls::ServerConnection::new(config).unwrap();
                    one(true, &mut rustls::Stream::new(&mut tls, &mut stream), &log, &*respond);
                    tls.send_close_notify();
                    let _ = tls.complete_io(&mut stream);
                } else {
                    one(false, &mut stream, &log, &*respond);
                }
            });
        }
    });
    Server { port, seen }
}

fn one(tls: bool, stream: &mut (impl Read + Write), log: &Mutex<Vec<Seen>>, respond: &dyn Fn(&Seen) -> String) {
    let mut reader = BufReader::new(stream);
    let mut lines = Vec::new();
    loop {
        let mut line = String::new();
        if !matches!(reader.read_line(&mut line), Ok(n) if n > 0) { return; }
        let line = line.trim_end().to_string();
        if line.is_empty() { break; }
        lines.push(line);
    }
    let mut first = lines[0].split(' ');
    let (method, path) = (first.next().unwrap().to_string(), first.next().unwrap().to_string());
    let headers: Vec<_> = lines[1..].iter().filter_map(|l| l.split_once(':')).map(|(k, v)| (k.to_ascii_lowercase(), v.trim().to_string())).collect();
    let length = headers.iter().find(|(k, _)| k == "content-length").and_then(|(_, v)| v.parse().ok()).unwrap_or(0);
    let mut body = vec![0; length];
    if reader.read_exact(&mut body).is_err() { return; }
    let seen = Seen { tls, method, path, headers, body: String::from_utf8_lossy(&body).into_owned() };
    let response = respond(&seen);
    log.lock().unwrap().push(seen);
    let stream = reader.get_mut();
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

pub fn fetcher() -> Fetcher {
    let mut f = Fetcher::isolated();
    f.timeout = Duration::from_secs(10);
    f.cookies = Some(Default::default());
    f
}

/// A plain listener for tests that write the protocol themselves.
pub fn accept(listener: &TcpListener) -> TcpStream {
    listener.accept().unwrap().0
}
