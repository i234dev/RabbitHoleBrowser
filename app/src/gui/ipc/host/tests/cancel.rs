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

#[test]
fn closing_one_tab_only_ends_its_ordinary_requests() {
    let server = Silent::new();
    let (cfg, _jar) = cfg_with_jar();
    let host = Host::new(ProcessModel::Site, 2);
    let (process, end) = rig(&[KEY_127], true, &cfg);
    let _a = rig_tab(&process, 98, 1, &cfg, &server.origin);
    let _b = rig_tab(&process, 99, 1, &cfg, &server.origin);
    let (net, rpc) = renderer::connect_for_tests(end);
    let a = renderer::tab_fetcher_for_tests(&net, &rpc, 98, 1);
    let b = renderer::tab_fetcher_for_tests(&net, &rpc, 99, 1);
    let first = a.fetch_api_async(server.request("/one"));
    let other = b.fetch_api_async(server.request("/other"));
    let stop = CancelToken::new();
    let mut keep = server.request("/keep");
    keep.keepalive = true;
    keep.cancel = Some(stop.clone());
    let last = a.fetch_api_async(keep);
    for _ in 0..3 { server.arrived.recv_timeout(START).expect("all started"); }

    // No renderer-side cancellation. The browser has to end the wait.
    assert!(!host.finish_tab(&process, 98, 1));
    assert_eq!(server.closed.recv_timeout(PROMPT).unwrap(), "/one");
    assert!(first.recv_timeout(PROMPT).expect("renderer still waiting").is_err());
    assert!(matches!(other.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)));
    assert!(host.finish_tab(&process, 99, 1));
    assert_eq!(server.closed.recv_timeout(PROMPT).unwrap(), "/other");
    assert!(other.recv_timeout(PROMPT).expect("last tab still waiting").is_err());
    assert!(matches!(last.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)));
    stop.cancel();
    assert_eq!(server.closed.recv_timeout(PROMPT).unwrap(), "/keep");
    wait_idle(&process);
}

#[test]
fn abandoning_an_early_navigation_releases_its_connection() {
    let server = Silent::new();
    let (cfg, _jar) = cfg_with_jar();
    let to = early::ForTab {
        tab: 1, epoch: 1, home: None, handoffs: 0,
        fetcher: cfg.loader.fetcher, settings: cfg.settings, next_download_id: cfg.next_download_id, sink: sink().0,
    };
    let ticket = early::start(server.request("/early"), true, false, to).unwrap();
    server.arrived.recv_timeout(START).expect("navigation started");
    drop(ticket);
    assert_eq!(server.closed.recv_timeout(PROMPT).unwrap(), "/early");
}

#[test]
fn stopping_or_replacing_a_navigation_ends_the_head_wait() {
    let server = Silent::new();
    let host = TestHost::new(ProcessModel::Site, 2);
    let (handle, rx) = host.spawn(1, 1, Some(KEY_127));
    navigate(&handle, &format!("{}/stop", server.origin));
    server.arrived.recv_timeout(START).expect("navigation started");
    handle.send(ToContent::Stop);
    assert_eq!(server.closed.recv_timeout(PROMPT).unwrap(), "/stop");
    navigate(&handle, &format!("{}/replace", server.origin));
    server.arrived.recv_timeout(START).expect("second navigation started");
    handle.send(ToContent::LoadHtml { html: "<body>next</body>".into(), url: u(&server.origin), push_history: true });
    assert_eq!(server.closed.recv_timeout(PROMPT).unwrap(), "/replace");
    assert!(has_frame(&rx));
}

#[test]
fn aborting_then_leaving_a_page_ends_fetch_and_xhr_waits() {
    let server = Silent::new();
    let host = TestHost::new(ProcessModel::Site, 2);
    let (handle, rx) = host.spawn(1, 1, Some(KEY_127));
    let show = |html: &str| handle.send(ToContent::LoadHtml { html: html.into(), url: u(&server.origin), push_history: true });
    show(r#"<!doctype html><body>first<script>
        window.control = new AbortController();
        fetch('/abort', { signal: control.signal }).catch(() => {});
        fetch('/fetch');
        window.xhr = new XMLHttpRequest();
        xhr.open('GET', '/xhr');
        xhr.send();
    </script></body>"#);
    for _ in 0..3 { server.arrived.recv_timeout(START).expect("page request started"); }
    eval(&handle, &rx, "window.control.abort()");
    assert_eq!(server.closed.recv_timeout(PROMPT).unwrap(), "/abort");
    show("<!doctype html><body>second</body>");
    let gone: HashSet<_> = (0..2).map(|_| server.closed.recv_timeout(PROMPT).expect("old page still waiting")).collect();
    assert!(gone.contains("/fetch") && gone.contains("/xhr"), "{gone:?}");
}

#[test]
fn cancelling_a_queued_http2_request_preserves_the_active_stream() {
    use rabbithole_engine::net::h2::frame;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let mut cfg = config(view());
    cfg.loader.fetcher = Fetcher::isolated();
    cfg.loader.fetcher.timeout = Duration::from_secs(60);
    cfg.loader.fetcher.set_h2_prior_knowledge(&origin);
    let (fetcher, process) = bridge(&[KEY_127], &cfg);
    let start = |path: &str| {
        let token = CancelToken::new();
        let mut req = Request::get(u(&format!("{origin}{path}"))).with_dest(Destination::Empty)
            .from_client(Initiator::of(&u(&origin)));
        req.cancel = Some(token.clone());
        (token, fetcher.fetch_api_async(req))
    };
    let (ready, incoming) = channel();
    std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket.set_read_timeout(Some(START)).unwrap();
        let mut preface = [0; 24];
        socket.read_exact(&mut preface).unwrap();
        assert_eq!(&preface, frame::PREFACE);
        let settings = frame::settings_frame(&[(frame::SETTINGS_MAX_CONCURRENT_STREAMS, 1)]);
        socket.write_all(&settings.to_bytes()).unwrap();
        let (mut first, mut acknowledged) = (None, false);
        while first.is_none() || !acknowledged {
            let f = frame::Frame::read(&mut socket, 1 << 20).unwrap();
            match f.kind {
                frame::HEADERS => first = Some(f.stream),
                frame::SETTINGS if f.has(frame::FLAG_ACK) => acknowledged = true,
                frame::SETTINGS => socket.write_all(&frame::Frame::new(frame::SETTINGS, frame::FLAG_ACK, 0, vec![]).to_bytes()).unwrap(),
                _ => {}
            }
        }
        let _ = ready.send((first.unwrap(), socket));
    });
    let (held, first) = start("/hold");
    let (id, mut socket) = incoming.recv_timeout(START).expect("one stream in use, limit acknowledged");
    let (waiting, second) = start("/queued");
    let deadline = Instant::now() + START;
    loop {
        let streams = lock(&process.streams);
        if streams.len() == 2 && streams.values().all(|s| lock(&s.abort).is_some()) { break; }
        drop(streams);
        assert!(Instant::now() < deadline, "second wait never started");
        std::thread::sleep(Duration::from_millis(5));
    }
    waiting.cancel();
    assert!(second.recv_timeout(PROMPT).unwrap().is_err());
    let deadline = Instant::now() + PROMPT;
    while process.active.load(Ordering::SeqCst) != 1 {
        assert!(Instant::now() < deadline, "the queued request still holds a broker slot");
        std::thread::sleep(Duration::from_millis(5));
    }
    // Only the first request reached the wire. It can still receive a
    // normal answer on that same stream (HPACK static index 8, 200 OK).
    assert!(matches!(first.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)));
    let mut reply = Vec::new();
    frame::header_frames(id, &[0x88], true, 16384, None, &mut reply);
    socket.write_all(&reply).unwrap();
    assert_eq!(first.recv_timeout(PROMPT).unwrap().unwrap().response.status, 200);
    drop(held);
    wait_idle(&process);
}
