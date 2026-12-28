//! Framed message channel over a Unix `SOCK_STREAM` socketpair, with file
//! descriptor passing (`SCM_RIGHTS`). See docs/multiprocess.md ("Transport").
//!
//! Wire format: `u32 length (LE) + u8 kind + payload`. File descriptors travel
//! as ancillary data attached to the header bytes of the same message.
//! macOS sends credited pixel chunks here. Linux uses [`super::shm`].
//!
//! The peer may be hostile: an announced length above [`MAX_PAYLOAD`] is an
//! error before any allocation, payload memory grows only as bytes actually
//! arrive, and at most [`MAX_FDS`] descriptors are accepted per message.
//!
//! Threading: a `Channel` is `Send + Sync`. Sending and receiving use separate
//! duplicated handles of the same socket, each behind its own mutex, so one
//! sender thread and one receiver thread run concurrently without blocking
//! each other. Several senders are serialized (each message is atomic with
//! respect to other `send` calls); several receivers likewise. Dropping the
//! `Channel` closes both handles, which the peer sees as EOF.

// Not wired into the browser yet.
#![allow(dead_code)]

use std::io;
use std::mem;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};

/// Largest accepted payload (64 MiB).
pub const MAX_PAYLOAD: usize = 64 * 1024 * 1024;
/// Most file descriptors carried by one message.
pub const MAX_FDS: usize = 8;
const HEADER_LEN: usize = 5;

#[cfg(any(target_os = "linux", target_os = "android"))]
const SEND_FLAGS: libc::c_int = libc::MSG_NOSIGNAL;
#[cfg(not(any(target_os = "linux", target_os = "android")))]
const SEND_FLAGS: libc::c_int = 0;

#[cfg(any(target_os = "linux", target_os = "android"))]
const RECV_FLAGS: libc::c_int = libc::MSG_CMSG_CLOEXEC;
#[cfg(not(any(target_os = "linux", target_os = "android")))]
const RECV_FLAGS: libc::c_int = 0;

/// One received message.
#[derive(Debug)]
pub struct Message {
    pub kind: u8,
    pub payload: Vec<u8>,
    pub fds: Vec<OwnedFd>,
}

pub struct Channel {
    send: UnixStream,
    sending: Mutex<()>,
    recv: Mutex<UnixStream>,
    /// Bytes of the largest message that came whole.
    largest: AtomicUsize,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn invalid(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

impl Channel {
    /// Wraps a connected stream socket.
    pub fn from_stream(stream: UnixStream) -> io::Result<Channel> {
        no_sigpipe(&stream)?;
        let recv = stream.try_clone()?;
        Ok(Channel { send: stream, sending: Mutex::new(()), recv: Mutex::new(recv), largest: AtomicUsize::new(0) })
    }

    /// Wraps a socket descriptor (for example the inherited child end).
    pub fn from_owned_fd(fd: OwnedFd) -> io::Result<Channel> {
        Channel::from_stream(UnixStream::from(fd))
    }

    /// Two connected channels.
    pub fn pair() -> io::Result<(Channel, Channel)> {
        let (a, b) = UnixStream::pair()?;
        Ok((Channel::from_stream(a)?, Channel::from_stream(b)?))
    }

    /// A channel for the parent and the raw child end to hand to
    /// [`super::child::spawn_with_channel`].
    pub fn pair_for_child() -> io::Result<(Channel, OwnedFd)> {
        let (browser, renderer) = UnixStream::pair()?;
        #[cfg(target_os = "macos")]
        tune_pixel_stream(&browser, &renderer);
        Ok((Channel::from_stream(browser)?, OwnedFd::from(renderer)))
    }

    /// Shuts the socket down in both directions: a thread blocked in `recv`
    /// returns `Ok(None)` and the peer sees EOF.
    pub fn shutdown(&self) {
        // A service may never read Hello. Cancellation must not wait on
        // a writer blocked in sendmsg with a full socket.
        let _ = self.send.shutdown(std::net::Shutdown::Both);
    }

    /// Sends one message. `fds` (at most [`MAX_FDS`]) are duplicated into the
    /// peer by the kernel.
    pub fn send(&self, kind: u8, payload: &[u8], fds: &[BorrowedFd<'_>]) -> io::Result<()> {
        if payload.len() > MAX_PAYLOAD {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "payload too large"));
        }
        if fds.len() > MAX_FDS {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "too many fds"));
        }
        let mut header = [0u8; HEADER_LEN];
        header[..4].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        header[4] = kind;
        let _guard = lock(&self.sending);
        let fd = self.send.as_raw_fd();
        let total = HEADER_LEN + payload.len();

        // First call: header + payload in one sendmsg, descriptors attached.
        let mut iov = [
            libc::iovec { iov_base: header.as_ptr() as *mut libc::c_void, iov_len: HEADER_LEN },
            libc::iovec {
                iov_base: payload.as_ptr() as *mut libc::c_void,
                iov_len: payload.len(),
            },
        ];
        // 8 fds * 4 bytes needs 48 bytes of cmsg space on both platforms; u64
        // elements give the alignment cmsghdr needs.
        let mut control = [0u64; 16];
        // SAFETY: zeroed msghdr is a valid "empty" value; fields set below.
        let mut msg: libc::msghdr = unsafe { mem::zeroed() };
        msg.msg_iov = iov.as_mut_ptr();
        msg.msg_iovlen = 2 as _;
        if !fds.is_empty() {
            let data_len = (fds.len() * mem::size_of::<RawFd>()) as libc::c_uint;
            // SAFETY: CMSG_* only compute sizes; control is large enough for
            // MAX_FDS descriptors and suitably aligned.
            unsafe {
                let space = libc::CMSG_SPACE(data_len) as usize;
                debug_assert!(space <= mem::size_of_val(&control));
                msg.msg_control = control.as_mut_ptr() as *mut libc::c_void;
                msg.msg_controllen = space as _;
                let cmsg = libc::CMSG_FIRSTHDR(&msg);
                (*cmsg).cmsg_level = libc::SOL_SOCKET;
                (*cmsg).cmsg_type = libc::SCM_RIGHTS;
                (*cmsg).cmsg_len = libc::CMSG_LEN(data_len) as _;
                let data = libc::CMSG_DATA(cmsg) as *mut RawFd;
                for (i, f) in fds.iter().enumerate() {
                    std::ptr::write_unaligned(data.add(i), f.as_raw_fd());
                }
            }
        }
        let sent = loop {
            // SAFETY: msg points at live iovecs/control buffers for the call.
            let n = unsafe { libc::sendmsg(fd, &msg, SEND_FLAGS) };
            if n >= 0 {
                break n as usize;
            }
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::Interrupted {
                return Err(e);
            }
        };
        if sent == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        // Partial write: finish with plain sends (descriptors already went
        // with the first byte).
        let mut off = sent;
        if off < HEADER_LEN {
            send_all(fd, &header[off..])?;
            off = HEADER_LEN;
        }
        if off < total {
            send_all(fd, &payload[off - HEADER_LEN..])?;
        }
        Ok(())
    }

    /// Receives one message; `Ok(None)` on clean EOF at a message boundary.
    /// EOF inside a message, an oversized length, or truncated ancillary data
    /// is an error.
    pub fn recv(&self) -> io::Result<Option<Message>> {
        let guard = lock(&self.recv);
        let fd = guard.as_raw_fd();
        let mut header = [0u8; HEADER_LEN];
        let mut got = 0;
        let mut fds: Vec<OwnedFd> = Vec::new();
        while got < HEADER_LEN {
            let n = recvmsg_into(fd, &mut header[got..], &mut fds)?;
            if n == 0 {
                if got == 0 {
                    return Ok(None);
                }
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            got += n;
        }
        let len = u32::from_le_bytes([header[0], header[1], header[2], header[3]]) as usize;
        if len > MAX_PAYLOAD {
            return Err(invalid("announced payload exceeds the limit"));
        }
        let kind = header[4];
        #[cfg(target_os = "macos")]
        if kind == super::protocol::KIND_PIXEL_CHUNK && len > super::protocol::MAX_PIXEL_MESSAGE {
            return Err(invalid("pixel chunk exceeds the image message limit"));
        }
        // Grow with the data that really arrives: a hostile length that is
        // within the cap but never delivered must not pin 64 MiB.
        let mut payload: Vec<u8> = Vec::with_capacity(len.min(1 << 20));
        while payload.len() < len {
            let have = payload.len();
            let want = (len - have).min(1 << 20);
            // Doubled step by step, each large message leaves five blocks behind. Room in one block,
            // but only for about what the peer sent whole before, never for what it announces.
            let room = room_for(len, self.largest.load(Ordering::Relaxed));
            if have > 0 && payload.capacity() < room { payload.reserve_exact(room - have); }
            payload.resize(have + want, 0);
            let mut filled = 0;
            while filled < want {
                match recv_some(fd, &mut payload[have + filled..have + want]) {
                    Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                    Ok(n) => filled += n,
                    Err(e) => return Err(e),
                }
            }
        }
        self.largest.fetch_max(len, Ordering::Relaxed);
        Ok(Some(Message { kind, payload, fds }))
    }
}

/// Bytes worth reserving for a message of `len` when the largest received whole had `largest`:
/// those and an eighth more (the next frame is seldom of the same size).
fn room_for(len: usize, largest: usize) -> usize {
    len.min(largest + largest / 8)
}

/// Darwin's default local stream buffers can be smaller than one pixel
/// fragment. Give the renderer-to-browser direction space for several
/// fragments so a single send need not wake the reader repeatedly.
#[cfg(target_os = "macos")]
fn tune_pixel_stream(browser: &UnixStream, renderer: &UnixStream) {
    let size: libc::c_int = (4 * super::pixel_chunks::MAX_CHUNK) as libc::c_int;
    for (socket, option) in [(browser, libc::SO_RCVBUF), (renderer, libc::SO_SNDBUF)] {
        // SAFETY: socket is live and size is a c_int with the stated length.
        // Tuning is optional. A smaller system limit still supports the wire format.
        unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                option,
                std::ptr::addr_of!(size).cast(),
                mem::size_of_val(&size) as libc::socklen_t,
            );
        }
    }
}

fn send_all(fd: RawFd, mut buf: &[u8]) -> io::Result<()> {
    while !buf.is_empty() {
        // SAFETY: buf is a valid readable slice.
        let n = unsafe { libc::send(fd, buf.as_ptr() as *const libc::c_void, buf.len(), SEND_FLAGS) };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        buf = &buf[n as usize..];
    }
    Ok(())
}

fn recv_some(fd: RawFd, buf: &mut [u8]) -> io::Result<usize> {
    loop {
        // SAFETY: buf is a valid writable slice.
        let n = unsafe { libc::recv(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len(), 0) };
        if n >= 0 {
            return Ok(n as usize);
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

/// A dead peer must give EPIPE, not SIGPIPE (Linux uses MSG_NOSIGNAL per call).
pub(super) fn no_sigpipe(stream: &UnixStream) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        let one: libc::c_int = 1;
        // SAFETY: valid fd and a pointer to a c_int of the stated size.
        let r = unsafe {
            libc::setsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_NOSIGPIPE,
                &one as *const _ as *const libc::c_void,
                mem::size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        if r != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = stream;
    Ok(())
}

/// Sends what fits of `first` and then `rest` without waiting (`WouldBlock`:
/// nothing did), with a descriptor on the first byte if given.
pub(super) fn send_now(stream: &UnixStream, first: &[u8], rest: &[u8], fd: Option<BorrowedFd<'_>>) -> io::Result<usize> {
    let mut iov = [
        libc::iovec { iov_base: first.as_ptr() as *mut libc::c_void, iov_len: first.len() },
        libc::iovec { iov_base: rest.as_ptr() as *mut libc::c_void, iov_len: rest.len() },
    ];
    let mut control = [0u64; 4];
    // SAFETY: zeroed msghdr is a valid "empty" value; fields set below.
    let mut msg: libc::msghdr = unsafe { mem::zeroed() };
    msg.msg_iov = iov.as_mut_ptr();
    msg.msg_iovlen = 2 as _;
    if let Some(fd) = fd {
        let data_len = mem::size_of::<RawFd>() as libc::c_uint;
        // SAFETY: CMSG_* compute sizes and places inside `control`, which is
        // aligned and larger than one descriptor needs on every platform.
        unsafe {
            let space = libc::CMSG_SPACE(data_len) as usize;
            debug_assert!(space <= mem::size_of_val(&control));
            msg.msg_control = control.as_mut_ptr() as *mut libc::c_void;
            msg.msg_controllen = space as _;
            let cmsg = libc::CMSG_FIRSTHDR(&msg);
            (*cmsg).cmsg_level = libc::SOL_SOCKET;
            (*cmsg).cmsg_type = libc::SCM_RIGHTS;
            (*cmsg).cmsg_len = libc::CMSG_LEN(data_len) as _;
            std::ptr::write_unaligned(libc::CMSG_DATA(cmsg) as *mut RawFd, fd.as_raw_fd());
        }
    }
    loop {
        // SAFETY: msg points at live buffers for the duration of the call.
        let n = unsafe { libc::sendmsg(stream.as_raw_fd(), &msg, SEND_FLAGS | libc::MSG_DONTWAIT) };
        if n >= 0 {
            return Ok(n as usize);
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

/// Reads what is there into `buf` without waiting (`WouldBlock`: nothing),
/// with the descriptors that came with it.
pub(super) fn recv_now(stream: &UnixStream, buf: &mut [u8], fds: &mut Vec<OwnedFd>) -> io::Result<usize> {
    recvmsg_with(stream.as_raw_fd(), buf, fds, RECV_FLAGS | libc::MSG_DONTWAIT)
}

fn recvmsg_into(fd: RawFd, buf: &mut [u8], fds: &mut Vec<OwnedFd>) -> io::Result<usize> {
    recvmsg_with(fd, buf, fds, RECV_FLAGS)
}

/// `recvmsg` into `buf`, appending received descriptors to `fds` (extras
/// beyond [`MAX_FDS`] are closed). Truncated ancillary data is an error; the
/// descriptors that did arrive are closed when `fds` is dropped.
fn recvmsg_with(fd: RawFd, buf: &mut [u8], fds: &mut Vec<OwnedFd>, flags: libc::c_int) -> io::Result<usize> {
    let mut control = [0u64; 16];
    let mut iov = libc::iovec { iov_base: buf.as_mut_ptr() as *mut libc::c_void, iov_len: buf.len() };
    // SAFETY: zeroed msghdr is valid; fields set below.
    let mut msg: libc::msghdr = unsafe { mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1 as _;
    msg.msg_control = control.as_mut_ptr() as *mut libc::c_void;
    // SAFETY: CMSG_SPACE only computes a size.
    msg.msg_controllen = unsafe { libc::CMSG_SPACE((MAX_FDS * mem::size_of::<RawFd>()) as libc::c_uint) } as _;
    let n = loop {
        // SAFETY: msg points at live buffers for the duration of the call.
        let n = unsafe { libc::recvmsg(fd, &mut msg, flags) };
        if n >= 0 {
            break n as usize;
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    };
    // Take ownership of every descriptor first so none leaks on an error path.
    // SAFETY: the kernel filled control/msg_controllen; we walk it with the
    // CMSG macros and only read within each header's stated length.
    unsafe {
        let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
        while !cmsg.is_null() {
            if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                let data_len = (*cmsg).cmsg_len as usize - libc::CMSG_LEN(0) as usize;
                let count = data_len / mem::size_of::<RawFd>();
                let data = libc::CMSG_DATA(cmsg) as *const RawFd;
                for i in 0..count {
                    let raw = std::ptr::read_unaligned(data.add(i));
                    let owned = OwnedFd::from_raw_fd(raw);
                    #[cfg(not(any(target_os = "linux", target_os = "android")))]
                    {
                        libc::fcntl(raw, libc::F_SETFD, libc::FD_CLOEXEC);
                    }
                    if fds.len() < MAX_FDS {
                        fds.push(owned);
                    } // else: dropped, which closes it
                }
            }
            cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
        }
    }
    if msg.msg_flags & libc::MSG_CTRUNC != 0 {
        return Err(invalid("ancillary data truncated"));
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn pattern(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i.wrapping_mul(31) >> 3) as u8).collect()
    }

    #[test]
    fn round_trip_sizes() {
        use super::super::protocol::{KIND_TO_BROWSER, KIND_TO_RENDERER};
        let (a, b) = Channel::pair().unwrap();
        // 9 MiB exceeds the socket buffer. Use an ordinary message for
        // this transfer because pixel chunks have a smaller size limit.
        let cases = [(KIND_TO_RENDERER, 0), (KIND_TO_BROWSER, 17), (KIND_TO_BROWSER, 9 * 1024 * 1024)];
        let t = std::thread::spawn(move || {
            for (kind, len) in cases {
                a.send(kind, &pattern(len), &[]).unwrap();
            }
            a
        });
        for (kind, len) in cases {
            let m = b.recv().unwrap().unwrap();
            assert_eq!(m.kind, kind);
            assert_eq!(m.payload, pattern(len));
            assert!(m.fds.is_empty());
        }
        drop(t.join().unwrap());
        assert!(b.recv().unwrap().is_none());
    }

    /// The announced length alone reserves nothing: only what came whole before counts.
    #[test]
    fn a_large_message_after_another_is_read_into_one_block() {
        assert_eq!(room_for(MAX_PAYLOAD, 0), 0);
        assert_eq!(room_for(MAX_PAYLOAD, 8 << 20), 9 << 20);
        assert_eq!(room_for(3 << 20, 8 << 20), 3 << 20);
        let (a, b) = Channel::pair().unwrap();
        let first = 9 * 1024 * 1024 + 5;
        let lens = [first, first + 70_000, 17, first - 70_000];
        let t = std::thread::spawn(move || {
            for len in lens { a.send(super::super::protocol::KIND_TO_BROWSER, &pattern(len), &[]).unwrap(); }
        });
        for (i, len) in lens.into_iter().enumerate() {
            let m = b.recv().unwrap().unwrap();
            assert!(m.payload == pattern(len));
            if i > 0 { assert!(m.payload.capacity() <= len.max(1 << 20), "{len} bytes in a block of {}", m.payload.capacity()); }
        }
        t.join().unwrap();
        assert_eq!(b.largest.load(Ordering::Relaxed), first + 70_000);
    }

    #[test]
    fn many_messages_two_threads() {
        let (a, b) = Channel::pair().unwrap();
        let t = std::thread::spawn(move || {
            for i in 0..5000u32 {
                a.send((i % 251) as u8, &i.to_le_bytes().repeat((i % 40) as usize), &[]).unwrap();
            }
        });
        for i in 0..5000u32 {
            let m = b.recv().unwrap().unwrap();
            assert_eq!(m.kind, (i % 251) as u8);
            assert_eq!(m.payload, i.to_le_bytes().repeat((i % 40) as usize));
        }
        t.join().unwrap();
        assert!(b.recv().unwrap().is_none());
    }

    #[test]
    fn full_duplex_concurrent() {
        let (a, b) = Channel::pair().unwrap();
        let a = std::sync::Arc::new(a);
        let b = std::sync::Arc::new(b);
        let mut hs = Vec::new();
        for ch in [a.clone(), b.clone()] {
            let s = ch.clone();
            hs.push(std::thread::spawn(move || {
                for i in 0..200u32 {
                    s.send(1, &pattern(100_000 + i as usize), &[]).unwrap();
                }
            }));
            hs.push(std::thread::spawn(move || {
                for i in 0..200u32 {
                    assert_eq!(ch.recv().unwrap().unwrap().payload.len(), 100_000 + i as usize);
                }
            }));
        }
        for h in hs {
            h.join().unwrap();
        }
    }

    fn raw_pair() -> (Channel, UnixStream) {
        let (a, b) = UnixStream::pair().unwrap();
        (Channel::from_stream(a).unwrap(), b)
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn pixel_message_limit_is_enforced_at_the_header() {
        use super::super::protocol::{KIND_PIXEL_CHUNK, MAX_PIXEL_MESSAGE};
        let (a, b) = Channel::pair().unwrap();
        let t = std::thread::spawn(move || a.send(KIND_PIXEL_CHUNK, &pattern(MAX_PIXEL_MESSAGE), &[]).unwrap());
        let msg = b.recv().unwrap().unwrap();
        assert_eq!(msg.kind, KIND_PIXEL_CHUNK);
        assert_eq!(msg.payload, pattern(MAX_PIXEL_MESSAGE));
        t.join().unwrap();

        let (ch, mut raw) = raw_pair();
        let mut header = ((MAX_PIXEL_MESSAGE + 1) as u32).to_le_bytes().to_vec();
        header.push(KIND_PIXEL_CHUNK);
        raw.write_all(&header).unwrap();
        drop(raw);
        assert_eq!(ch.recv().unwrap_err().kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn hostile_length_is_an_error() {
        let (ch, mut raw) = raw_pair();
        let mut h = ((MAX_PAYLOAD as u32) + 1).to_le_bytes().to_vec();
        h.push(9);
        raw.write_all(&h).unwrap();
        assert!(ch.recv().is_err());
        let (ch, mut raw) = raw_pair();
        raw.write_all(&[0xff, 0xff, 0xff, 0xff, 1]).unwrap();
        assert!(ch.recv().is_err());
    }

    #[test]
    fn truncated_stream_is_an_error() {
        // Peer closes mid-payload.
        let (ch, mut raw) = raw_pair();
        let mut h = 100u32.to_le_bytes().to_vec();
        h.push(1);
        h.extend_from_slice(&[7; 10]);
        raw.write_all(&h).unwrap();
        drop(raw);
        assert!(ch.recv().is_err());
        // Peer closes mid-header.
        let (ch, mut raw) = raw_pair();
        raw.write_all(&[1, 0, 0]).unwrap();
        drop(raw);
        assert!(ch.recv().is_err());
    }

    #[test]
    fn clean_eof_is_none() {
        let (ch, raw) = raw_pair();
        drop(raw);
        assert!(ch.recv().unwrap().is_none());
    }

    #[test]
    fn send_limits() {
        let (a, _b) = Channel::pair().unwrap();
        let f = std::fs::File::open("/dev/null").unwrap();
        let many: Vec<BorrowedFd> = (0..MAX_FDS + 1).map(|_| std::os::fd::AsFd::as_fd(&f)).collect();
        assert!(a.send(1, b"x", &many).is_err());
        let big = vec![0u8; MAX_PAYLOAD + 1];
        assert!(a.send(1, &big, &[]).is_err());
    }

    #[test]
    fn shutdown_does_not_wait_for_the_writer() {
        use std::sync::{mpsc, Arc};
        use std::time::Duration;
        let (a, b) = Channel::pair().unwrap();
        let a = Arc::new(a);
        // Model the writer inside sendmsg when the service has never read
        // Hello. No timing assumption about the OS socket buffer is needed.
        let writer = lock(&a.sending);
        let (sent, done) = mpsc::channel();
        let cancel = a.clone();
        let thread = std::thread::spawn(move || {
            cancel.shutdown();
            let _ = sent.send(());
        });
        let result = done.recv_timeout(Duration::from_secs(3));
        drop(writer);
        thread.join().unwrap();
        result.unwrap();
        assert!(b.recv().unwrap().is_none());
    }

    #[test]
    fn dead_peer_gives_error_not_signal() {
        let (a, b) = Channel::pair().unwrap();
        // Shutdown affects the socket even if a parallel test has just
        // forked a child that still holds a copy of the peer descriptor.
        b.shutdown();
        drop(b);
        assert_eq!(a.send(1, b"hello", &[]).unwrap_err().kind(), io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn fds_arrive_with_message() {
        use std::io::{Read, Seek, SeekFrom};
        let (a, b) = Channel::pair().unwrap();
        let path = std::env::temp_dir().join(format!("rh-ipc-fd-test-{}", std::process::id()));
        let mut f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        std::fs::remove_file(&path).unwrap();
        f.write_all(b"hello fd").unwrap();
        let g = std::fs::File::open("/dev/null").unwrap();
        use std::os::fd::AsFd;
        a.send(5, b"with fds", &[f.as_fd(), g.as_fd()]).unwrap();
        let m = b.recv().unwrap().unwrap();
        assert_eq!(m.fds.len(), 2);
        let mut f2 = std::fs::File::from(m.fds.into_iter().next().unwrap());
        f2.seek(SeekFrom::Start(0)).unwrap();
        let mut s = String::new();
        f2.read_to_string(&mut s).unwrap();
        assert_eq!(s, "hello fd");
    }
}
