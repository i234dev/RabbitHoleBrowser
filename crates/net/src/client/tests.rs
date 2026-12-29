use super::*;
use crate::h2::{frame, hpack};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};

const WAIT: Duration = Duration::from_secs(10);

struct Peer {
    addr: SocketAddr,
    accepted: Arc<AtomicUsize>,
    stopping: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Peer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let accepted = Arc::new(AtomicUsize::new(0));
        let stopping = Arc::new(AtomicBool::new(false));
        let (count, stop) = (accepted.clone(), stopping.clone());
        let thread = thread::spawn(move || {
            let mut sockets = Vec::new();
            let mut workers = Vec::new();
            for socket in listener.incoming() {
                let Ok(socket) = socket else { break };
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                let number = count.fetch_add(1, Ordering::SeqCst);
                sockets.push(socket.try_clone().unwrap());
                workers.push(thread::spawn(move || serve(socket, number)));
            }
            for socket in sockets {
                let _ = socket.shutdown(Shutdown::Both);
            }
            for worker in workers {
                let _ = worker.join();
            }
        });
        Self { addr, accepted, stopping, thread: Some(thread) }
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::SeqCst);
        // Wake accept; the stop check excludes this socket from the count.
        let _ = TcpStream::connect_timeout(&self.addr, WAIT);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn serve(socket: TcpStream, number: usize) {
    socket.set_read_timeout(Some(WAIT)).unwrap();
    socket.set_write_timeout(Some(WAIT)).unwrap();
    let mut writer = socket.try_clone().unwrap();
    let mut reader = BufReader::new(socket);
    let mut preface = [0; 24];
    if reader.read_exact(&mut preface).is_err() || &preface != frame::PREFACE {
        return;
    }
    let _ = writer.write_all(&frame::settings_frame(&[]).to_bytes());
    let mut decoder = hpack::Decoder::new(65536);
    let mut encoder = hpack::Encoder::new(4096);
    let mut held = None;
    while let Ok(f) = frame::Frame::read(&mut reader, 1 << 20) {
        match f.kind {
            frame::SETTINGS if !f.has(frame::FLAG_ACK) => {
                let _ = writer.write_all(&frame::Frame::new(frame::SETTINGS, frame::FLAG_ACK, 0, vec![]).to_bytes());
            }
            frame::HEADERS => {
                let Ok(fragment) = f.header_block_fragment() else { return };
                let Ok(headers) = decoder.decode(fragment) else { return };
                let Some((_, path)) = headers.iter().find(|(name, _)| name == ":path") else { return };
                let body = format!("GET {path} conn{number}").into_bytes();
                let headers = encoder.encode(&[(":status".into(), "200".into()), ("content-length".into(), body.len().to_string())]);
                let mut out = Vec::new();
                frame::header_frames(f.stream, &headers, false, 16384, None, &mut out);
                if writer.write_all(&out).is_err() {
                    return;
                }
                if path == "/hold" {
                    // Keep a body outstanding until another stream arrives.
                    held = Some((f.stream, body));
                } else {
                    let _ = writer.write_all(&frame::Frame::new(frame::DATA, frame::FLAG_END_STREAM, f.stream, body).to_bytes());
                    if let Some((stream, body)) = held.take() {
                        let _ = writer.write_all(&frame::Frame::new(frame::DATA, frame::FLAG_END_STREAM, stream, body).to_bytes());
                    }
                }
            }
            frame::GOAWAY => return,
            _ => {}
        }
    }
}

fn get(client: &Arc<Client>, url: &Url) -> Result<WireResponse, ClientError> {
    client.send(&WireRequest {
        method: "GET", url, headers: &[], body: None,
        priority: Priority::Medium, incremental: false, read_timeout: None, cancel: None,
    }, WAIT)
}

#[test]
fn a_request_during_a_preconnect_waits_for_its_connection() {
    let peer = Peer::start();
    let client = Arc::new(Client::new(6));
    let url = Url::parse_absolute(&format!("http://{}/after", peer.addr)).unwrap();
    client.h2c.lock().unwrap().insert(origin_key(&url));
    let (resume_tx, resume_rx) = mpsc::sync_channel(1);
    let (waiting_tx, waiting_rx) = mpsc::sync_channel(1);
    *client.before_preconnect.lock().unwrap() = Some(Box::new(move || {
        resume_rx.recv_timeout(WAIT).expect("release the preconnect");
    }));
    *client.on_preconnect_wait.lock().unwrap() = Some(Box::new(move || waiting_tx.send(()).unwrap()));
    assert!(client.preconnect(&url, WAIT, Box::new(())));
    assert!(!client.preconnect(&url, WAIT, Box::new(())), "one is being made");
    let (asker, asked) = (client.clone(), url.clone());
    let worker = thread::spawn(move || {
        let mut body = Vec::new();
        get(&asker, &asked).unwrap().body.read_to_end(&mut body).unwrap();
        body
    });
    // Only a request that found the preconnect under way sends this.
    waiting_rx.recv_timeout(WAIT).expect("the request waits");
    resume_tx.send(()).unwrap();
    let body = worker.join().unwrap();
    assert!(!client.preconnect(&url, WAIT, Box::new(())), "a usable connection exists");
    client.clear();
    let connections = peer.accepted.load(Ordering::SeqCst);
    drop(peer);
    assert_eq!(body, b"GET /after conn0");
    assert_eq!(connections, 1);
}

#[test]
fn stale_h2_miss_reuses_published_connection_and_preserves_its_stream() {
    let peer = Peer::start();
    let client = Arc::new(Client::new(6));
    let first_url = Url::parse_absolute(&format!("http://{}/hold", peer.addr)).unwrap();
    let raced_url = Url::parse_absolute(&format!("http://{}/raced", peer.addr)).unwrap();
    client.h2c.lock().unwrap().insert(origin_key(&first_url));
    let (miss_tx, miss_rx) = mpsc::sync_channel(1);
    let (resume_tx, resume_rx) = mpsc::sync_channel(1);
    *client.after_h2_miss.lock().unwrap() = Some(Box::new(move || {
        miss_tx.send(()).unwrap();
        resume_rx.recv_timeout(WAIT).expect("release stale-miss request");
    }));
    let raced_client = client.clone();
    let (done_tx, done_rx) = mpsc::sync_channel(1);
    let worker = thread::spawn(move || {
        let result = get(&raced_client, &raced_url).map_err(|error| format!("{error:?}")).and_then(|mut response| {
            let mut body = Vec::new();
            response.body.read_to_end(&mut body).map_err(|error| error.to_string())?;
            Ok((response.protocol, body))
        });
        let _ = done_tx.send(result);
    });
    miss_rx.recv_timeout(WAIT).expect("pause after the fast-path miss");
    let mut first = get(&client, &first_url).expect("publish the first connection");
    assert_eq!(first.protocol, "h2");
    assert_eq!(client.live_h2(&origin_key(&first_url)).unwrap().open_streams(), 1);
    resume_tx.send(()).unwrap();
    let raced = done_rx.recv_timeout(WAIT).expect("stale-miss request completes");
    let mut first_body = Vec::new();
    let first_result = first.body.read_to_end(&mut first_body);
    client.clear();
    worker.join().unwrap();
    let connections = peer.accepted.load(Ordering::SeqCst);
    drop(peer);
    assert_eq!(raced.unwrap(), ("h2", b"GET /raced conn0".to_vec()));
    first_result.expect("the published connection's outstanding body survives");
    assert_eq!(first_body, b"GET /hold conn0");
    assert_eq!(connections, 1, "a stale miss must not open a second connection");
}

/// Over HTTP/1.1 a request that starts while another is at work takes that
/// one's connection when it is free before a new one is made, which goes to
/// the pool.
#[test]
fn a_request_takes_a_connection_that_is_free_before_its_own_is_made() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (held_tx, held_rx) = mpsc::channel::<()>();
    let held = Arc::new(Mutex::new(held_rx));
    thread::spawn(move || {
        for (number, socket) in listener.incoming().enumerate() {
            let Ok(mut socket) = socket else { break };
            let held = held.clone();
            thread::spawn(move || {
                let mut reader = BufReader::new(socket.try_clone().unwrap());
                loop {
                    let mut head = Vec::new();
                    while !head.ends_with(b"\r\n\r\n") {
                        let mut byte = [0];
                        if reader.read_exact(&mut byte).is_err() {
                            return;
                        }
                        head.push(byte[0]);
                    }
                    if head.starts_with(b"GET /held") {
                        let _ = held.lock().unwrap().recv_timeout(WAIT);
                    }
                    let _ = write!(socket, "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nconn{number}");
                }
            });
        }
    });
    let client = Arc::new(Client::new(6));
    let fetch = |path: &str| {
        let (client, url) = (client.clone(), Url::parse_absolute(&format!("http://{addr}{path}")).unwrap());
        thread::spawn(move || {
            let mut body = String::new();
            get(&client, &url).unwrap().body.read_to_string(&mut body).unwrap();
            body
        })
    };
    let first = fetch("/held");
    let key = origin_key(&Url::parse_absolute(&format!("http://{addr}/")).unwrap());
    let start = Instant::now();
    while client.stats.connections.load(Ordering::SeqCst) == 0 || !client.has_connection_h1(&key) {
        assert!(start.elapsed() < WAIT);
        thread::sleep(Duration::from_millis(2));
    }
    let (dialing_tx, dialing_rx) = mpsc::channel();
    let (dial_tx, dial_rx) = mpsc::channel::<()>();
    *client.before_dial.lock().unwrap() = Some(Box::new(move || {
        dialing_tx.send(()).unwrap();
        dial_rx.recv_timeout(WAIT).expect("release the connection");
    }));
    let second = fetch("/next");
    dialing_rx.recv_timeout(WAIT).expect("the second request connects");
    held_tx.send(()).unwrap();
    assert_eq!(first.join().unwrap(), "conn0");
    assert_eq!(second.join().unwrap(), "conn0", "it waited for its own connection");
    dial_tx.send(()).unwrap();
    while client.idle.lock().unwrap().get(&key).map_or(0, Vec::len) != 2 {
        assert!(start.elapsed() < WAIT, "the connection made did not reach the pool");
        thread::sleep(Duration::from_millis(2));
    }
    // (The slot it held is given back just after.)
    while client.limiter.st.lock().unwrap().0.contains_key(&key) {
        assert!(start.elapsed() < WAIT, "a slot was kept");
        thread::sleep(Duration::from_millis(2));
    }
}

/// Six requests to a host at once, and the most urgent one of the queue takes
/// the first slot that is free, whoever asked before it.
#[test]
fn a_full_host_takes_the_most_urgent_request_of_its_queue_next() {
    use crate::fetch::{Destination, Fetcher, Request};
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (arrived_tx, arrived) = mpsc::channel();
    // (One answer for each message, and all of them once the sender is gone.)
    let (answer, answers) = mpsc::channel::<()>();
    let answers = Arc::new(Mutex::new(answers));
    thread::spawn(move || {
        for socket in listener.incoming() {
            let (mut socket, arrived, answers) = (socket.unwrap(), arrived_tx.clone(), answers.clone());
            thread::spawn(move || {
                let mut reader = BufReader::new(socket.try_clone().unwrap());
                loop {
                    let mut head = String::new();
                    while !head.ends_with("\r\n\r\n") {
                        if !matches!(reader.read_line(&mut head), Ok(n) if n > 0) {
                            return;
                        }
                    }
                    let _ = arrived.send(head.split(' ').nth(1).unwrap().to_string());
                    let _ = answers.lock().unwrap().recv();
                    let _ = socket.write_all(b"HTTP/1.1 200 OK\r\nCache-Control: no-store\r\nContent-Length: 1\r\n\r\nx");
                }
            });
        }
    });
    let fetcher = Fetcher::isolated();
    let url = |path: &str| Url::parse_absolute(&format!("http://{addr}{path}")).unwrap();
    let key = origin_key(&url("/"));
    let ask = |requests: Vec<Request>| {
        let fetcher = fetcher.clone();
        thread::spawn(move || fetcher.request_many(&requests, 1).into_iter().filter(Result::is_ok).count())
    };
    let images = |kind: &str| (0..6).map(|i| Request::get(url(&format!("/{kind}{i}"))).with_dest(Destination::Image)).collect::<Vec<_>>();
    let queued = |active: usize, waiting: usize| {
        let start = Instant::now();
        loop {
            let now = fetcher.net.client.limiter.st.lock().unwrap().0.get(&key).map_or((0, 0), |h| (h.active, h.waiters.len()));
            if now == (active, waiting) {
                return;
            }
            assert!(start.elapsed() < WAIT, "{now:?} active and waiting, not {:?}", (active, waiting));
            thread::sleep(Duration::from_millis(2));
        }
    };
    let first = ask(images("first"));
    for _ in 0..6 {
        assert!(arrived.recv_timeout(WAIT).unwrap().starts_with("/first"));
    }
    let more = ask(images("more"));
    queued(6, 6);
    let style = ask(vec![Request::get(url("/style")).with_dest(Destination::Style)]);
    queued(6, 7);
    assert!(arrived.try_recv().is_err(), "a seventh request at once");
    answer.send(()).unwrap();
    assert_eq!(arrived.recv_timeout(WAIT).unwrap(), "/style");
    queued(6, 6);
    drop(answer);
    assert_eq!((first.join().unwrap(), more.join().unwrap(), style.join().unwrap()), (6, 6, 1));
}
