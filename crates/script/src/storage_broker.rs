//! Storage seam for sandboxed renderers: `localStorage` and IndexedDB data
//! live in the browser process and cross this trait per origin. Arguments are
//! plain data so an IPC layer can carry them.
//!
//! Authorization is NOT done here. The IPC layer must check that the site of
//! `origin` matches the renderer's site key before calling the broker, and
//! must bound the sizes of keys, values and snapshots it accepts.
//!
//! Cache Storage is not part of this seam: it keeps one budgeted store for
//! all origins, and a per-origin split needs a larger refactor. A renderer
//! with a broker keeps Cache Storage in memory only (not persisted).

use std::io;

/// One change to a serialized object store at an agreed database revision.
/// Offsets are UTF-8 byte boundaries in the previously committed payload.
#[derive(Clone, Debug)]
pub enum IdbStoreUpdate {
    Replace(String),
    Splice { start: u64, end: u64, value: String },
}

/// Upper bounds on a renderer transaction's serialized store names.
pub const IDB_SCOPE_COUNT_LIMIT: usize = 4096;
pub const IDB_SCOPE_BYTES_LIMIT: usize = 1024 * 1024;

/// A conditional operation on one database in the browser's live registry.
#[derive(Clone, Debug)]
pub enum IdbChange {
    Check,
    Replace(Vec<u8>),
    Stores(Vec<(String, IdbStoreUpdate)>),
    Delete,
    Queue { connection: u64, generation: u64, version: u64, write: bool, scope: Vec<String> },
    Start { connection: u64, ticket: u64 },
    Finish { connection: u64, ticket: u64 },
    Commit { connection: u64, ticket: u64, stores: Vec<(String, IdbStoreUpdate)> },
}

/// Revisions are scoped to a live broker. Zero denotes an absent database.
/// A generation changes on a schema replacement, deletion or recreation.
#[derive(Debug)]
pub enum IdbChangeReply {
    Ticket { ticket: u64, started: bool },
    Applied { generation: u64, revision: u64 },
    Stale { generation: u64, revision: u64, snapshot: Vec<u8> },
}

pub trait StorageBroker: Send + Sync {
    /// All `localStorage` entries of `origin`.
    fn local_load(&self, origin: &str) -> Vec<(String, String)>;
    /// Set `key` to `value`, or remove it when `value` is `None`.
    fn local_set(&self, origin: &str, key: &str, value: Option<&str>);
    /// Remove every entry of `origin`.
    fn local_clear(&self, origin: &str);
    /// For a broker of `sessionStorage`: whether a write that adds `growth`
    /// units would pass the browser's limits over all origins and tabs. The
    /// caller goes on to write if not.
    fn local_over_limit(&self, _origin: &str, _growth: usize) -> bool {
        false
    }

    /// Committed IndexedDB databases of `origin` as `(database name, snapshot
    /// bytes)` in the on-disk `.idb` format.
    fn idb_load(&self, origin: &str) -> Vec<(String, Vec<u8>)>;
    /// Persist one database snapshot. The broker validates the bytes and that
    /// they belong to `(origin, name)`.
    fn idb_save(&self, origin: &str, name: &str, snapshot: Vec<u8>) -> io::Result<()>;
    /// Legacy brokers receive complete snapshots. A broker opting in must
    /// compare the revision and persist the change under the same lock.
    fn supports_idb_transactions(&self) -> bool { false }
    fn supports_idb_changes(&self) -> bool { false }
    fn idb_change(&self, _origin: &str, _name: &str, _revision: u64, _change: IdbChange) -> io::Result<IdbChangeReply> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
    /// Delete one database.
    fn idb_delete(&self, origin: &str, name: &str) -> io::Result<()>;
}
