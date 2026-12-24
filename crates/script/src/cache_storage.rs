//! Cache Storage byte records, separate from service worker registries.

use rabbithole_net::Url;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};

mod broker;
mod disk;

pub use broker::{CacheBroker, CacheCall, CacheReply};
pub(crate) use broker::encode_meta;

/// Cache Storage data budgets. Encoded UTF-8 keys, records, names and origin
/// strings are charged. Entry and cache counts also bound container overhead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CacheStorageLimits {
    pub max_total_bytes: usize,
    pub max_origin_bytes: usize,
    pub max_entries: usize,
    pub max_caches: usize,
}

impl Default for CacheStorageLimits {
    fn default() -> Self {
        Self { max_total_bytes: 64 * 1024 * 1024, max_origin_bytes: 16 * 1024 * 1024, max_entries: 16_384, max_caches: 256 }
    }
}

/// Current charged data bytes and global counts in this Cache Storage instance.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStorageUsage {
    pub total_bytes: usize,
    pub origin_bytes: usize,
    pub entries: usize,
    pub caches: usize,
}

/// A profile's Cache Storage data. Clones share data across threads and realms.
/// The default handle is memory-only.
#[derive(Clone)]
pub struct CacheStorage(Backend);

#[derive(Clone)]
enum Backend {
    Local(Arc<Mutex<Store>>),
    Remote(Arc<dyn CacheBroker>),
}

impl Default for CacheStorage {
    fn default() -> Self {
        Self(Backend::Local(Arc::default()))
    }
}

impl std::fmt::Debug for CacheStorage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CacheStorage").finish_non_exhaustive()
    }
}

#[derive(Default)]
struct Store {
    data: Data,
    destination: Option<Destination>,
}

struct Destination {
    path: PathBuf,
    /// The marker to leave once a snapshot without the entries that had lost
    /// their body is saved (see [`disk::read`]).
    unmarked: std::cell::Cell<Option<PathBuf>>,
    // Lock a separate, stable file because commits replace the data inode.
    _lock: File,
}

impl Destination {
    fn write(&self, data: &Data) -> io::Result<()> {
        disk::write(&self.path, data)?;
        self.mark();
        Ok(())
    }

    /// Without the marker the next start only looks at the file again.
    fn mark(&self) {
        if let Some(marker) = self.unmarked.take() {
            let _ = File::create(marker);
        }
    }
}

#[derive(Clone, Default)]
struct Data {
    limits: CacheStorageLimits,
    names: BTreeMap<String, Vec<(String, u64)>>,
    caches: BTreeMap<u64, Arc<CacheRecord>>,
    next_id: u64,
}

/// A cached request/response pair. The metadata is JSON from the Cache API.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheEntry {
    pub key: String,
    pub url: String,
    pub meta: String,
    pub body: Arc<[u8]>,
}

impl CacheEntry {
    fn charge(&self) -> Option<usize> {
        self.key.len().checked_add(self.meta.len())?.checked_add(self.body.len())
    }
}

/// Sequence numbers give iteration and URL lookup the same insertion order.
#[derive(Clone, Default)]
struct CacheRecord {
    origin: String,
    entries: BTreeMap<u64, CacheEntry>,
    by_key: HashMap<String, u64>,
    by_url: HashMap<String, BTreeSet<u64>>,
    bytes: usize,
    next: u64,
    revision: u64,
}

impl CacheRecord {
    fn new(origin: String) -> Self {
        Self { origin, ..Self::default() }
    }

    fn remove_url(&mut self, url: &str, seq: u64) {
        if let Some(set) = self.by_url.get_mut(url) {
            set.remove(&seq);
            if set.is_empty() {
                self.by_url.remove(url);
            }
        }
    }

    fn remove(&mut self, key: &str) {
        let Some(seq) = self.by_key.remove(key) else { return };
        let entry = self.entries.remove(&seq).expect("cache key index is current");
        self.remove_url(&entry.url, seq);
        self.bytes -= entry.charge().expect("validated cache entry");
    }

    fn insert(&mut self, entry: CacheEntry) {
        // Replacing a key keeps its original place.
        let seq = if let Some(&seq) = self.by_key.get(&entry.key) {
            let old = self.entries.remove(&seq).expect("cache key index is current");
            self.remove_url(&old.url, seq);
            self.bytes -= old.charge().expect("validated cache entry");
            seq
        } else {
            self.next += 1;
            self.next
        };
        self.by_key.insert(entry.key.clone(), seq);
        self.by_url.entry(entry.url.clone()).or_default().insert(seq);
        self.bytes += entry.charge().expect("validated cache entry");
        self.entries.insert(seq, entry);
    }
}

#[derive(Debug)]
pub(crate) enum WriteError {
    Identity,
    Quota,
    Storage(io::Error),
}

impl From<io::Error> for WriteError {
    fn from(error: io::Error) -> Self {
        Self::Storage(error)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheRow {
    pub key: String,
    pub meta: String,
    pub body: Option<Arc<[u8]>>,
}

#[derive(Default)]
struct Usage {
    bytes: usize,
    origins: BTreeMap<String, usize>,
    entries: usize,
    caches: usize,
}

impl Usage {
    fn charge(&mut self, origin: &str, bytes: usize) -> Option<()> {
        self.bytes = self.bytes.checked_add(bytes)?;
        let used = self.origins.entry(origin.into()).or_default();
        *used = used.checked_add(bytes)?;
        Some(())
    }

    fn fits(&self, limits: CacheStorageLimits) -> bool {
        self.bytes <= limits.max_total_bytes && self.origins.values().all(|bytes| *bytes <= limits.max_origin_bytes)
            && self.entries <= limits.max_entries && self.caches <= limits.max_caches
    }
}

impl Data {
    fn usage(&self, replacement: Option<(u64, usize, usize)>) -> Option<Usage> {
        let mut usage = Usage::default();
        for (origin, names) in &self.names {
            usage.charge(origin, origin.len())?;
            for (name, _) in names {
                usage.charge(origin, name.len())?;
            }
        }
        for (&id, cache) in &self.caches {
            usage.caches = usage.caches.checked_add(1)?;
            usage.charge(&cache.origin, cache.origin.len())?;
            let (entries, bytes) = replacement.filter(|(changed, _, _)| *changed == id)
                .map(|(_, entries, bytes)| (entries, bytes)).unwrap_or((cache.entries.len(), cache.bytes));
            usage.entries = usage.entries.checked_add(entries)?;
            usage.charge(&cache.origin, bytes)?;
        }
        Some(usage)
    }

    fn cache(&self, id: u64, origin: &str) -> Result<&CacheRecord, WriteError> {
        self.caches.get(&id).filter(|cache| cache.origin == origin).map(Arc::as_ref).ok_or(WriteError::Identity)
    }

    fn find(&self, origin: &str, name: &str) -> Option<u64> {
        self.names.get(origin)?.iter().find(|(key, _)| key == name).map(|(_, id)| *id)
    }

    fn open(&mut self, origin: String, name: String) -> Result<u64, WriteError> {
        let mut usage = self.usage(None).ok_or(WriteError::Quota)?;
        let bytes = name.len().checked_add(origin.len())
            .and_then(|bytes| bytes.checked_add(if self.names.contains_key(&origin) { 0 } else { origin.len() }))
            .ok_or(WriteError::Quota)?;
        usage.charge(&origin, bytes).ok_or(WriteError::Quota)?;
        usage.caches = usage.caches.checked_add(1).ok_or(WriteError::Quota)?;
        if !usage.fits(self.limits) || self.next_id >= (1 << 53) - 1 {
            return Err(WriteError::Quota);
        }
        self.next_id += 1;
        self.caches.insert(self.next_id, Arc::new(CacheRecord::new(origin.clone())));
        self.names.entry(origin).or_default().push((name, self.next_id));
        Ok(self.next_id)
    }

    fn delete(&mut self, origin: &str, name: &str) {
        let names = self.names.get_mut(origin).expect("cache origin exists");
        names.retain(|(key, _)| key != name);
        if names.is_empty() {
            self.names.remove(origin);
        }
        // Existing Cache objects keep their id and data until this session ends.
    }

    fn check_replacement(&self, cache: &CacheRecord, id: u64, removals: &[String], puts: &[CacheEntry]) -> Result<(), WriteError> {
        let pending_bytes = puts.iter().try_fold(0usize, |sum, entry| sum.checked_add(entry.charge()?));
        if pending_bytes.is_none_or(|n| n > self.limits.max_total_bytes || n > self.limits.max_origin_bytes) {
            return Err(WriteError::Quota);
        }
        // Validate the final state before touching the record, including
        // additions that replace removed keys in the same batch.
        let mut overlay: HashMap<&str, Option<usize>> = HashMap::new();
        let current = |overlay: &HashMap<&str, Option<usize>>, key: &str| match overlay.get(key) {
            Some(size) => *size,
            None => cache.by_key.get(key).and_then(|seq| cache.entries[seq].charge()),
        };
        let (mut entries, mut bytes) = (cache.entries.len(), cache.bytes);
        for key in removals {
            if let Some(size) = current(&overlay, key) {
                entries -= 1;
                bytes -= size;
                overlay.insert(key, None);
            }
        }
        for entry in puts {
            match current(&overlay, &entry.key) {
                Some(size) => bytes -= size,
                None => entries = entries.checked_add(1).ok_or(WriteError::Quota)?,
            }
            let size = entry.charge().ok_or(WriteError::Quota)?;
            bytes = bytes.checked_add(size).ok_or(WriteError::Quota)?;
            overlay.insert(&entry.key, Some(size));
        }
        let usage = self.usage(Some((id, entries, bytes))).ok_or(WriteError::Quota)?;
        if !usage.fits(self.limits) {
            return Err(WriteError::Quota);
        }
        Ok(())
    }

    fn replace(&mut self, id: u64, removals: &[String], puts: Vec<CacheEntry>) {
        let record = Arc::make_mut(self.caches.get_mut(&id).expect("cache exists"));
        for key in removals {
            record.remove(key);
        }
        for entry in puts {
            record.insert(entry);
        }
        record.revision += 1;
    }
}

impl Store {
    /// A named change is visible to other tabs only after the snapshot is
    /// committed. The staging map shares unmodified records and body bytes.
    fn update<T>(&mut self, durable: bool, update: impl FnOnce(&mut Data) -> Result<T, WriteError>) -> Result<T, WriteError> {
        if let Some(destination) = self.destination.as_ref().filter(|_| durable) {
            let mut staged = self.data.clone();
            let result = update(&mut staged)?;
            destination.write(&staged).map_err(WriteError::Storage)?;
            self.data = staged;
            Ok(result)
        } else {
            update(&mut self.data)
        }
    }
}

impl CacheStorage {
    /// Open a durable store. A live store for the same path is shared within
    /// this process. A separate process with the file open holds a lock.
    pub fn open(path: impl Into<PathBuf>) -> io::Result<Self> {
        static OPEN: OnceLock<Mutex<HashMap<PathBuf, Weak<Mutex<Store>>>>> = OnceLock::new();
        let path = path.into();
        let file_name = path.file_name().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Cache Storage requires a file path"))?;
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        fs::create_dir_all(parent)?;
        let path = parent.canonicalize()?.join(file_name);
        let path = match path.canonicalize() {
            Ok(valid) => valid,
            Err(error) if error.kind() == io::ErrorKind::NotFound => path,
            Err(error) => return Err(error),
        };
        match fs::metadata(&path) {
            Ok(metadata) if !metadata.is_file() => return Err(io::Error::new(io::ErrorKind::InvalidInput, "Cache Storage requires a regular file")),
            Ok(_) => {},
            Err(error) if error.kind() == io::ErrorKind::NotFound => {},
            Err(error) => return Err(error),
        }
        let mut open = OPEN.get_or_init(Mutex::default).lock().unwrap();
        open.retain(|_, store| store.strong_count() != 0);
        if let Some(shared) = open.get(&path).and_then(Weak::upgrade) {
            return Ok(Self(Backend::Local(shared)));
        }
        let mut lock_name = path.file_name().expect("canonical file path").to_os_string();
        lock_name.push(".lock");
        let lock = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path.with_file_name(lock_name))?;
        lock.try_lock().map_err(io::Error::from)?;
        // Once per file, entries that an earlier version saved without their
        // body are left out. The next snapshot saves that, and only then is
        // the file marked; with nothing to leave out it is marked now.
        let mut marker = path.file_name().expect("canonical file path").to_os_string();
        marker.push(".bodies-checked");
        let marker = path.with_file_name(marker);
        let unchecked = !marker.exists();
        let (data, forgotten) = disk::read(&path, unchecked)?;
        let destination = Destination { path: path.clone(), unmarked: std::cell::Cell::new(unchecked.then_some(marker)), _lock: lock };
        if forgotten == 0 { destination.mark(); }
        let shared = Arc::new(Mutex::new(Store { data, destination: Some(destination) }));
        open.insert(path, Arc::downgrade(&shared));
        Ok(Self(Backend::Local(shared)))
    }

    /// A renderer cannot open or administer the browser's profile.
    fn local(&self) -> io::Result<std::sync::MutexGuard<'_, Store>> {
        match &self.0 {
            Backend::Local(store) => Ok(store.lock().unwrap()),
            Backend::Remote(_) => Err(io::ErrorKind::PermissionDenied.into()),
        }
    }

    pub fn path(&self) -> Option<PathBuf> {
        self.local().ok()?.destination.as_ref().map(|destination| destination.path.clone())
    }

    /// Clear named and detached records and invalidate old cache identities.
    pub fn clear(&self) -> io::Result<()> {
        let mut store = self.local()?;
        let empty = Data { limits: store.data.limits, next_id: store.data.next_id, ..Data::default() };
        if let Some(destination) = &store.destination {
            destination.write(&empty)?;
        }
        store.data = empty;
        Ok(())
    }

    /// Configure budgets without deleting existing data.
    pub fn set_limits(&self, limits: CacheStorageLimits) -> Result<(), String> {
        let mut store = self.local().map_err(|error| error.to_string())?;
        let usage = store.data.usage(None).ok_or("Cache Storage usage overflow")?;
        if !usage.fits(limits) {
            return Err("Cache Storage limits are below current usage".into());
        }
        store.update(true, |data| { data.limits = limits; Ok(()) }).map_err(|error| match error {
            WriteError::Storage(error) => error.to_string(),
            _ => "Could not set Cache Storage limits".into(),
        })
    }

    /// Renderer estimates contain only the requesting origin's usage and quota.
    /// Global counts and usage are only available on the profile handle.
    pub(crate) fn estimate(&self, origin: &str) -> (CacheStorageUsage, usize) {
        if let Backend::Remote(broker) = &self.0 {
            if let CacheReply::Estimate { usage, quota } = broker.call(origin, CacheCall::Estimate) {
                if let (Ok(origin_bytes), Ok(quota)) = (usize::try_from(usage), usize::try_from(quota)) {
                    return (CacheStorageUsage { origin_bytes, ..Default::default() }, quota);
                }
            }
            return (CacheStorageUsage::default(), 0);
        }
        let store = self.local().expect("local Cache Storage");
        let usage = store.data.usage(None).expect("validated Cache Storage usage");
        let own = usage.origins.get(origin).copied().unwrap_or(0);
        let limits = store.data.limits;
        let quota = limits.max_origin_bytes.min(limits.max_total_bytes.saturating_sub(usage.bytes - own));
        (CacheStorageUsage { total_bytes: usage.bytes, origin_bytes: own, entries: usage.entries, caches: usage.caches }, quota)
    }

    pub fn usage(&self, origin: &Url) -> CacheStorageUsage {
        self.estimate(&origin.origin()).0
    }

    /// Origin capacity after charging usage by all other origins.
    pub fn quota(&self, origin: &Url) -> usize {
        self.estimate(&origin.origin()).1
    }

    pub fn origins(&self) -> Vec<String> {
        let Ok(store) = self.local() else { return Vec::new() };
        store.data.caches.values().map(|cache| cache.origin.clone()).collect::<BTreeSet<_>>().into_iter().collect()
    }

    pub fn clear_origin(&self, origin: &Url) -> io::Result<()> {
        self.clear_origins(&[origin.origin()])
    }

    /// Clear the specified serialized origins in one transaction.
    pub fn clear_origins(&self, origins: &[String]) -> io::Result<()> {
        let mut store = self.local()?;
        let origins: BTreeSet<&str> = origins.iter().map(String::as_str).collect();
        if !store.data.caches.values().any(|cache| origins.contains(cache.origin.as_str())) {
            return Ok(());
        }
        store.update(true, |data| {
            data.names.retain(|origin, _| !origins.contains(origin.as_str()));
            data.caches.retain(|_, cache| !origins.contains(cache.origin.as_str()));
            Ok(())
        }).map_err(|error| match error {
            WriteError::Storage(error) => error,
            _ => io::Error::other("Could not clear Cache Storage origins"),
        })
    }

    pub(crate) fn same_store(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Backend::Local(a), Backend::Local(b)) => Arc::ptr_eq(a, b),
            (Backend::Remote(a), Backend::Remote(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    pub(crate) fn has_cache_ids(&self) -> bool {
        self.local().map_or(true, |store| store.data.next_id != 0)
    }

    pub(crate) fn names(&self, origin: &str) -> Result<Vec<String>, WriteError> {
        if let Backend::Remote(broker) = &self.0 {
            return match broker.call(origin, CacheCall::Names) {
                CacheReply::Names(names) => Ok(names),
                error => Err(error.into_error()),
            };
        }
        let store = self.local()?;
        Ok(store.data.names.get(origin).map(|names| names.iter().map(|(name, _)| name.clone()).collect()).unwrap_or_default())
    }

    pub(crate) fn find(&self, origin: &str, name: &str) -> Result<Option<u64>, WriteError> {
        if let Backend::Remote(broker) = &self.0 {
            return match broker.call(origin, CacheCall::Find(name.into())) {
                CacheReply::Id(id) => Ok(id),
                error => Err(error.into_error()),
            };
        }
        Ok(self.local()?.data.find(origin, name))
    }

    pub(crate) fn open_cache(&self, origin: String, name: String) -> Result<u64, WriteError> {
        if let Backend::Remote(broker) = &self.0 {
            return match broker.call(&origin, CacheCall::Open(name)) {
                CacheReply::Id(Some(id)) => Ok(id),
                error => Err(error.into_error()),
            };
        }
        let mut store = self.local()?;
        if let Some(id) = store.data.find(&origin, &name) {
            return Ok(id);
        }
        store.update(true, |data| data.open(origin, name))
    }

    pub(crate) fn delete_cache(&self, origin: &str, name: &str) -> Result<bool, WriteError> {
        if let Backend::Remote(broker) = &self.0 {
            return match broker.call(origin, CacheCall::Delete(name.into())) {
                CacheReply::Bool(deleted) => Ok(deleted),
                error => Err(error.into_error()),
            };
        }
        let mut store = self.local()?;
        if store.data.find(origin, name).is_none() {
            return Ok(false);
        }
        store.update(true, |data| { data.delete(origin, name); Ok(true) })
    }

    pub(crate) fn query(&self, id: u64, origin: &str, url: &str, ignore_search: bool, bodies: bool) -> Result<(u64, Vec<CacheRow>), WriteError> {
        if let Backend::Remote(broker) = &self.0 {
            return match broker.call(origin, CacheCall::Query { id, url: url.into(), ignore_search, bodies }) {
                CacheReply::Rows { revision, rows } => Ok((revision, rows)),
                error => Err(error.into_error()),
            };
        }
        let store = self.local()?;
        let cache = store.data.cache(id, origin)?;
        let row = |entry: &CacheEntry| CacheRow {
            key: entry.key.clone(), meta: entry.meta.clone(), body: bodies.then(|| entry.body.clone()),
        };
        let rows = if url.is_empty() {
            cache.entries.values().map(row).collect()
        } else if ignore_search {
            let query = url.split('?').next();
            cache.entries.values().filter(|entry| entry.url.split('?').next() == query).map(row).collect()
        } else {
            cache.by_url.get(url).map(|seqs| seqs.iter().map(|seq| row(&cache.entries[seq])).collect()).unwrap_or_default()
        };
        Ok((cache.revision, rows))
    }

    /// Check the revision read by the caller so matching Vary records and then
    /// removing them is atomic even when another renderer changes the cache.
    pub(crate) fn replace(&self, id: u64, origin: &str, revision: u64, removals: &[String], puts: Vec<CacheEntry>) -> Result<bool, WriteError> {
        if let Backend::Remote(broker) = &self.0 {
            return match broker.call(origin, CacheCall::Replace { id, revision, removals: removals.to_vec(), puts }) {
                CacheReply::Bool(committed) => Ok(committed),
                error => Err(error.into_error()),
            };
        }
        let mut store = self.local()?;
        let cache = store.data.cache(id, origin)?;
        if cache.revision != revision {
            return Ok(false);
        }
        if removals.is_empty() && puts.is_empty() {
            return Ok(true);
        }
        if cache.revision >= (1 << 53) - 1 || cache.next.checked_add(puts.len() as u64).is_none() {
            return Err(WriteError::Quota);
        }
        store.data.check_replacement(cache, id, removals, &puts)?;
        let named = store.data.names.get(origin).is_some_and(|names| names.iter().any(|(_, stored)| *stored == id));
        store.update(named, |data| { data.replace(id, removals, puts); Ok(true) })
    }
}

#[cfg(test)]
mod tests;
