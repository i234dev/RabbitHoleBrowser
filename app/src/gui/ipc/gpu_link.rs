//! The connection WebGL commands take from a renderer to the GPU process: a
//! Unix stream socket the browser makes and hands one end of to each side. The
//! browser sees none of what goes through it. See docs/webgl.md.
//!
//! A message is its length, the length of the shared block that comes with it
//! (0: none) and its bytes; the block's descriptor travels with the first
//! byte. Never more than one message is read at a time, so a descriptor always
//! belongs to the message it arrived with. Neither end trusts the other: only
//! the renderer's end takes blocks, only read-only, and never larger than a
//! picture.

use std::collections::VecDeque;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use rabbithole_webgl::messages::{Block, Received, Transport, TransportError, HALF_SENT};

use super::shm::SharedBuffer;
use super::transport;

const HEAD: usize = 8;
/// Read at most this much more than has arrived: an announced length alone
/// takes no memory.
const STEP: usize = 1 << 20;
const MAX_BLOCK: usize = rabbithole_webgl::MAX_PIXELS * 4;

/// A picture's memory: written by the GPU process, read by the renderer.
#[derive(Debug)]
struct Shared {
    buffer: Mutex<SharedBuffer>,
    len: usize,
}

impl Block for Shared {
    fn len(&self) -> usize {
        self.len
    }
    fn write(&self, data: &[u8]) -> bool {
        let mut buffer = self.buffer.lock().unwrap_or_else(PoisonError::into_inner);
        buffer.is_writable() && buffer.as_mut_bytes().get_mut(..data.len()).map(|to| to.copy_from_slice(data)).is_some()
    }
    fn read(&self, to: &mut [u8]) -> bool {
        self.buffer.lock().unwrap_or_else(PoisonError::into_inner).copy_out(to)
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// One end.
pub(crate) struct Link {
    stream: UnixStream,
    /// What has arrived of the message being read, and its descriptor.
    read: Vec<u8>,
    fd: Option<OwnedFd>,
    takes_blocks: bool,
    /// Set when the connection broke, as opposed to nobody needing it any more.
    broken: Arc<AtomicBool>,
}

impl Link {
    fn new(end: OwnedFd, takes_blocks: bool) -> io::Result<Link> {
        let stream = UnixStream::from(end);
        transport::no_sigpipe(&stream)?;
        Ok(Link { stream, read: Vec::new(), fd: None, takes_blocks, broken: Default::default() })
    }

    pub fn renderer(end: OwnedFd) -> io::Result<Link> {
        Self::new(end, true)
    }

    pub fn service(end: OwnedFd) -> io::Result<Link> {
        Self::new(end, false)
    }

    pub fn broken(&self) -> Arc<AtomicBool> {
        self.broken.clone()
    }

    fn closed(&mut self) -> TransportError {
        self.shut_down();
        TransportError::Closed
    }

    /// Nothing more is read from an end that broke the rules.
    fn malformed(&mut self) -> TransportError {
        self.shut_down();
        self.read = Vec::new();
        self.fd = None;
        TransportError::Malformed
    }

    /// Waits until the socket can be read (or written). False: the deadline.
    fn wait(&self, events: libc::c_short, deadline: Option<Instant>) -> Result<bool, TransportError> {
        loop {
            let timeout = match deadline {
                None => -1,
                Some(at) => {
                    let left = at.saturating_duration_since(Instant::now());
                    // Rounded up: a wait of less than a millisecond is not none.
                    left.as_micros().div_ceil(1000).min(i32::MAX as u128) as i32
                }
            };
            let mut poll = libc::pollfd { fd: self.stream.as_raw_fd(), events, revents: 0 };
            // SAFETY: one live pollfd.
            match unsafe { libc::poll(&mut poll, 1, timeout) } {
                0 => return Ok(false),
                n if n > 0 => return Ok(true),
                _ if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted => {}
                _ => return Err(TransportError::Closed),
            }
        }
    }
}

impl Transport for Link {
    fn send(&mut self, message: &[u8], block: Option<&Arc<dyn Block>>, deadline: Instant) -> Result<(), TransportError> {
        let shared = match block {
            Some(b) => Some(b.as_any().downcast_ref::<Shared>().ok_or(TransportError::Malformed)?),
            None => None,
        };
        let len = u32::try_from(message.len()).map_err(|_| TransportError::Malformed)?;
        let mut head = [0; HEAD];
        head[..4].copy_from_slice(&len.to_le_bytes());
        head[4..].copy_from_slice(&(shared.map_or(0, |s| s.len) as u32).to_le_bytes());
        let guard = shared.map(|s| s.buffer.lock().unwrap_or_else(PoisonError::into_inner));
        let (total, mut sent, mut deadline) = (HEAD + message.len(), 0, deadline);
        while sent < total {
            let first = head.get(sent..).unwrap_or_default();
            let rest = &message[sent.saturating_sub(HEAD)..];
            let fd = guard.as_ref().filter(|_| sent == 0).map(|b| b.fd());
            match transport::send_now(&self.stream, first, rest, fd) {
                Ok(n) if n > 0 => {
                    if sent == 0 {
                        deadline = Instant::now() + HALF_SENT;
                    }
                    sent += n;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if !self.wait(libc::POLLOUT, Some(deadline))? {
                        // Nothing gone: the message can be sent again.
                        return Err(if sent == 0 { TransportError::Timeout } else { self.closed() });
                    }
                }
                _ => return Err(self.closed()),
            }
        }
        Ok(())
    }

    fn receive(&mut self, limit: usize, deadline: Option<Instant>) -> Result<Received, TransportError> {
        loop {
            let mut wanted = HEAD;
            if let Some(head) = self.read.get(..HEAD) {
                let word = |at: usize| u32::from_le_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]) as usize;
                let (len, block) = (word(0), word(4));
                // The descriptor came with the head or not at all.
                if len > limit || (block != 0) != self.fd.is_some() || block > MAX_BLOCK || (block != 0 && !self.takes_blocks) {
                    return Err(self.malformed());
                }
                wanted = HEAD + len;
                if self.read.len() == wanted {
                    let mut bytes = std::mem::take(&mut self.read);
                    bytes.drain(..HEAD);
                    let block = match self.fd.take() {
                        None => None,
                        Some(fd) => match SharedBuffer::map_readonly(fd, block) {
                            Ok(buffer) => Some(Arc::new(Shared { buffer: Mutex::new(buffer), len: block }) as Arc<dyn Block>),
                            Err(_) => {
                                return Err(self.malformed());
                            }
                        },
                    };
                    return Ok(Received { bytes, block });
                }
            }
            let start = self.read.len();
            self.read.resize(start + (wanted - start).min(STEP), 0);
            let mut fds = Vec::new();
            let got = transport::recv_now(&self.stream, &mut self.read[start..], &mut fds);
            self.read.truncate(start + *got.as_ref().unwrap_or(&0));
            if !fds.is_empty() {
                // Only ever one, with the first byte of a message.
                if start != 0 || fds.len() != 1 {
                    return Err(self.malformed());
                }
                self.fd = fds.pop();
            }
            match got {
                Ok(n) if n > 0 => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if !self.wait(libc::POLLIN, deadline)? {
                        return Err(TransportError::Timeout);
                    }
                }
                _ => return Err(self.closed()),
            }
        }
    }

    fn create_block(&mut self, len: usize) -> Option<Arc<dyn Block>> {
        if len == 0 || len > MAX_BLOCK {
            return None;
        }
        // Shared memory comes in whole words.
        let len = len.next_multiple_of(4);
        let buffer = SharedBuffer::create_for_reader(len).ok()?;
        Some(Arc::new(Shared { buffer: Mutex::new(buffer), len }))
    }

    fn shut_down(&mut self) {
        self.broken.store(true, Ordering::Relaxed);
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }
}

/// Bytes a renderer may have written that the GPU process has not read.
const MAX_QUEUED: usize = 32 << 20;

#[derive(Default)]
struct Outbox {
    messages: VecDeque<Vec<u8>>,
    /// Of the messages, and of the one being sent.
    bytes: usize,
    /// Nothing more comes: the sender ends when it has sent what there is.
    ended: bool,
}

/// The renderer's end with a thread that sends. The service reads nothing while
/// the driver compiles shaders, and what a page uploads then does not fit in
/// the socket: the page goes on meanwhile.
pub(crate) struct QueuedLink {
    link: Link,
    out: Arc<(Mutex<Outbox>, Condvar)>,
}

impl QueuedLink {
    pub fn new(link: Link) -> io::Result<QueuedLink> {
        let stream = link.stream.try_clone()?;
        let mut sender = Link { stream, read: Vec::new(), fd: None, takes_blocks: false, broken: link.broken.clone() };
        let out: Arc<(Mutex<Outbox>, Condvar)> = Default::default();
        let queue = out.clone();
        std::thread::Builder::new().name("webgl-send".into()).stack_size(256 << 10).spawn(move || {
            let (outbox, changed) = &*queue;
            loop {
                let mut o = changed
                    .wait_while(outbox.lock().unwrap_or_else(PoisonError::into_inner), |o| o.messages.is_empty() && !o.ended)
                    .unwrap_or_else(PoisonError::into_inner);
                let Some(message) = o.messages.pop_front() else { return };
                drop(o);
                // How long the service may be silent is up to who waits for it.
                let sent = loop {
                    match sender.send(&message, None, Instant::now() + Duration::from_secs(60)) {
                        Err(TransportError::Timeout) => {}
                        sent => break sent,
                    }
                };
                let mut o = outbox.lock().unwrap_or_else(PoisonError::into_inner);
                // (Emptied meanwhile by who shut it down.)
                o.bytes = o.bytes.saturating_sub(message.len());
                if sent.is_err() {
                    *o = Outbox { ended: true, ..Default::default() };
                }
                changed.notify_all();
            }
        })?;
        Ok(QueuedLink { link, out })
    }
}

impl Transport for QueuedLink {
    fn send(&mut self, message: &[u8], block: Option<&Arc<dyn Block>>, deadline: Instant) -> Result<(), TransportError> {
        if block.is_some() {
            return Err(TransportError::Malformed);
        }
        let (outbox, changed) = &*self.out;
        let mut o = outbox.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if o.ended {
                return Err(TransportError::Closed);
            }
            if o.bytes == 0 || o.bytes + message.len() <= MAX_QUEUED {
                break;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(TransportError::Timeout);
            }
            o = changed.wait_timeout(o, left).unwrap_or_else(PoisonError::into_inner).0;
        }
        o.bytes += message.len();
        o.messages.push_back(message.to_vec());
        changed.notify_all();
        Ok(())
    }

    fn receive(&mut self, limit: usize, deadline: Option<Instant>) -> Result<Received, TransportError> {
        self.link.receive(limit, deadline)
    }

    fn create_block(&mut self, len: usize) -> Option<Arc<dyn Block>> {
        self.link.create_block(len)
    }

    fn shut_down(&mut self) {
        self.link.shut_down();
        let (outbox, changed) = &*self.out;
        *outbox.lock().unwrap_or_else(PoisonError::into_inner) = Outbox { ended: true, ..Default::default() };
        changed.notify_all();
    }
}

impl Drop for QueuedLink {
    fn drop(&mut self) {
        let (outbox, changed) = &*self.out;
        outbox.lock().unwrap_or_else(PoisonError::into_inner).ended = true;
        changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rabbithole_webgl::client::Client;
    use rabbithole_webgl::command::Command;
    use rabbithole_webgl::service::{run, Budgets, End};
    use rabbithole_webgl::trace::Create;
    use std::io::Write;

    fn pair() -> (Link, Link) {
        let (a, b) = UnixStream::pair().unwrap();
        (Link::renderer(a.into()).unwrap(), Link::service(b.into()).unwrap())
    }
    fn soon() -> Instant {
        Instant::now() + Duration::from_secs(20)
    }

    #[test]
    fn messages_and_blocks_cross_whole_and_blocks_read_only() {
        let (mut renderer, mut service) = pair();
        let large: Vec<u8> = (0..5_000_000u32).map(|i| i as u8).collect();
        let expected = large.clone();
        let sender = std::thread::spawn(move || {
            renderer.send(b"small", None, soon()).unwrap();
            renderer.send(&large, None, soon()).unwrap();
            renderer.send(b"", None, soon()).unwrap();
            renderer
        });
        assert_eq!(service.receive(100, Some(soon())).unwrap().bytes, b"small");
        assert_eq!(service.receive(8 << 20, Some(soon())).unwrap().bytes, expected);
        assert_eq!(service.receive(8 << 20, Some(soon())).unwrap().bytes, b"");
        let mut renderer = sender.join().unwrap();
        assert_eq!(service.receive(100, Some(Instant::now())).unwrap_err(), TransportError::Timeout);

        let block = service.create_block(4098).unwrap();
        assert_eq!(block.len(), 4100);
        assert!(block.write(&[7; 4098]) && !block.write(&[7; 4101]));
        service.send(b"one", Some(&block), soon()).unwrap();
        service.send(b"two", None, soon()).unwrap();
        let one = renderer.receive(10, Some(soon())).unwrap();
        assert_eq!(one.bytes, b"one");
        let seen = one.block.unwrap();
        let mut bytes = [0; 4100];
        assert!(seen.read(&mut bytes) && bytes[..4098] == [7; 4098] && bytes[4098..] == [0; 2]);
        assert!(!seen.write(&[1]));
        assert!(!seen.read(&mut [0; 4101]));
        // The same memory, not a copy of it.
        assert!(block.write(&[9; 4]) && seen.read(&mut bytes) && bytes[..4] == [9; 4]);
        assert!(renderer.receive(10, Some(soon())).unwrap().block.is_none());
    }

    // A small message goes whole into a socket here, or not at all.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_full_socket_keeps_the_message_whole_or_unsent() {
        let (mut renderer, service) = pair();
        let mut sent = 0;
        let error = loop {
            match renderer.send(&[1; 1000], None, Instant::now()) {
                Ok(()) => sent += 1,
                Err(e) => break e,
            }
            assert!(sent < 100_000);
        };
        assert_eq!(error, TransportError::Timeout);
        assert!(!renderer.broken.load(Ordering::Relaxed));
        drop(service);
        assert_eq!(renderer.send(&[1; 1000], None, soon()).unwrap_err(), TransportError::Closed);
        assert!(renderer.broken.load(Ordering::Relaxed));
    }

    #[test]
    fn what_is_not_a_message_ends_the_connection() {
        // Too long, a block announced and not sent, a block nobody takes.
        let head = |len: u32, block: u32| [len.to_le_bytes(), block.to_le_bytes()].concat();
        for bytes in [head(1000, 0), head(0, 4), head(0, u32::MAX)] {
            for renderer in [false, true] {
                let (a, b) = UnixStream::pair().unwrap();
                (&a).write_all(&bytes).unwrap();
                let mut end = if renderer { Link::renderer(b.into()) } else { Link::service(b.into()) }.unwrap();
                assert_eq!(end.receive(999, Some(soon())).unwrap_err(), TransportError::Malformed);
                assert_eq!(end.receive(999, Some(soon())).unwrap_err(), TransportError::Closed);
            }
        }
        // A renderer has nothing to share with the service.
        let (mut renderer, mut service) = pair();
        let block = renderer.create_block(64).unwrap();
        renderer.send(b"x", Some(&block), soon()).unwrap();
        assert_eq!(service.receive(10, Some(soon())).unwrap_err(), TransportError::Malformed);
        // A block smaller than announced.
        let (mut renderer, service) = pair();
        let buffer = SharedBuffer::create_for_reader(64).unwrap();
        transport::send_now(&service.stream, &head(0, 1 << 20), &[], Some(buffer.fd())).unwrap();
        assert_eq!(renderer.receive(10, Some(soon())).unwrap_err(), TransportError::Malformed);
        // A descriptor nobody announced, and one in the middle of a message.
        let (mut renderer, service) = pair();
        transport::send_now(&service.stream, &head(0, 0), &[], Some(buffer.fd())).unwrap();
        assert_eq!(renderer.receive(10, Some(soon())).unwrap_err(), TransportError::Malformed);
        let (mut renderer, service) = pair();
        transport::send_now(&service.stream, &head(4, 0), b"ab", None).unwrap();
        transport::send_now(&service.stream, b"cd", &[], Some(buffer.fd())).unwrap();
        assert_eq!(renderer.receive(10, Some(soon())).unwrap_err(), TransportError::Malformed);
    }

    #[test]
    fn an_announced_length_takes_no_memory_until_it_arrives() {
        let (mut renderer, mut service) = pair();
        transport::send_now(&renderer.stream, &(50u32 << 20).to_le_bytes(), &[0; 4], None).unwrap();
        assert_eq!(service.receive(56 << 20, Some(Instant::now() + Duration::from_millis(20))).unwrap_err(), TransportError::Timeout);
        assert!(service.read.capacity() <= 2 * STEP);
        renderer.shut_down();
        assert_eq!(service.receive(56 << 20, None).unwrap_err(), TransportError::Closed);
    }

    #[test]
    fn a_page_writes_ahead_of_a_service_that_reads_nothing() {
        let (renderer, mut service) = pair();
        let broken = renderer.broken();
        let mut renderer = QueuedLink::new(renderer).unwrap();
        let megabyte = |i: usize| vec![i as u8; 1 << 20];
        let mut sent = 0;
        let start = Instant::now();
        while renderer.send(&megabyte(sent), None, Instant::now()).is_ok() {
            sent += 1;
            assert!(sent < 100);
        }
        // (What has begun to leave still counts.)
        assert_eq!(sent, MAX_QUEUED >> 20);
        assert!(start.elapsed() < Duration::from_secs(10), "it waited for nobody");
        assert_eq!(renderer.send(&[1], None, Instant::now() + Duration::from_millis(5)).unwrap_err(), TransportError::Timeout);
        service.send(b"still here", None, soon()).unwrap();
        assert_eq!(renderer.receive(100, Some(soon())).unwrap().bytes, b"still here");
        assert_eq!(service.receive(2 << 20, Some(soon())).unwrap().bytes, megabyte(0));
        renderer.send(b"last", None, soon()).unwrap();
        // What was written is still sent, in order, and then the end is seen.
        drop(renderer);
        for i in 1..sent {
            assert!(service.receive(2 << 20, Some(soon())).unwrap().bytes == megabyte(i), "{i}");
        }
        assert_eq!(service.receive(100, Some(soon())).unwrap().bytes, b"last");
        assert_eq!(service.receive(100, Some(soon())).unwrap_err(), TransportError::Closed);
        assert!(!broken.load(Ordering::Relaxed));
        // An end that is gone is told at a later message.
        let (renderer, service) = pair();
        let mut renderer = QueuedLink::new(renderer).unwrap();
        drop(service);
        while renderer.send(b"x", None, soon()).is_ok() {
            std::thread::yield_now();
        }
        assert_eq!(renderer.send(b"x", None, soon()).unwrap_err(), TransportError::Closed);
        assert!(renderer.link.broken.load(Ordering::Relaxed));
    }

    #[test]
    fn a_context_draws_through_it() {
        let (renderer, mut service) = pair();
        let broken = renderer.broken();
        let renderer = QueuedLink::new(renderer).unwrap();
        let thread = std::thread::spawn(move || run(&mut service, &mut |c: &Create| c.context().ok(), &Arc::new(Budgets::default()), &()));
        let client = Client::new(Box::new(renderer));
        let create = Create { width: 300, height: 200, version: 2, alpha: true, depth: true, stencil: false, premultiplied: true, preserve: false };
        let (mut context, remote) = client.create(&create).unwrap();
        for red in [0.0, 1.0, 0.0, 1.0] {
            remote.execute(&mut context, Command::ClearColor([red, 1.0, 0.0, 1.0])).unwrap();
            remote.execute(&mut context, Command::Clear(0x4000)).unwrap();
            let picture = remote.present(&mut context, true).unwrap().unwrap();
            assert_eq!(picture.len(), 300 * 200 * 4);
            assert!(picture.chunks(4).all(|p| p == [(red * 255.0) as u8, 255, 0, 255]));
        }
        drop((context, remote, client));
        assert_eq!(thread.join().unwrap(), End::Closed);
        // Nobody needed it any more: that is not a loss.
        assert!(!broken.load(Ordering::Relaxed));
    }
}
