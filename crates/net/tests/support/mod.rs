//! Local servers for the access policy tests.
#![allow(dead_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once};

/// A listener that nothing may connect to. It never accepts on its own, so a
/// connection that was opened is still in the backlog when checked.
pub struct Forbidden(pub TcpListener);

impl Forbidden {
    pub fn new() -> Forbidden {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.set_nonblocking(true).unwrap();
        Forbidden(l)
    }

    pub fn port(&self) -> u16 {
        self.0.local_addr().unwrap().port()
    }

    #[track_caller]
    pub fn untouched(&self) {
        match self.0.accept() {
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            other => panic!("the forbidden server saw a connection: {other:?}"),
        }
    }
}

pub struct Server {
    pub addr: SocketAddr,
    pub connections: Arc<AtomicUsize>,
    /// Request lines, in arrival order.
    pub requests: Arc<Mutex<Vec<String>>>,
}

impl Server {
    pub fn url(&self, path: &str) -> rabbithole_net::Url {
        rabbithole_net::Url::parse_absolute(&format!("http://{}{path}", self.addr)).unwrap()
    }

    pub fn hits(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

/// Serve `respond(request line)` on `listener`, keeping connections alive.
pub fn serve_on(listener: TcpListener, respond: impl Fn(&str) -> String + Send + Sync + 'static) -> Server {
    listener.set_nonblocking(false).unwrap();
    let addr = listener.local_addr().unwrap();
    let connections = Arc::new(AtomicUsize::new(0));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let (count, seen, respond) = (connections.clone(), requests.clone(), Arc::new(respond));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { break };
            count.fetch_add(1, Ordering::SeqCst);
            let (seen, respond) = (seen.clone(), respond.clone());
            std::thread::spawn(move || connection(stream, &seen, &*respond));
        }
    });
    Server { addr, connections, requests }
}

pub fn serve(respond: impl Fn(&str) -> String + Send + Sync + 'static) -> Server {
    serve_on(TcpListener::bind("127.0.0.1:0").unwrap(), respond)
}

fn connection(stream: TcpStream, seen: &Mutex<Vec<String>>, respond: &dyn Fn(&str) -> String) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut stream = stream;
    loop {
        let (mut first, mut length) = (String::new(), 0);
        loop {
            let mut line = String::new();
            if !matches!(reader.read_line(&mut line), Ok(n) if n > 0) {
                return;
            }
            if line == "\r\n" {
                break;
            }
            if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                length = v.trim().parse().unwrap_or(0);
            }
            if first.is_empty() {
                first = line.trim_end().to_string();
            }
        }
        let mut body = vec![0; length];
        if reader.read_exact(&mut body).is_err() {
            return;
        }
        seen.lock().unwrap().push(first.clone());
        if stream.write_all(respond(&first).as_bytes()).is_err() {
            return;
        }
    }
}

pub fn reply(status: &str, headers: &str, body: &str) -> String {
    format!("HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\n\r\n{body}", body.len())
}

/// Uncached 200.
pub fn ok(body: &str) -> String {
    reply("200 OK", "Cache-Control: no-store\r\nContent-Type: text/plain\r\n", body)
}

/// A fresh cache directory for this test process.
pub fn isolate_cache() -> std::path::PathBuf {
    static ONCE: Once = Once::new();
    let dir = std::env::temp_dir().join(format!("rh-access-{}", std::process::id())).join("http");
    ONCE.call_once(|| std::env::set_var("RH_CACHE_DIR", &dir));
    dir
}
