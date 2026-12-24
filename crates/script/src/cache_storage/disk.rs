//! Versioned, checked snapshots of named caches. Detached cache records and
//! all Service Worker state are session-only.

use super::{CacheEntry, CacheStorageLimits, Data};
use rabbithole_net::storage_io::atomic_write;
use ring::digest::{Context, SHA256};
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::sync::Arc;

const MAGIC: &[u8; 8] = b"RHCACH01";
const CHECKSUM_BYTES: usize = 32;
const MAX_FILE_BYTES: usize = 256 * 1024 * 1024;

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

struct Output<W> {
    stream: W,
    room: usize,
    digest: Context,
}

impl<W: Write> Output<W> {
    fn bytes(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.room = self.room.checked_sub(bytes.len()).ok_or_else(|| invalid("Cache Storage snapshot exceeds the file size limit"))?;
        self.digest.update(bytes);
        self.stream.write_all(bytes)
    }

    fn number(&mut self, value: usize) -> io::Result<()> {
        self.bytes(&(value as u64).to_le_bytes())
    }

    fn blob(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.number(bytes.len())?;
        self.bytes(bytes)
    }
}

pub(super) fn write(path: &Path, data: &Data) -> io::Result<()> {
    atomic_write(path, |file| {
        let mut output = Output { stream: BufWriter::new(file), room: MAX_FILE_BYTES - CHECKSUM_BYTES, digest: Context::new(&SHA256) };
        output.bytes(MAGIC)?;
        for limit in [data.limits.max_total_bytes, data.limits.max_origin_bytes, data.limits.max_entries, data.limits.max_caches] {
            output.number(limit)?;
        }
        output.number(data.names.values().map(Vec::len).sum())?;
        for (origin, names) in &data.names {
            for (name, id) in names {
                let record = data.caches.get(id).expect("named cache exists");
                output.blob(origin.as_bytes())?;
                output.blob(name.as_bytes())?;
                output.number(record.entries.len())?;
                for entry in record.entries.values() {
                    output.blob(entry.key.as_bytes())?;
                    output.blob(entry.url.as_bytes())?;
                    output.blob(entry.meta.as_bytes())?;
                    output.blob(&entry.body)?;
                }
            }
        }
        output.stream.write_all(output.digest.finish().as_ref())?;
        output.stream.flush()
    })
}

struct Input<R> {
    stream: R,
    remaining: usize,
    digest: Context,
}

impl<R: Read> Input<R> {
    fn bytes(&mut self, buffer: &mut [u8]) -> io::Result<()> {
        self.remaining = self.remaining.checked_sub(buffer.len()).ok_or_else(|| invalid("Truncated Cache Storage snapshot"))?;
        self.stream.read_exact(buffer)?;
        self.digest.update(buffer);
        Ok(())
    }

    fn number(&mut self) -> io::Result<usize> {
        let mut bytes = [0; 8];
        self.bytes(&mut bytes)?;
        usize::try_from(u64::from_le_bytes(bytes)).map_err(|_| invalid("Cache Storage number exceeds the host range"))
    }

    fn blob(&mut self) -> io::Result<Vec<u8>> {
        let size = self.number()?;
        if size > self.remaining {
            return Err(invalid("Invalid Cache Storage record length"));
        }
        let mut bytes = vec![0; size];
        self.bytes(&mut bytes)?;
        Ok(bytes)
    }

    fn string(&mut self) -> io::Result<String> {
        String::from_utf8(self.blob()?).map_err(|_| invalid("Invalid Cache Storage UTF-8"))
    }

    fn finish(mut self) -> io::Result<()> {
        if self.remaining != 0 {
            return Err(invalid("Trailing data in Cache Storage snapshot"));
        }
        let mut checksum = [0; CHECKSUM_BYTES];
        self.stream.read_exact(&mut checksum)?;
        if self.digest.finish().as_ref() != checksum {
            return Err(invalid("Cache Storage snapshot checksum mismatch"));
        }
        Ok(())
    }
}

/// Whether this entry was saved by a version that lost the body of a cloned
/// response: a network response without a byte, though it may carry a body
/// and does not itself say that it is empty.
fn lost_its_body(entry: &CacheEntry) -> bool {
    if !entry.body.is_empty() { return false; }
    let Ok(meta) = serde_json::from_str::<serde_json::Value>(&entry.meta) else { return false };
    let response = &meta["response"];
    let headers = response["headers"].as_array().map(Vec::as_slice).unwrap_or_default();
    matches!(response["type"].as_str(), Some("basic" | "cors"))
        && response["url"].as_str().is_some_and(|url| !url.is_empty())
        && response["status"].as_u64().is_some_and(|status| (200..600).contains(&status) && !matches!(status, 204 | 205 | 304))
        && !headers.iter().any(|h| h[0].as_str().is_some_and(|n| n.eq_ignore_ascii_case("content-length")) && h[1].as_str().is_some_and(|v| v.trim() == "0"))
}

/// The snapshot at `path` and how many entries were left out. With `forget`,
/// an entry that lost its body counts as never stored, so that the page asks
/// the network again.
pub(super) fn read(path: &Path, forget: bool) -> io::Result<(Data, usize)> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok((Data::default(), 0)),
        Err(error) => return Err(error),
    };
    let size = usize::try_from(file.metadata()?.len()).map_err(|_| invalid("Cache Storage snapshot size exceeds the host range"))?;
    if !(CHECKSUM_BYTES..=MAX_FILE_BYTES).contains(&size) {
        return Err(invalid("Invalid Cache Storage snapshot size"));
    }
    let mut input = Input { stream: BufReader::new(file), remaining: size - CHECKSUM_BYTES, digest: Context::new(&SHA256) };
    let mut magic = [0; MAGIC.len()];
    input.bytes(&mut magic)?;
    if &magic != MAGIC {
        return Err(invalid("Unknown Cache Storage snapshot format"));
    }
    let limits = CacheStorageLimits {
        max_total_bytes: input.number()?, max_origin_bytes: input.number()?,
        max_entries: input.number()?, max_caches: input.number()?,
    };
    let named_caches = input.number()?;
    if named_caches > limits.max_caches || named_caches > input.remaining / 24 {
        return Err(invalid("Invalid Cache Storage named cache count"));
    }
    let mut data = Data { limits, ..Data::default() };
    let mut remaining_entries = limits.max_entries;
    let mut forgotten = 0;
    for _ in 0..named_caches {
        let origin = input.string()?;
        let name = input.string()?;
        if rabbithole_net::Url::parse_absolute(&origin).is_none_or(|url| !crate::service_worker::trustworthy(&url) || url.origin() != origin)
            || data.find(&origin, &name).is_some()
        {
            return Err(invalid("Invalid Cache Storage origin or duplicate name"));
        }
        let id = data.open(origin, name).map_err(|_| invalid("Cache Storage snapshot exceeds saved budgets"))?;
        let entry_count = input.number()?;
        if entry_count > remaining_entries || entry_count > input.remaining / 32 {
            return Err(invalid("Invalid Cache Storage entry count"));
        }
        remaining_entries -= entry_count;
        let record = Arc::make_mut(data.caches.get_mut(&id).expect("opened record"));
        for _ in 0..entry_count {
            let entry = CacheEntry { key: input.string()?, url: input.string()?, meta: input.string()?, body: input.blob()?.into() };
            if record.by_key.contains_key(&entry.key) || rabbithole_net::Url::parse_absolute(&entry.url).is_none_or(|url| !url.is_http() || url.fragment.is_some()) {
                return Err(invalid("Invalid Cache Storage URL or duplicate key"));
            }
            if forget && lost_its_body(&entry) {
                forgotten += 1;
            } else {
                record.insert(entry);
            }
        }
    }
    input.finish()?;
    if !data.usage(None).is_some_and(|usage| usage.fits(limits)) {
        return Err(invalid("Cache Storage snapshot exceeds saved budgets"));
    }
    Ok((data, forgotten))
}
