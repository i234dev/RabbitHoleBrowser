//! Cancellation before a response head crosses the process boundary.
use super::*;

const START: Duration = Duration::from_secs(10);
const PROMPT: Duration = Duration::from_secs(3);

/// The test knows the connection is in use before aborting. Only /next gets
/// an answer. The other end must close without any help from the server.
struct Silent {
    origin: String,
    arrived: Receiver<String>,
    closed: Receiver<String>,
}

impl Silent {
    fn new() -> Self {
        let (enter, arrived) = channel();
        let (leave, closed) = channel();
        let port = serve_conn(move |head, mut socket| {
            let path = path_of(&head);
            if path == "/next" {
                respond(&mut socket, "text/plain", "Cache-Control: no-store\r\n", b"next");
                return;
            }
            if path == "/redirect" {
                let _ = socket.write_all(b"HTTP/1.1 302 Found\r\nLocation: /next\r\nContent-Length: 9\r\n\r\n");
            }
            let _ = socket.set_read_timeout(Some(Duration::from_secs(30)));
            let _ = enter.send(head);
            let mut probe = [0];
            let gone = match socket.read(&mut probe) {
                Ok(n) => n == 0,
                Err(e) => matches!(e.kind(), io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted),
            };
            if gone { let _ = leave.send(path); }
        });
        Self { origin: format!("http://127.0.0.1:{port}"), arrived, closed }
    }

    fn request(&self, path: &str) -> Request {
        Request::get(u(&format!("{}{path}", self.origin))).with_dest(Destination::Empty)
            .from_client(Initiator::of(&u(&self.origin)))
    }

    fn broker(&self) -> (Fetcher, Arc<Process>) {
        let (mut cfg, _jar) = cfg_with_jar();
        cfg.loader.fetcher.timeout = Duration::from_secs(60);
        bridge(&["http://127.0.0.1"], &cfg)
    }
}

#[test]
fn six_cancelled_head_waits_leave_room_for_the_seventh_request() {
    let server = Silent::new();
    let (fetcher, process) = server.broker();
    let mut pending = Vec::new();
    for i in 0..6 {
        let mut req = server.request(&format!("/held{i}"));
        let token = CancelToken::new();
        req.cancel = Some(token.clone());
        pending.push((token, fetcher.fetch_api_stream_async(req)));
    }
    for _ in 0..6 { server.arrived.recv_timeout(START).expect("all six connections occupied"); }

    let start = Instant::now();
    for (token, _) in &pending { token.cancel(); }
    let next = fetcher.fetch_api_async(server.request("/next"));
    let left = || PROMPT.saturating_sub(start.elapsed());
    let answer = next.recv_timeout(left()).expect("seventh request still waiting").unwrap();
    assert_eq!(answer.response.body, b"next");
    let mut closed = HashSet::new();
    for (_, reply) in pending {
        assert!(reply.recv_timeout(left()).expect("renderer still waiting").is_err());
        closed.insert(server.closed.recv_timeout(left()).expect("browser still connected"));
    }
    assert_eq!(closed.len(), 6);
    wait_idle(&process);
}

#[test]
fn cancelling_a_buffered_request_also_covers_preflight_and_redirects() {
    let server = Silent::new();
    let (fetcher, process) = server.broker();
    for path in ["/ordinary", "/preflight", "/redirect"] {
        let mut req = server.request(path);
        if path == "/preflight" {
            req = req.from_client(Initiator::of(&u("http://127.0.0.1:1/"))).with_header("X-Test", "one");
        }
        let token = CancelToken::new();
        req.cancel = Some(token.clone());
        let reply = fetcher.fetch_api_async(req);
        let head = server.arrived.recv_timeout(START).expect("request started");
        assert_eq!(head.starts_with("OPTIONS "), path == "/preflight", "{path}");
        token.cancel();
        assert!(reply.recv_timeout(PROMPT).expect("renderer still waiting").is_err());
        assert_eq!(server.closed.recv_timeout(PROMPT).expect("browser still connected"), path);
        wait_idle(&process);
    }
}

#[test]
fn an_already_cancelled_request_never_starts() {
    let server = Silent::new();
    let (fetcher, process) = server.broker();
    let mut req = server.request("/held");
    let token = CancelToken::new();
    token.cancel();
    req.cancel = Some(token);
    assert!(fetcher.fetch_api_async(req).recv_timeout(PROMPT).expect("never sent").is_err());
    wait_idle(&process);
    assert!(server.arrived.try_recv().is_err());
}
