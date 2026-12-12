//! One local, byte-mode, duplex pipe per renderer. The browser opens both
//! endpoints before spawning. Only the client endpoint passes to the child.
//! Frames carry a little-endian u32 length, kind byte, little-endian u64
//! receiver-local handle (zero for none), then the protocol payload.
//!
//! Only the browser can issue grants. Never interpret a renderer-controlled
//! integer as a handle in the browser, even to close it on a malformed frame.

use std::io;
use std::os::windows::io::{AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use windows_sys::Win32::{
    Foundation::{
        DuplicateHandle, DUPLICATE_SAME_ACCESS, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_OPERATION_ABORTED,
        ERROR_PIPE_NOT_CONNECTED, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
    },
    Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG},
    Storage::FileSystem::{
        CreateFileW, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
        SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
    },
    System::{
        Pipes::{CreateNamedPipeW, GetNamedPipeClientProcessId, GetNamedPipeInfo, PIPE_REJECT_REMOTE_CLIENTS, PIPE_SERVER_END},
        Threading::{CreateEventW, GetCurrentProcess, GetCurrentProcessId, ResetEvent},
        IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
    },
};

pub const MAX_PAYLOAD: usize = 64 * 1024 * 1024;
const HEADER: usize = 13;

#[derive(Debug)]
pub struct Message {
    pub kind: u8,
    pub payload: Vec<u8>,
    pub fds: Vec<OwnedHandle>,
}

enum Side {
    Browser(OnceLock<OwnedHandle>),
    Renderer,
}

pub struct Channel {
    side: Side,
    pipe: Mutex<Option<Arc<OwnedHandle>>>,
    // One outstanding operation per direction. Hold each lock for a whole
    // frame to serialize senders while allowing concurrent reads and writes.
    reader: Mutex<OwnedHandle>,
    writer: Mutex<OwnedHandle>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn event() -> io::Result<OwnedHandle> {
    // SAFETY: unnamed manual-reset event, non-inheritable by default.
    let raw = unsafe { CreateEventW(null(), 1, 0, null()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: freshly created event, transferred exactly once.
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}

impl Channel {
    fn new(pipe: OwnedHandle, side: Side) -> io::Result<Self> {
        Ok(Self { side, pipe: Mutex::new(Some(Arc::new(pipe))), reader: Mutex::new(event()?), writer: Mutex::new(event()?) })
    }

    #[cfg(test)]
    pub fn pair() -> io::Result<(Self, Self)> {
        let (browser, end) = Self::pair_for_child()?;
        // SAFETY: this test is both endpoints, the browser is trusted.
        Ok((browser, unsafe { Self::from_owned_handle(end)? }))
    }

    pub fn pair_for_child() -> io::Result<(Self, OwnedHandle)> {
        let mut nonce = [0; 16];
        // SAFETY: system RNG with a writable 16-byte output.
        if unsafe { BCryptGenRandom(null_mut(), nonce.as_mut_ptr(), 16, BCRYPT_USE_SYSTEM_PREFERRED_RNG) } < 0 {
            return Err(io::Error::other("pipe nonce unavailable"));
        }
        let name: Vec<_> = format!(r"\\.\pipe\RabbitHole-{:032x}", u128::from_le_bytes(nonce)).encode_utf16().chain([0]).collect();
        // SAFETY: live NUL-terminated name, default security, single instance.
        let server = unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_REJECT_REMOTE_CLIENTS,
                1,
                256 * 1024,
                256 * 1024,
                0,
                null(),
            )
        };
        if server == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: unique server endpoint from the successful call.
        let server = unsafe { OwnedHandle::from_raw_handle(server) };
        // SAFETY: the single instance remains open. CreateFile connects to it
        // synchronously before any I/O or transfer of the client handle.
        let client = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                null_mut(),
            )
        };
        if client == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: unique client endpoint from the successful call.
        let client = unsafe { OwnedHandle::from_raw_handle(client) };
        let mut pid = 0;
        // SAFETY: server is live and pid is a valid output.
        if unsafe { GetNamedPipeClientProcessId(server.as_raw_handle(), &mut pid) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if pid != unsafe { GetCurrentProcessId() } {
            return Err(invalid("unexpected pipe client"));
        }
        Ok((Self::new(server, Side::Browser(OnceLock::new()))?, client))
    }

    /// # Safety
    /// The inherited client must be connected exclusively to the trusted
    /// browser, which transfers ownership of freshly duplicated handles.
    pub unsafe fn from_owned_handle(handle: OwnedHandle) -> io::Result<Self> {
        let mut flags = 0;
        // SAFETY: live handle and writable output for the endpoint flags.
        if unsafe { GetNamedPipeInfo(handle.as_raw_handle(), &mut flags, null_mut(), null_mut(), null_mut()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if flags & PIPE_SERVER_END != 0 {
            return Err(invalid("expected pipe client"));
        }
        Self::new(handle, Side::Renderer)
    }

    /// Bind grants to the actual spawned process object, never to a PID.
    pub fn set_child(&self, handle: BorrowedHandle<'_>) -> io::Result<()> {
        let Side::Browser(child) = &self.side else {
            return Err(io::ErrorKind::PermissionDenied.into());
        };
        child.set(handle.try_clone_to_owned()?).map_err(|_| io::ErrorKind::AlreadyExists.into())
    }

    pub fn shutdown(&self) {
        // Submission holds this same lock until the operation is pending or
        // complete. No new operation can race in after cancellation.
        if let Some(pipe) = lock(&self.pipe).take() {
            // SAFETY: each pending call retains the pipe, buffer, event and
            // OVERLAPPED until GetOverlappedResult returns, even on cancellation.
            unsafe {
                CancelIoEx(pipe.as_raw_handle(), null());
            }
        }
    }

    fn transfer(&self, event: &OwnedHandle, operation: Operation<'_>) -> io::Result<usize> {
        let state = lock(&self.pipe);
        let pipe = state.as_ref().ok_or(io::ErrorKind::BrokenPipe)?.clone();
        let raw = pipe.as_raw_handle();
        let mut request = OVERLAPPED { hEvent: event.as_raw_handle(), ..Default::default() };
        let mut count = 0;
        // SAFETY: one operation per event. The stack request and the caller's
        // buffer live until completion. All transfers are bounded by MAX_PAYLOAD.
        unsafe {
            if ResetEvent(request.hEvent) == 0 {
                return Err(io::Error::last_os_error());
            }
            let request_ptr = std::ptr::addr_of_mut!(request);
            let done = match operation {
                Operation::Read(buf) => ReadFile(raw, buf.as_mut_ptr(), buf.len() as u32, null_mut(), request_ptr),
                Operation::Write(buf) => WriteFile(raw, buf.as_ptr(), buf.len() as u32, null_mut(), request_ptr),
            };
            if done == 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
                    return Err(err);
                }
            }
            drop(state);
            if GetOverlappedResult(raw, request_ptr, &mut count, 1) == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(count as usize)
    }

    fn write_all(&self, event: &OwnedHandle, mut bytes: &[u8]) -> io::Result<()> {
        while !bytes.is_empty() {
            let count = self.transfer(event, Operation::Write(bytes))?;
            if count == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            bytes = &bytes[count..];
        }
        Ok(())
    }

    fn grant(&self, source: BorrowedHandle<'_>) -> io::Result<u64> {
        let Side::Browser(child) = &self.side else {
            return Err(io::ErrorKind::PermissionDenied.into());
        };
        let child = child.get().ok_or(io::ErrorKind::NotConnected)?;
        let mut target: HANDLE = null_mut();
        // SAFETY: source and process are live. The copy is non-inheritable
        // and belongs exclusively to the child. Never close its numeric value
        // from the browser, even after a failed write: it may have been reused.
        if unsafe {
            DuplicateHandle(GetCurrentProcess(), source.as_raw_handle(), child.as_raw_handle(), &mut target, 0, 0, DUPLICATE_SAME_ACCESS)
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(target as usize as u64)
    }

    pub fn send(&self, kind: u8, payload: &[u8], fds: &[BorrowedHandle<'_>]) -> io::Result<()> {
        if payload.len() > MAX_PAYLOAD || fds.len() > 1 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let event = lock(&self.writer);
        if lock(&self.pipe).is_none() {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        let mut header = [0; HEADER];
        header[..4].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        header[4] = kind;
        let result = (|| {
            if let Some(&source) = fds.first() {
                header[5..].copy_from_slice(&self.grant(source)?.to_le_bytes());
            }
            self.write_all(&event, &header)?;
            self.write_all(&event, payload)
        })();
        if result.is_err() {
            // A partial frame is fatal. Trigger the host's normal process
            // teardown, reclaiming any unreceived grant at renderer exit.
            self.shutdown();
        }
        result
    }

    fn read_exact(&self, event: &OwnedHandle, mut bytes: &mut [u8]) -> io::Result<bool> {
        let mut started = false;
        while !bytes.is_empty() {
            let count = match self.transfer(event, Operation::Read(bytes)) {
                Ok(n) => n,
                Err(e)
                    if e.kind() == io::ErrorKind::BrokenPipe
                        || matches!(
                            e.raw_os_error().map(|n| n as u32),
                            Some(ERROR_OPERATION_ABORTED | ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED | ERROR_NO_DATA)
                        ) =>
                {
                    0
                }
                Err(e) => return Err(e),
            };
            if count == 0 {
                if started {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                return Ok(false);
            }
            started = true;
            bytes = &mut bytes[count..];
        }
        Ok(true)
    }

    pub fn recv(&self) -> io::Result<Option<Message>> {
        let event = lock(&self.reader);
        let result = self.read_frame(&event);
        if !matches!(result, Ok(Some(_))) {
            self.shutdown();
        }
        result
    }

    fn read_frame(&self, event: &OwnedHandle) -> io::Result<Option<Message>> {
        let mut header = [0; HEADER];
        if !self.read_exact(event, &mut header)? {
            return Ok(None);
        }
        let mut fds = Vec::new();
        let value = u64::from_le_bytes(header[5..].try_into().unwrap());
        if value != 0 {
            if !matches!(self.side, Side::Renderer) || value > isize::MAX as u64 {
                return Err(invalid("unexpected handle"));
            }
            // SAFETY: the renderer-only constructor requires a trusted browser.
            // Each grant represents one fresh DuplicateHandle into this process.
            fds.push(unsafe { OwnedHandle::from_raw_handle(value as usize as HANDLE) });
        }
        let len = u32::from_le_bytes(header[..4].try_into().unwrap()) as usize;
        if len > MAX_PAYLOAD {
            return Err(invalid("oversized pipe frame"));
        }
        // Grow with received bytes, not just the announced length.
        let mut payload = Vec::new();
        while payload.len() < len {
            let start = payload.len();
            payload.resize((start + (1 << 20)).min(len), 0);
            if !self.read_exact(event, &mut payload[start..])? {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
        }
        Ok(Some(Message { kind: header[4], payload, fds }))
    }
}

enum Operation<'a> {
    Read(&'a mut [u8]),
    Write(&'a [u8]),
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::io::AsHandle;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_DUP_HANDLE};

    #[test]
    fn large_messages_cross_simultaneously() {
        let (a, b) = Channel::pair().unwrap();
        thread::scope(|scope| {
            for (sender, receiver, byte) in [(&a, &b, 5), (&b, &a, 7)] {
                scope.spawn(move || sender.send(byte, &vec![byte; 2_000_000], &[]).unwrap());
                scope.spawn(move || {
                    let msg = receiver.recv().unwrap().unwrap();
                    assert_eq!(msg.kind, byte);
                    assert_eq!(msg.payload, vec![byte; 2_000_000]);
                    assert!(msg.fds.is_empty());
                });
            }
        });
    }

    #[test]
    fn shutdown_cancels_pending_read_and_closes_peer() {
        let (browser, renderer) = Channel::pair().unwrap();
        let browser = Arc::new(browser);
        let reader = browser.clone();
        let (tx, rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            tx.send(()).unwrap();
            assert!(reader.recv().unwrap().is_none());
            tx.send(()).unwrap();
        });
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        browser.shutdown();
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        worker.join().unwrap();
        assert!(renderer.recv().unwrap().is_none());
        assert!(browser.send(0, &[], &[]).is_err());
    }

    #[test]
    fn grants_are_one_way_and_transferred_once() {
        let (browser, renderer) = Channel::pair().unwrap();
        // SAFETY: request duplication rights to our own test process.
        let raw = unsafe { OpenProcess(PROCESS_DUP_HANDLE, 0, GetCurrentProcessId()) };
        assert!(!raw.is_null());
        // SAFETY: fresh process handle returned by OpenProcess.
        let process = unsafe { OwnedHandle::from_raw_handle(raw) };
        browser.set_child(process.as_handle()).unwrap();
        assert!(browser.set_child(process.as_handle()).is_err());
        assert!(renderer.set_child(process.as_handle()).is_err());
        let source = event().unwrap();
        browser.send(9, b"grant", &[source.as_handle()]).unwrap();
        let first = renderer.recv().unwrap().unwrap();
        assert_eq!(first.fds.len(), 1);
        assert_ne!(first.fds[0].as_raw_handle(), source.as_raw_handle());
        drop(source);
        assert!(first.fds[0].try_clone().is_ok());
        browser.send(9, &[], &[]).unwrap();
        assert!(renderer.recv().unwrap().unwrap().fds.is_empty());
        assert!(renderer.send(9, &[], &[first.fds[0].as_handle()]).is_err());
    }

    #[test]
    fn forged_handle_cannot_close_a_browser_object() {
        let (browser, renderer) = Channel::pair().unwrap();
        let protected = event().unwrap();
        let mut frame = [0; HEADER];
        frame[5..].copy_from_slice(&(protected.as_raw_handle() as usize as u64).to_le_bytes());
        renderer.write_all(&lock(&renderer.writer), &frame).unwrap();
        assert_eq!(browser.recv().unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert!(protected.try_clone().is_ok());
    }

    #[test]
    fn oversized_and_truncated_frames_fail_closed() {
        for len in [MAX_PAYLOAD + 1, 1] {
            let (browser, renderer) = Channel::pair().unwrap();
            let mut frame = [0; HEADER];
            frame[..4].copy_from_slice(&(len as u32).to_le_bytes());
            renderer.write_all(&lock(&renderer.writer), &frame).unwrap();
            renderer.shutdown();
            let expected = if len > MAX_PAYLOAD { io::ErrorKind::InvalidData } else { io::ErrorKind::UnexpectedEof };
            assert_eq!(browser.recv().unwrap_err().kind(), expected);
            assert!(browser.recv().unwrap().is_none());
        }
    }
}
