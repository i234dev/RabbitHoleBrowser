//! The receive windows of HTTP/2, against a peer that counts what it sends.

use rabbithole_net::h2::{frame, hpack, H2Conn, H2Response};
use rabbithole_net::transport::Stream;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(30);
const STREAM_WINDOW: usize = 6 << 20;

#[derive(Debug, PartialEq)]
enum Event {
    /// The connection window has been closed for a second, after this many bytes.
    Stalled(usize),
    /// Everything was sent.
    Sent,
    Reset(u32),
}

/// Answer `streams` requests, then send `each` bytes on every one of them.
/// An `obedient` peer waits for the connection window.
fn peer(streams: usize, each: usize, obedient: bool) -> (H2Conn, Receiver<Event>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let socket = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (events, seen) = channel();
    std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let mut reader = s.try_clone().unwrap();
        let mut preface = [0; 24];
        reader.read_exact(&mut preface).unwrap();
        s.write_all(&frame::settings_frame(&[]).to_bytes()).unwrap();
        let (to_writer, frames) = channel();
        let from_reader = events.clone();
        std::thread::spawn(move || {
            while let Ok(f) = frame::Frame::read(&mut reader, 1 << 20) {
                let number = |at: usize| u32::from_be_bytes(f.payload[at..at + 4].try_into().unwrap());
                match f.kind {
                    frame::RST_STREAM => drop(from_reader.send(Event::Reset(number(0)))),
                    frame::HEADERS => drop(to_writer.send((f.stream, 0))),
                    frame::WINDOW_UPDATE if f.stream == 0 => drop(to_writer.send((0, number(0) as usize))),
                    _ => {}
                }
            }
        });
        let mut window = 65_535;
        let mut ids = Vec::new();
        let mut encoder = hpack::Encoder::new(4096);
        while ids.len() < streams {
            let Ok((id, credit)) = frames.recv() else { return };
            window += credit;
            if id != 0 {
                let block = encoder.encode(&[(":status".into(), "200".into())]);
                let mut out = Vec::new();
                frame::header_frames(id, &block, false, 16384, None, &mut out);
                s.write_all(&out).unwrap();
                ids.push(id);
            }
        }
        let mut sent = 0;
        for id in ids {
            let mut left = each;
            while left > 0 {
                let n = left.min(16384);
                window += frames.try_iter().map(|(_, credit)| credit).sum::<usize>();
                while obedient && window < n {
                    match frames.recv_timeout(Duration::from_secs(1)) {
                        Ok((_, credit)) => window += credit,
                        Err(RecvTimeoutError::Timeout) => drop(events.send(Event::Stalled(sent))),
                        Err(_) => return,
                    }
                }
                window = window.saturating_sub(n);
                left -= n;
                sent += n;
                let end = if left == 0 { frame::FLAG_END_STREAM } else { 0 };
                if s.write_all(&frame::Frame::new(frame::DATA, end, id, vec![b'x'; n]).to_bytes()).is_err() {
                    return;
                }
            }
        }
        let _ = events.send(Event::Sent);
        // Keep the connection until the other side is done with it.
        while frames.recv().is_ok() {}
    });
    (H2Conn::handshake(Stream::Plain(socket), WAIT).unwrap(), seen)
}

fn open(conn: &H2Conn) -> H2Response {
    conn.send_request("GET", "http", "localhost", "/", &[], None, None, WAIT, None).unwrap()
}

fn length(mut response: H2Response) -> std::io::Result<usize> {
    let mut body = Vec::new();
    response.body.read_to_end(&mut body).map(|_| body.len())
}

#[test]
fn a_stream_holds_its_window_and_no_more() {
    let (conn, events) = peer(1, STREAM_WINDOW, true);
    let response = open(&conn);
    assert_eq!(events.recv_timeout(WAIT), Ok(Event::Sent));
    assert_eq!(length(response).unwrap(), STREAM_WINDOW);

    let (conn, events) = peer(1, STREAM_WINDOW + 1, true);
    let response = open(&conn);
    let first: Vec<_> = (0..2).map(|_| events.recv_timeout(WAIT).unwrap()).collect();
    assert!(first.contains(&Event::Reset(frame::FLOW_CONTROL_ERROR)), "{first:?}");
    assert!(length(response).is_err());
}

#[test]
fn a_connection_opens_its_window_as_its_streams_are_read() {
    let (conn, events) = peer(10, STREAM_WINDOW, true);
    let responses: Vec<_> = (0..10).map(|_| open(&conn)).collect();
    let Event::Stalled(unread) = events.recv_timeout(WAIT).unwrap() else { panic!("60 MiB were sent and none was read") };
    assert!((32 << 20..=47 << 20).contains(&unread), "{unread}");
    for response in responses {
        assert_eq!(length(response).unwrap(), STREAM_WINDOW);
    }
}

/// What a dropped response had not read opens the window too.
#[test]
fn a_dropped_stream_gives_its_part_of_the_window_back() {
    let (conn, events) = peer(10, STREAM_WINDOW, true);
    let mut responses: Vec<_> = (0..10).map(|_| open(&conn)).collect();
    assert!(matches!(events.recv_timeout(WAIT).unwrap(), Event::Stalled(_)));
    let last = responses.pop().unwrap();
    drop(responses);
    assert_eq!(length(last).unwrap(), STREAM_WINDOW);
}

#[test]
fn a_connection_ends_when_its_window_is_exceeded() {
    let (conn, _events) = peer(10, STREAM_WINDOW, false);
    let _responses: Vec<_> = (0..10).map(|_| open(&conn)).collect();
    let end = Instant::now() + Duration::from_secs(10);
    while conn.is_usable() {
        assert!(Instant::now() < end, "60 MiB were sent and none was read");
        std::thread::sleep(Duration::from_millis(10));
    }
}
