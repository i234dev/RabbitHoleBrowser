//! The commands of the modes driven over stdin (`mcp`, `agent`), one a line.

use std::io::{BufRead, BufReader, Read, Result};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, TryRecvError};
use std::time::Duration;

/// How long a command that arrives may wait for the work between commands.
const SLICE: Duration = Duration::from_millis(1);

/// Lines read on a thread of their own, so that work done between two
/// commands stops when the next one is there.
pub struct Commands(Receiver<Result<String>>);

impl Commands {
    pub fn read(input: impl Read + Send + 'static) -> std::result::Result<Commands, String> {
        let (tx, rx) = sync_channel(1);
        let run = move || {
            for line in BufReader::new(input).lines() {
                let failed = line.is_err();
                if tx.send(line).is_err() || failed {
                    return;
                }
            }
        };
        std::thread::Builder::new().name("commands".into()).spawn(run).map_err(|e| format!("cannot read commands: {e}"))?;
        Ok(Commands(rx))
    }

    /// The next command, or None at the end. While none is there, `work` is
    /// called with the time it may take until it returns false (nothing left).
    pub fn next(&self, mut work: impl FnMut(Duration) -> bool) -> Option<Result<String>> {
        loop {
            match self.0.try_recv() {
                Ok(line) => return Some(line),
                Err(TryRecvError::Disconnected) => return None,
                Err(TryRecvError::Empty) => {}
            }
            if work(SLICE) {
                continue;
            }
            // Nothing else comes back for memory that could not be returned yet.
            rabbithole_js::alloc::pool_return_tick(|_, _| {});
            let line = match rabbithole_js::alloc::pool_return_due() {
                Some(wait) => match self.0.recv_timeout(wait) {
                    Err(RecvTimeoutError::Timeout) => continue,
                    line => line.ok(),
                },
                None => self.0.recv().ok(),
            };
            return line;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_between_commands_stops_when_one_arrives() {
        let (reader, mut writer) = std::io::pipe().unwrap();
        let commands = Commands::read(reader).unwrap();
        std::io::Write::write_all(&mut writer, b"one\n").unwrap();
        // (Endless work: only a command ends it.)
        let mut slices = 0;
        let line = commands.next(|_| {
            slices += 1;
            std::thread::sleep(Duration::from_millis(1));
            true
        });
        assert_eq!(line.unwrap().unwrap(), "one");
        let line = commands.next(|_| {
            if slices < 1_000_000 {
                std::io::Write::write_all(&mut writer, b"two\n").unwrap();
                slices = 1_000_000;
            }
            true
        });
        assert_eq!(line.unwrap().unwrap(), "two");
        drop(writer);
        assert!(commands.next(|_| false).is_none());
    }
}
