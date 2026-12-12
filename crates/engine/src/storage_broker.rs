//! Browser-side storage broker over the profile's existing storage objects.

use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use rabbithole_script::{IdbChange, IdbChangeReply, IndexedDbRegistry, StorageBroker};

use crate::LocalStorage;

/// The in-process reference [`StorageBroker`]. It does not own any data: it
/// wraps the `localStorage` area and the IndexedDB registry the browser
/// process already shares with its non-brokered tabs (`Engine::local_storage`
/// and `Engine::indexed_db`), so brokered and non-brokered tabs read and write
/// the same memory and the same files (including the IndexedDB `.lock`).
///
/// Persistence of `localStorage`: a write only changes memory and marks the
/// area dirty. The file is written by the existing save points
/// (`LocalStorage::save`: the end of each script pass of a non-brokered tab,
/// suspend and shutdown) or by an explicit [`FileStorageBroker::flush`]. A
/// browser crash loses the writes since the last save, exactly as with
/// non-brokered tabs today. A brokered renderer's cache of an origin is not
/// refreshed when another tab writes it later (needs an invalidation message).
///
/// IndexedDB database names are the script layer's serialized keys (a JSON
/// string, quotes included), as carried by [`StorageBroker::idb_load`]. IndexedDB snapshots are
/// written to disk when the renderer commits them.
///
/// Origin authorization is not done here: the caller (the IPC layer) must
/// check that the origin's site matches the requesting renderer's site key.
///
/// Cache Storage is not brokered; see the [`StorageBroker`] docs.
pub struct FileStorageBroker {
    local: Arc<Mutex<LocalStorage>>,
    indexed_db: IndexedDbRegistry,
    idb_session: rabbithole_script::IdbSession,
}

impl FileStorageBroker {
    /// Wrap the browser's existing `localStorage` area and IndexedDB registry.
    pub fn shared(local: Arc<Mutex<LocalStorage>>, indexed_db: IndexedDbRegistry) -> Self {
        Self { local, idb_session: indexed_db.session(), indexed_db }
    }

    /// Load `local_storage_file` and open (and lock) `indexed_db_dir` as a
    /// standalone profile, for tests and tools without an `Engine`.
    pub fn open(local_storage_file: PathBuf, indexed_db_dir: PathBuf) -> io::Result<Self> {
        Ok(Self::shared(Arc::new(Mutex::new(LocalStorage::load(local_storage_file))), IndexedDbRegistry::open(indexed_db_dir)?))
    }

    /// Commit only states the renderer can receive again on a revision mismatch.
    pub fn idb_change_with_snapshot_limit(&self, origin: &str, name: &str, revision: u64,
        change: IdbChange, limit: usize) -> io::Result<IdbChangeReply> {
        self.idb_session.apply_change_with_snapshot_limit(origin, name, revision, change, limit)
    }

    /// Release queued and active tickets even when another thread still holds the process.
    pub fn release_idb_transactions(&self) {
        self.idb_session.disconnect();
    }

    /// Write any `localStorage` change that is not on disk yet.
    pub fn flush(&self) -> io::Result<()> {
        self.local.lock().unwrap().save()
    }
}

impl StorageBroker for FileStorageBroker {
    fn local_load(&self, origin: &str) -> Vec<(String, String)> {
        self.local.lock().unwrap().entries(origin)
    }

    fn local_set(&self, origin: &str, key: &str, value: Option<&str>) {
        self.local.lock().unwrap().set(origin, key, value);
    }

    fn local_clear(&self, origin: &str) {
        self.local.lock().unwrap().clear_origin(origin);
    }

    fn idb_load(&self, origin: &str) -> Vec<(String, Vec<u8>)> {
        self.indexed_db.snapshots(origin)
    }

    fn idb_save(&self, origin: &str, name: &str, snapshot: Vec<u8>) -> io::Result<()> {
        self.indexed_db.store_snapshot(origin, name, &snapshot)
    }

    fn supports_idb_transactions(&self) -> bool { true }
    fn supports_idb_changes(&self) -> bool { true }

    fn idb_change(&self, origin: &str, name: &str, revision: u64, change: IdbChange) -> io::Result<IdbChangeReply> {
        self.idb_change_with_snapshot_limit(origin, name, revision, change, usize::MAX)
    }

    fn idb_delete(&self, origin: &str, name: &str) -> io::Result<()> {
        self.indexed_db.remove_snapshot(origin, name)
    }
}
