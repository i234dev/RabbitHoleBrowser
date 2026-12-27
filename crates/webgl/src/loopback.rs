//! A connection between a client and a service in one process, over a Unix
//! socket pair, for tests and for replaying traces.
//!
//! A message is its length, a block number (0: none) and its bytes. Blocks
//! stay in memory both ends share and only their number travels, where the
//! application passes a descriptor: the pixels are written and read the same
//! number of times.
use crate::messages::Block;
#[cfg(unix)]
pub use socket::{pair, Loopback};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug)]
struct Memory(Mutex<Vec<u8>>);
impl Block for Memory {
    fn len(&self) -> usize {
        lock(&self.0).len()
    }
    fn write(&self, data: &[u8]) -> bool {
        lock(&self.0).get_mut(..data.len()).map(|to| to.copy_from_slice(data)).is_some()
    }
    fn read(&self, to: &mut [u8]) -> bool {
        lock(&self.0).get(..to.len()).map(|from| to.copy_from_slice(from)).is_some()
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// A block no larger than the largest picture.
pub(crate) fn memory(len: usize) -> Option<Arc<dyn Block>> {
    if len > crate::MAX_PIXELS * 4 {
        return None;
    }
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len).ok()?;
    bytes.resize(len, 0);
    Some(Arc::new(Memory(Mutex::new(bytes))))
}

#[cfg(unix)]
mod socket {
    use super::{lock, memory};
    use crate::messages::{Block, Received, Transport, TransportError, HALF_SENT};
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    /// The blocks the two ends have told each other of. A context makes a new one
    /// only when its size changes, so this does not grow with the frames.
    type Blocks = Arc<Mutex<Vec<Arc<dyn Block>>>>;

    /// One end.
    #[derive(Debug)]
    pub struct Loopback {
        stream: UnixStream,
        blocks: Blocks,
        read: Vec<u8>,
    }

    /// The two ends of a connection.
    pub fn pair() -> std::io::Result<(Loopback, Loopback)> {
        let (a, b) = UnixStream::pair()?;
        let blocks = Blocks::default();
        Ok((Loopback { stream: a, blocks: blocks.clone(), read: Vec::new() }, Loopback { stream: b, blocks, read: Vec::new() }))
    }

    fn error(e: std::io::Error) -> TransportError {
        match e.kind() {
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => TransportError::Timeout,
            _ => TransportError::Closed,
        }
    }

    fn left(deadline: Instant) -> Duration {
        deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(1))
    }

    impl Transport for Loopback {
        fn send(&mut self, message: &[u8], block: Option<&Arc<dyn Block>>, deadline: Instant) -> Result<(), TransportError> {
            let number = block.map_or(0, |b| {
                let mut all = lock(&self.blocks);
                all.push(b.clone());
                all.len() as u32
            });
            let mut data = Vec::with_capacity(8 + message.len());
            data.extend_from_slice(&(message.len() as u32).to_le_bytes());
            data.extend_from_slice(&number.to_le_bytes());
            data.extend_from_slice(message);
            self.stream.set_nonblocking(false).map_err(error)?;
            let mut sent = 0;
            let mut deadline = deadline;
            while sent < data.len() {
                self.stream.set_write_timeout(Some(left(deadline))).map_err(error)?;
                match self.stream.write(&data[sent..]) {
                    Ok(n) if n > 0 => {
                        if sent == 0 {
                            deadline = Instant::now() + HALF_SENT;
                        }
                        sent += n;
                    }
                    other => {
                        let failure = other.err().map_or(TransportError::Closed, error);
                        // Nothing gone: the message can be sent again.
                        if sent == 0 {
                            return Err(failure);
                        }
                        // Half a message under way: go on while there is time.
                        if failure != TransportError::Timeout || Instant::now() >= deadline {
                            self.shut_down();
                            return Err(TransportError::Closed);
                        }
                    }
                }
            }
            Ok(())
        }

        fn receive(&mut self, limit: usize, deadline: Option<Instant>) -> Result<Received, TransportError> {
            loop {
                let mut wanted = 8;
                if let Some(head) = self.read.get(..8) {
                    let word = |at: usize| u32::from_le_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]) as usize;
                    let (len, number) = (word(0), word(4));
                    if len > limit {
                        return Err(TransportError::Malformed);
                    }
                    wanted = 8 + len;
                    if self.read.len() >= wanted {
                        let rest = self.read.split_off(wanted);
                        let mut bytes = std::mem::replace(&mut self.read, rest);
                        bytes.drain(..8);
                        let block = number.checked_sub(1).and_then(|i| lock(&self.blocks).get(i).cloned());
                        return Ok(Received { bytes, block });
                    }
                }
                let poll = deadline.is_some_and(|at| at <= Instant::now());
                self.stream.set_nonblocking(poll).map_err(error)?;
                if !poll {
                    self.stream.set_read_timeout(deadline.map(left)).map_err(error)?;
                }
                let start = self.read.len();
                self.read.resize(start + (wanted - start).clamp(64 * 1024, 4 * 1024 * 1024), 0);
                let got = self.stream.read(&mut self.read[start..]);
                self.read.truncate(start + *got.as_ref().unwrap_or(&0));
                if got.map_err(error)? == 0 {
                    return Err(TransportError::Closed);
                }
            }
        }

        fn create_block(&mut self, len: usize) -> Option<Arc<dyn Block>> {
            memory(len)
        }

        fn shut_down(&mut self) {
            let _ = self.stream.shutdown(std::net::Shutdown::Both);
        }
    }
}
