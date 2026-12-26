//! Origin-scoped IndexedDB coordination. Realm objects stay in the script
//! host; only serialized store data and connection/transaction tickets are
//! shared, including by the GUI's independent content threads.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use rabbithole_js::{JsResult, Realm, Value, V};
use rabbithole_net::wake::NetworkSignal;

mod changes;
mod store_update;
mod tickets;
pub use tickets::IdbSession;
use tickets::{Lease, Reservation};
#[cfg(unix)]
mod segments;

use changes::{persist_changes, persist_schema, stale_transaction, storage_error, store_authoritative};
use crate::{IdbChange, IdbChangeReply};
use crate::env::with_env;
use crate::host::{arg, arg_str, call_logged, root_value, state, unroot_value};

type Ticket = u64;
type Stores = BTreeMap<String, Arc<str>>;

#[derive(Clone, Debug, Default)]
pub struct IndexedDbRegistry(Arc<Mutex<Registry>>);

#[derive(Debug, Default)]
struct Registry {
    next: Ticket,
    databases: BTreeMap<(String, String), Database>,
    notices: BTreeMap<Ticket, Vec<Notice>>,
    /// How to wake the event loop of a binding, which may be another thread's.
    signals: BTreeMap<Ticket, NetworkSignal>,
    backend: Option<Backend>,
    /// Brokered mode: origins whose databases were already fetched.
    loaded: BTreeSet<String>,
}

#[derive(Clone, Debug, Default)]
struct Committed {
    version: u64,
    stores: Stores,
}

const STORAGE_HEADER: &[u8] = b"RHIDB\0\x01";
const MAX_ORIGIN_BYTES: usize = 256 * 1024 * 1024;

impl Committed {
    fn bytes(&self, origin: &str, name: &str) -> usize {
        if self.version == 0 { return 0; }
        let header = STORAGE_HEADER.len().saturating_add(32)
            .saturating_add(origin.len()).saturating_add(name.len());
        self.stores.iter().fold(header, |bytes, (name, data)| {
            bytes.saturating_add(16).saturating_add(name.len()).saturating_add(data.len())
        })
    }
}

/// Where committed snapshots go: files this process owns, or a broker.
#[derive(Debug)]
enum Backend {
    Disk(Disk),
    Broker(BrokerHandle),
}

struct BrokerHandle(Arc<dyn crate::StorageBroker>);

impl std::fmt::Debug for BrokerHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StorageBroker")
    }
}

impl Backend {
    fn save(&self, key: &(String, String), data: &Committed) -> io::Result<()> {
        match self {
            Backend::Disk(disk) => disk.save(key, data),
            Backend::Broker(broker) => broker.0.idb_save(&key.0, &key.1, encode_snapshot(key, data)),
        }
    }

    /// A durable tombstone for a deleted database.
    fn erase(&self, key: &(String, String)) -> io::Result<()> {
        match self {
            Backend::Disk(disk) => disk.save(key, &Committed::default()),
            Backend::Broker(broker) => broker.0.idb_delete(&key.0, &key.1),
        }
    }
}

#[derive(Debug)]
struct Disk {
    dir: PathBuf,
    lock: File,
    #[cfg(unix)]
    segments: segments::Segments,
}

impl Drop for Disk {
    fn drop(&mut self) {
        // Only the final registry owner drops the disk backend. Closing its
        // file alone can leave a lock behind while a duplicate OS handle
        // exists, e.g. during concurrent process creation. Unlock now and
        // keep the normal close as the fallback if the OS reports an error.
        let _ = self.lock.unlock();
    }
}

impl Disk {
    fn open(dir: PathBuf) -> io::Result<Self> {
        std::fs::create_dir_all(&dir)?;
        let lock = OpenOptions::new().read(true).write(true).create(true).truncate(false)
            .open(dir.join(".lock"))?;
        lock.try_lock()?;
        Ok(Self {
            dir, lock,
            #[cfg(unix)]
            segments: segments::Segments::default(),
        })
    }

    fn path(&self, key: &(String, String)) -> PathBuf {
        let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
        digest.update(key.0.as_bytes());
        digest.update(&[0]);
        digest.update(key.1.as_bytes());
        let digest = digest.finish();
        let mut name = String::new();
        for byte in digest.as_ref() {
            write!(name, "{byte:02x}").expect("writing to String cannot fail");
        }
        name.push_str(".idb");
        self.dir.join(name)
    }

    fn load(&self) -> io::Result<BTreeMap<(String, String), Database>> {
        let mut databases = BTreeMap::new();
        for file in std::fs::read_dir(&self.dir)? {
            let file = file?;
            let path = file.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("idb") { continue; }
            if !file.file_type()?.is_file() { return Err(invalid_snapshot()); }
            #[cfg(unix)]
            let (key, committed) = self.read_database(&path)?;
            #[cfg(not(unix))]
            let (key, committed) = read_snapshot(&std::fs::read(&path)?)?;
            if self.path(&key) != path { return Err(invalid_snapshot()); }
            if committed.version != 0 {
                databases.insert(key, Database { committed, ..Database::default() });
            }
        }
        #[cfg(unix)]
        self.recover_segments()?;
        Ok(databases)
    }

    fn save(&self, key: &(String, String), data: &Committed) -> io::Result<()> {
        #[cfg(unix)]
        if self.segments.uses_manifest(&self.path(key)) {
            return self.save_segments(key, data);
        }
        rabbithole_net::storage_io::atomic_write(&self.path(key), |file| {
            let mut out = BufWriter::with_capacity(8 * 1024, file);
            write_snapshot(&mut out, key, data)?;
            out.flush()
        })
    }
}

/// A contiguous snapshot for callers that send snapshots as byte vectors.
fn encode_snapshot(key: &(String, String), data: &Committed) -> Vec<u8> {
    let mut out = Vec::new();
    write_snapshot(&mut out, key, data).expect("writing to Vec<u8> cannot fail");
    out
}

/// The RHIDB v1 bytes of one database, also used on the broker path.
fn write_snapshot(out: &mut impl Write, key: &(String, String), data: &Committed) -> io::Result<()> {
    out.write_all(STORAGE_HEADER)?;
    write_string(out, &key.0)?;
    write_string(out, &key.1)?;
    out.write_all(&data.version.to_le_bytes())?;
    out.write_all(&(data.stores.len() as u64).to_le_bytes())?;
    for (name, value) in &data.stores {
        write_string(out, name)?;
        write_string(out, value)?;
    }
    Ok(())
}

fn write_string(out: &mut impl Write, value: &str) -> io::Result<()> {
    out.write_all(&(value.len() as u64).to_le_bytes())?;
    out.write_all(value.as_bytes())
}

fn invalid_snapshot() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "Invalid IndexedDB snapshot")
}

fn read_number(reader: &mut &[u8]) -> io::Result<u64> {
    let mut bytes = [0; 8];
    reader.read_exact(&mut bytes)?;
    Ok(u64::from_le_bytes(bytes))
}

fn read_string(reader: &mut &[u8]) -> io::Result<String> {
    let length = usize::try_from(read_number(reader)?).map_err(|_| invalid_snapshot())?;
    let bytes = *reader;
    let (value, remaining) = bytes.split_at_checked(length).ok_or_else(invalid_snapshot)?;
    *reader = remaining;
    Ok(std::str::from_utf8(value).map_err(|_| invalid_snapshot())?.to_owned())
}

fn read_snapshot(bytes: &[u8]) -> io::Result<((String, String), Committed)> {
    let mut reader = bytes.strip_prefix(STORAGE_HEADER).ok_or_else(invalid_snapshot)?;
    let key = (read_string(&mut reader)?, read_string(&mut reader)?);
    let version = read_number(&mut reader)?;
    let count = read_number(&mut reader)?;
    if version > (1 << 53) - 1 || (version == 0 && count != 0) { return Err(invalid_snapshot()); }
    let mut stores = Stores::new();
    for _ in 0..count {
        let name = read_string(&mut reader)?;
        let value = read_string(&mut reader)?;
        if stores.insert(name, Arc::from(value)).is_some() { return Err(invalid_snapshot()); }
    }
    if !reader.is_empty() { return Err(invalid_snapshot()); }
    Ok((key, Committed { version, stores }))
}

fn validated_snapshot(key: &(String, String), bytes: &[u8]) -> io::Result<Committed> {
    if bytes.len() > MAX_ORIGIN_BYTES { return Err(invalid_snapshot()); }
    let (decoded, data) = read_snapshot(bytes)?;
    if &decoded != key || data.version == 0 { return Err(invalid_snapshot()); }
    Ok(data)
}

#[derive(Debug, Default)]
struct Database {
    generation: u64,
    revision: u64,
    committed: Committed,
    connections: BTreeMap<Ticket, Ticket>,
    opens: VecDeque<OpenRequest>,
    transactions: VecDeque<Transaction>,
}

#[derive(Debug)]
struct Transaction {
    id: Ticket,
    owner: Ticket,
    scope: BTreeSet<String>,
    write: bool,
    generation: u64,
    /// Once started, the transaction reads these immutable scoped payloads.
    pinned: Option<Stores>,
    remote: Option<Reservation>,
}

#[derive(Debug)]
struct OpenRequest {
    id: Ticket,
    owner: Ticket,
    version: Option<u64>,
    deleting: bool,
    refreshed: bool,
    awaiting: Option<BTreeSet<Ticket>>,
    blocked: bool,
    /// Every connection was told about the change and one stayed open: the
    /// request reports `blocked` even if that connection closes before the next poll.
    blocked_due: bool,
    upgrade_connection: Option<Ticket>,
}

#[derive(Debug)]
enum Notice {
    VersionChange { name: String, request: Ticket, connection: Ticket, old_version: u64, new_version: Option<u64> },
    ForcedClose(Ticket),
}

pub(crate) struct Binding {
    registry: IndexedDbRegistry,
    owner: Ticket,
    origin: String,
    callback: Option<Value>,
    cleanups: Vec<Value>,
}

impl Registry {
    fn ticket(&mut self) -> Ticket {
        self.next += 1;
        self.next
    }

    /// Brokered mode: fetch the committed databases of `origin` once.
    fn ensure_origin(&mut self, origin: &str) {
        let Some(Backend::Broker(broker)) = &self.backend else { return };
        if !self.loaded.insert(origin.to_string()) { return; }
        let revision_aware = broker.0.supports_idb_changes();
        for (name, bytes) in broker.0.idb_load(origin) {
            let Ok((key, committed)) = read_snapshot(&bytes) else { continue };
            if key.0 != origin || key.1 != name || committed.version == 0 { continue; }
            if self.databases.contains_key(&key) { continue; }
            // Revision-aware catalog entries get their authoritative tokens at open.
            let generation = if revision_aware { 0 } else { self.ticket() };
            self.databases.insert(key, Database { generation, revision: generation, committed, ..Database::default() });
        }
    }

    fn usage(&self, origin: &str) -> usize {
        self.databases.iter().filter(|((key, _), _)| key == origin)
            .map(|((_, name), db)| db.committed.bytes(origin, name))
            .fold(0, usize::saturating_add)
    }
}

impl IndexedDbRegistry {
    /// Open the databases associated with one browser profile. A second process
    /// cannot write a stale copy of the same profile while this registry is live.
    pub fn open(dir: PathBuf) -> io::Result<Self> {
        Self::from_disk(Disk::open(dir)?)
    }

    /// Opt in to per-store segments on an experimental Unix profile. The first
    /// write to each database replaces its v1 file with a v2 manifest. Older
    /// readers will then reject the profile, even if a database is deleted.
    #[cfg(unix)]
    pub fn open_segmented(dir: PathBuf) -> io::Result<Self> {
        let mut disk = Disk::open(dir)?;
        disk.segments.enabled = true;
        Self::from_disk(disk)
    }

    fn from_disk(disk: Disk) -> io::Result<Self> {
        let mut databases = disk.load()?;
        let mut registry = Registry { backend: Some(Backend::Disk(disk)), ..Registry::default() };
        for db in databases.values_mut() {
            db.generation = registry.ticket();
            db.revision = db.generation;
        }
        registry.databases = databases;
        Ok(Self(Arc::new(Mutex::new(registry))))
    }

    /// A registry with no file access: the databases of an origin are fetched
    /// from `broker` on first use and every commit is sent back to it.
    pub fn with_broker(broker: Arc<dyn crate::StorageBroker>) -> Self {
        let registry = Registry { backend: Some(Backend::Broker(BrokerHandle(broker))), ..Registry::default() };
        Self(Arc::new(Mutex::new(registry)))
    }

    pub fn usage(&self, origin: &str) -> usize {
        let mut registry = self.0.lock().unwrap();
        registry.ensure_origin(origin);
        registry.usage(origin)
    }

    pub fn quota(&self) -> usize { MAX_ORIGIN_BYTES }

    /// Committed databases of `origin` as `(name, snapshot bytes)` in the
    /// RHIDB v1 format, from the in-memory state (which is what a
    /// non-brokered tab sees). For serving a sandboxed renderer.
    pub fn snapshots(&self, origin: &str) -> Vec<(String, Vec<u8>)> {
        let mut registry = self.0.lock().unwrap();
        registry.ensure_origin(origin);
        registry.databases.iter()
            .filter(|((o, _), db)| o == origin && db.committed.version != 0)
            .map(|(key, db)| (key.1.clone(), encode_snapshot(key, &db.committed)))
            .collect()
    }

    /// Commit a snapshot received from a renderer. The bytes must parse, name
    /// exactly `(origin, name)`, have a non-zero version (use
    /// [`IndexedDbRegistry::remove_snapshot`] to delete) and fit the origin
    /// quota. The disk file and the in-memory state are updated together,
    /// so non-brokered tabs of this registry see the change immediately.
    /// Cross-process version-change coordination is not done here.
    pub fn store_snapshot(&self, origin: &str, name: &str, snapshot: &[u8]) -> io::Result<()> {
        let key = (origin.to_string(), name.to_string());
        let committed = validated_snapshot(&key, snapshot)?;
        let mut registry = self.0.lock().unwrap();
        registry.ensure_origin(origin);
        if registry.databases.get(&key).is_some_and(|db| !db.transactions.is_empty()) {
            return Err(stale_transaction());
        }
        store_authoritative(&mut registry, &key, committed, true)?;
        Ok(())
    }

    /// Delete one database received from a renderer (durable tombstone on disk).
    pub fn remove_snapshot(&self, origin: &str, name: &str) -> io::Result<()> {
        let key = (origin.to_string(), name.to_string());
        let mut registry = self.0.lock().unwrap();
        registry.ensure_origin(origin);
        if registry.databases.get(&key).is_some_and(|db| !db.transactions.is_empty()) {
            return Err(stale_transaction());
        }
        if let Some(backend) = &registry.backend {
            backend.erase(&key)?;
        }
        if let Some(db) = registry.databases.get_mut(&key) {
            db.committed = Committed::default();
            db.generation = 0;
            db.revision = 0;
        }
        Ok(())
    }

    /// Origins with data (brokered mode: only origins used so far).
    pub fn origins(&self) -> Vec<String> {
        let registry = self.0.lock().unwrap();
        registry.databases.iter().filter(|(_, db)| {
            db.committed.version != 0 || !db.connections.is_empty() || !db.opens.is_empty()
        }).map(|((origin, _), _)| origin.clone()).collect::<BTreeSet<_>>().into_iter().collect()
    }

    /// Delete selected origins without disturbing any other origin. A durable
    /// tombstone becomes visible before its live connections are invalidated.
    pub fn clear_origins(&self, origins: &[String]) -> io::Result<()> {
        let origins: BTreeSet<_> = origins.iter().map(String::as_str).collect();
        let mut registry = self.0.lock().unwrap();
        for origin in &origins {
            registry.ensure_origin(origin);
        }
        let keys: Vec<_> = registry.databases.keys().filter(|(origin, _)| origins.contains(origin.as_str())).cloned().collect();
        for key in keys {
            if let Some(backend) = &registry.backend {
                backend.erase(&key)?;
            }
            let db = registry.databases.remove(&key).expect("selected database");
            for (connection, owner) in db.connections {
                let notices = registry.notices.entry(owner).or_default();
                notices.retain(|notice| !matches!(notice, Notice::VersionChange { connection: pending, .. } if *pending == connection));
                notices.push(Notice::ForcedClose(connection));
                if let Some(signal) = registry.signals.get(&owner) { signal.notify(); }
            }
        }
        Ok(())
    }
}

impl Binding {
    fn new() -> Self {
        let (origin, registry) = with_env(|env| (env.security_origin(), env.indexed_db_registry()));
        let registry = if origin == "null" { IndexedDbRegistry::default() } else { registry.unwrap_or_default() };
        let owner = {
            let mut registry = registry.0.lock().unwrap();
            let owner = registry.ticket();
            if let Some(signal) = with_env(|env| env.network_signal()) { registry.signals.insert(owner, signal); }
            owner
        };
        Self { registry, owner, origin, callback: None, cleanups: Vec::new() }
    }

    pub(crate) fn has_notice(&self) -> bool {
        self.registry.0.lock().unwrap().notices.get(&self.owner).is_some_and(|notices| !notices.is_empty())
    }

    pub(crate) fn has_work(&self) -> bool {
        !self.cleanups.is_empty() || self.has_notice()
    }
}

impl Drop for Binding {
    fn drop(&mut self) {
        let mut registry = self.registry.0.lock().unwrap();
        registry.notices.remove(&self.owner);
        registry.signals.remove(&self.owner);
        for ((origin, _), db) in &mut registry.databases {
            if origin != &self.origin { continue; }
            db.connections.retain(|_, owner| *owner != self.owner);
            db.opens.retain(|request| request.owner != self.owner);
            db.transactions.retain(|tx| tx.owner != self.owner);
            if let Some(awaiting) = db.opens.front_mut().and_then(|op| op.awaiting.as_mut()) {
                awaiting.retain(|connection| db.connections.contains_key(connection));
            }
        }
        registry.databases.retain(|_, db| {
            db.committed.version != 0 || !db.connections.is_empty()
                || !db.opens.is_empty() || !db.transactions.is_empty()
        });
    }
}

pub(crate) fn listen(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let callback = arg(args, 0);
    if !realm.is_callable(&callback) { return Err(realm.throw_type_error("Expected an IndexedDB callback")); }
    let host = state();
    // The binding is created only when the lazy IndexedDB globals are used.
    if host.borrow().indexed_db.is_none() {
        host.borrow_mut().indexed_db = Some(Binding::new());
    }
    if host.borrow().indexed_db.as_ref().is_some_and(|binding| binding.callback.is_none()) {
        root_value(realm, &callback);
        host.borrow_mut().indexed_db.as_mut().unwrap().callback = Some(callback);
    }
    realm.after_job_checkpoint = Some(finish_cleanup);
    Ok(Value::Undefined)
}

pub(crate) fn defer_cleanup(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let callback = arg(args, 0);
    if !realm.is_callable(&callback) { return Err(realm.throw_type_error("Expected a transaction cleanup callback")); }
    root_value(realm, &callback);
    state().borrow_mut().indexed_db.as_mut().expect("installed IndexedDB binding").cleanups.push(callback);
    Ok(Value::Undefined)
}

fn finish_cleanup(realm: &mut Realm) {
    if !crate::env::env_active() { return; }
    let host = state();
    let callbacks = host.borrow_mut().indexed_db.as_mut()
        .map(|binding| std::mem::take(&mut binding.cleanups)).unwrap_or_default();
    for callback in callbacks {
        call_logged(realm, &callback, Value::Undefined, &[], "IndexedDB transaction cleanup");
        unroot_value(realm, &callback);
    }
}

pub(crate) fn deliver_notices(realm: &mut Realm) -> bool {
    let host = state();
    let (registry, owner, origin, callback) = {
        let host = host.borrow();
        let Some(binding) = &host.indexed_db else { return false; };
        if !binding.has_notice() { return false; }
        let Some(callback) = binding.callback.clone() else { return false; };
        (binding.registry.clone(), binding.owner, binding.origin.clone(), callback)
    };
    let Some(notices) = registry.0.lock().unwrap().notices.remove(&owner) else { return false; };
    for notice in notices {
        realm.begin_task();
        let args = match &notice {
            Notice::VersionChange { connection, old_version, new_version, .. } => [
                number(*connection), number(*old_version), new_version.map(number).unwrap_or(Value::Null),
            ],
            Notice::ForcedClose(connection) => [number(*connection), Value::Null, Value::Null],
        };
        call_logged(realm, &callback, Value::Undefined, &args, "IndexedDB versionchange");
        realm.begin_task();
        realm.run_jobs();
        let Notice::VersionChange { name, request, connection, .. } = notice else { continue; };
        let mut registry = registry.0.lock().unwrap();
        if let Some(db) = registry.databases.get_mut(&(origin.clone(), name)) {
            let still_open = !db.connections.is_empty();
            if let Some(request) = db.opens.front_mut().filter(|op| op.id == request) {
                if let Some(awaiting) = &mut request.awaiting {
                    awaiting.remove(&connection);
                    if awaiting.is_empty() && still_open { request.blocked_due = true; }
                }
            }
        }
    }
    true
}

fn number(value: u64) -> Value {
    Value::Number(value as f64)
}

fn array(realm: &mut Realm, value: &Value) -> JsResult<Vec<Value>> {
    value.as_object().and_then(|id| realm.obj(id).array_elements().cloned())
        .ok_or_else(|| realm.throw_type_error("Expected an IndexedDB array"))
}

fn scope(realm: &mut Realm, value: &Value) -> JsResult<BTreeSet<String>> {
    array(realm, value)?.iter().map(|value| string(realm, value)).collect()
}

fn string(realm: &mut Realm, value: &Value) -> JsResult<String> {
    match value.v() {
        V::String(value) => Ok(value.to_rust_string()),
        _ => Err(realm.throw_type_error("Expected a serialized IndexedDB string")),
    }
}

fn stores(realm: &mut Realm, value: &Value) -> JsResult<Stores> {
    let mut stores = Stores::new();
    for pair in array(realm, value)? {
        let pair = array(realm, &pair)?;
        let [name, data] = pair.as_slice() else {
            return Err(realm.throw_type_error("Invalid IndexedDB store record"));
        };
        stores.insert(string(realm, name)?, Arc::from(string(realm, data)?));
    }
    Ok(stores)
}

fn snapshot(realm: &mut Realm, committed: &Committed) -> Value {
    let entries: Vec<_> = committed.stores.iter()
        .map(|(key, value)| realm.new_array_value(vec![Value::str(key), Value::str(value)]))
        .collect();
    realm.new_array_value(entries)
}

enum ConnectionState {
    Wait,
    Blocked(u64, Option<u64>),
    WrongVersion(u64),
    Opened(Ticket, Committed),
    Upgrading(Ticket, Committed, u64),
    Deleted(u64),
    StorageError(io::Error),
    Cancelled,
}

fn poll_connection(registry: &mut Registry, key: &(String, String), owner: Ticket, id: Ticket) -> ConnectionState {
    let needs_refresh = registry.databases.get(key).and_then(|db| db.opens.front())
        .is_some_and(|op| op.id == id && op.owner == owner && !op.refreshed);
    if needs_refresh {
        if let Err(error) = registry.refresh(key) {
            registry.databases.get_mut(key).unwrap().opens.pop_front();
            return ConnectionState::StorageError(error);
        }
        if let Some(op) = registry.databases.get_mut(key).and_then(|db| db.opens.front_mut()) { op.refreshed = true; }
    }
    let change_broker = registry.change_broker();
    let connection = registry.ticket();
    let Some(db) = registry.databases.get_mut(key) else { return ConnectionState::Cancelled; };
    if !db.opens.front().is_some_and(|op| op.owner == owner && op.id == id) {
        return if db.opens.iter().any(|op| op.owner == owner && op.id == id) { ConnectionState::Wait } else { ConnectionState::Cancelled };
    }
    let op = db.opens.front_mut().expect("validated connection ticket");
    if op.upgrade_connection.is_some() { return ConnectionState::Wait; }
    let old = db.committed.version;
    let version = op.version.unwrap_or(old.max(1));
    if !op.deleting && version < old {
        db.opens.pop_front();
        return ConnectionState::WrongVersion(old);
    }
    if !op.deleting && version == old {
        db.connections.insert(connection, owner);
        db.opens.pop_front();
        return ConnectionState::Opened(connection, db.committed.clone());
    }

    let new_version = (!op.deleting).then_some(version);
    if op.blocked_due && !op.blocked {
        op.blocked = true;
        return ConnectionState::Blocked(old, new_version);
    }
    if !db.connections.is_empty() {
        if op.awaiting.is_none() {
            op.awaiting = Some(db.connections.keys().copied().collect());
            for (&connection, &target) in &db.connections {
                registry.notices.entry(target).or_default().push(Notice::VersionChange {
                    name: key.1.clone(), request: id, connection, old_version: old, new_version,
                });
                if let Some(signal) = registry.signals.get(&target) { signal.notify(); }
            }
        }
        if op.awaiting.as_ref().is_some_and(|awaiting| awaiting.is_empty()) && !op.blocked {
            op.blocked = true;
            return ConnectionState::Blocked(old, new_version);
        }
        return ConnectionState::Wait;
    }
    if !db.transactions.is_empty() { return ConnectionState::Wait; }
    if op.deleting {
        let empty = Committed::default();
        let removed = if let Some(broker) = change_broker {
            match broker.idb_change(&key.0, &key.1, db.revision, IdbChange::Delete) {
                Ok(IdbChangeReply::Applied { .. }) => Ok(()),
                // A writer may finish while deletion waits. Retry only within
                // the same generation, never against a recreated database.
                Ok(IdbChangeReply::Stale { generation, revision, snapshot })
                    if broker.supports_idb_transactions() && generation == db.generation && revision > db.revision =>
                {
                    if let Ok(data) = validated_snapshot(key, &snapshot) {
                        db.committed = data;
                        db.revision = revision;
                        return ConnectionState::Wait;
                    }
                    Err(invalid_snapshot())
                }
                Ok(_) => Err(stale_transaction()),
                Err(error) if broker.supports_idb_transactions() && error.kind() == io::ErrorKind::WouldBlock => {
                    return ConnectionState::Wait;
                }
                Err(error) => Err(error),
            }
        } else {
            registry.backend.as_ref().map_or(Ok(()), |backend| backend.erase(key))
        };
        if let Err(error) = removed {
            db.opens.pop_front();
            return ConnectionState::StorageError(error);
        }
        db.generation = 0;
        db.revision = 0;
        db.committed = empty;
        db.opens.pop_front();
        return ConnectionState::Deleted(old);
    }
    op.upgrade_connection = Some(connection);
    db.connections.insert(connection, owner);
    ConnectionState::Upgrading(connection, db.committed.clone(), version)
}

fn connection_reply(realm: &mut Realm, reply: ConnectionState) -> Value {
    match reply {
        ConnectionState::Wait => Value::Null,
        ConnectionState::Blocked(old, new) => realm.new_array_value(vec![
            Value::str("blocked"), number(old), new.map(number).unwrap_or(Value::Null),
        ]),
        ConnectionState::WrongVersion(old) => realm.new_array_value(vec![Value::str("version"), number(old)]),
        ConnectionState::Deleted(old) => realm.new_array_value(vec![Value::str("deleted"), number(old)]),
        ConnectionState::StorageError(error) => realm.new_array_value(vec![Value::str("storageError"), Value::str(&error.to_string())]),
        ConnectionState::Cancelled => realm.new_array_value(vec![Value::str("cancelled")]),
        ConnectionState::Opened(connection, committed) => {
            let entries = snapshot(realm, &committed);
            realm.new_array_value(vec![Value::str("opened"), number(connection), number(committed.version), entries])
        }
        ConnectionState::Upgrading(connection, committed, version) => {
            let entries = snapshot(realm, &committed);
            realm.new_array_value(vec![
                Value::str("upgrade"), number(connection), number(committed.version), entries, number(version),
            ])
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum TransactionStart {
    Started,
    Queued,
    Cancelled,
}

fn start_transaction(db: &mut Database, owner: Ticket, ticket: Ticket) -> TransactionStart {
    let Some(index) = db.transactions.iter().position(|tx| tx.id == ticket && tx.owner == owner)
    else { return TransactionStart::Cancelled; };
    let tx = &db.transactions[index];
    if tx.pinned.is_some() { return TransactionStart::Started; }
    let earlier_conflicts = db.transactions.iter().take(index)
        .any(|earlier| (tx.write || earlier.write) && !tx.scope.is_disjoint(&earlier.scope));
    if earlier_conflicts { return TransactionStart::Queued; }
    let records = tx.scope.iter().filter_map(|name| db.committed.stores.get(name)
        .map(|data| (name.clone(), Arc::clone(data)))).collect();
    db.transactions[index].generation = db.generation;
    db.transactions[index].pinned = Some(records);
    TransactionStart::Started
}

fn read_transaction_store(db: &Database, owner: Ticket, ticket: Ticket, name: &str) -> Option<Arc<str>> {
    let tx = db.transactions.iter().find(|tx| tx.id == ticket && tx.owner == owner)?;
    tx.pinned.as_ref()?.get(name).cloned()
}

pub(crate) fn operation(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let op = arg_str(realm, args, 0)?;
    let name = arg_str(realm, args, 1)?;
    let host = state();
    let (registry, key, owner) = {
        let host = host.borrow();
        let Some(binding) = &host.indexed_db else { return Err(realm.throw_type_error("IndexedDB binding missing")); };
        (binding.registry.clone(), (binding.origin.clone(), name), binding.owner)
    };
    let mut state = registry.0.lock().unwrap();
    // A revision-aware broker supplies one database at open. The catalog
    // and older brokers still need the initial origin-wide list.
    if op == "catalog" || state.change_broker().is_none() {
        state.ensure_origin(&key.0);
    }
    let ticket = match arg(args, 2).v() { V::Number(number) => number as Ticket, _ => 0 };
    match op.as_str() {
        "catalog" => {
            let values = state.databases.iter().filter(|((origin, _), db)| origin == &key.0 && db.committed.version != 0)
                .map(|((_, name), db)| realm.new_array_value(vec![Value::str(name), number(db.committed.version)]))
                .collect();
            Ok(realm.new_array_value(values))
        }
        "queueOpen" => {
            let id = state.ticket();
            let version = (ticket != 0).then_some(ticket);
            let deleting = matches!(arg(args, 3).v(), V::Bool(true));
            state.databases.entry(key).or_default().opens.push_back(OpenRequest {
                id, owner, version, deleting, refreshed: false, awaiting: None, blocked: false, blocked_due: false, upgrade_connection: None,
            });
            Ok(number(id))
        }
        "pollOpen" => Ok(connection_reply(realm, poll_connection(&mut state, &key, owner, ticket))),
        "upgrade" => {
            let V::Number(version) = arg(args, 3).v() else { return Err(realm.throw_type_error("Expected an IndexedDB version")); };
            let version = version as u64;
            let records = stores(realm, &arg(args, 4))?;
            if state.databases.get(&key).and_then(|db| db.opens.front())
                .is_some_and(|op| op.id == ticket && op.owner == owner && op.upgrade_connection.is_some())
            {
                let committed = Committed { version, stores: records };
                persist_schema(&mut state, &key, committed).map_err(|error| storage_error(realm, error))?;
                return Ok(Value::Bool(true));
            }
            Ok(Value::Bool(false))
        }
        "finishOpen" => {
            if let Some(db) = state.databases.get_mut(&key) {
                if db.opens.front().is_some_and(|op| op.id == ticket && op.owner == owner) {
                    db.opens.pop_front();
                }
            }
            Ok(Value::Undefined)
        }
        "close" => {
            if let Some(db) = state.databases.get_mut(&key) {
                if db.connections.get(&ticket) == Some(&owner) {
                    db.connections.remove(&ticket);
                    if let Some(awaiting) = db.opens.front_mut().and_then(|op| op.awaiting.as_mut()) {
                        awaiting.remove(&ticket);
                    }
                }
            }
            Ok(Value::Undefined)
        }
        "queueTx" => {
            let tx_scope = scope(realm, &arg(args, 3))?;
            let write = matches!(arg(args, 4).v(), V::Bool(true));
            let id = state.ticket();
            let broker = state.change_broker().filter(|b| b.supports_idb_transactions());
            if let Some(db) = state.databases.get_mut(&key) {
                if db.connections.get(&ticket) == Some(&owner) {
                    let remote = if let Some(broker) = broker {
                        match Lease::acquire(broker, &key, db, ticket, write, &tx_scope) {
                            Ok(lease) => Some(Reservation::Renderer(lease)),
                            Err(_) => {
                                let _ = state.refresh(&key);
                                return Ok(Value::Null);
                            }
                        }
                    } else { None };
                    db.transactions.push_back(Transaction { id, owner, scope: tx_scope, write, generation: 0, pinned: None, remote });
                    return Ok(number(id));
                }
            }
            Ok(Value::Null)
        }
        "startTx" => {
            let Some(db) = state.databases.get_mut(&key) else { return Ok(Value::Undefined); };
            let Some(tx) = db.transactions.iter().find(|tx| tx.owner == owner && tx.id == ticket)
                else { return Ok(Value::Undefined); };
            let previously_started = tx.pinned.is_some();
            if !previously_started {
                if let Some(Reservation::Renderer(lease)) = &tx.remote {
                    match lease.start() {
                        Ok(true) => {}
                        Ok(false) => return Ok(Value::Null),
                        Err(_) => {
                            let _ = state.refresh(&key);
                            return Ok(Value::Undefined);
                        }
                    }
                }
            }
            let mut start = start_transaction(db, owner, ticket);
            if start == TransactionStart::Started && !previously_started && state.change_broker().is_some() {
                let revision = state.databases[&key].revision;
                if state.refresh(&key).is_err() { return Ok(Value::Undefined); }
                let db = state.databases.get_mut(&key).unwrap();
                if db.revision != revision {
                    if let Some(tx) = db.transactions.iter_mut().find(|tx| tx.owner == owner && tx.id == ticket) { tx.pinned = None; }
                    start = start_transaction(db, owner, ticket);
                }
            }
            Ok(match start {
                TransactionStart::Started => Value::Bool(true),
                TransactionStart::Queued => Value::Null,
                TransactionStart::Cancelled => Value::Undefined,
            })
        }
        "readStore" => {
            let name = string(realm, &arg(args, 3))?;
            let data = state.databases.get(&key)
                .and_then(|db| read_transaction_store(db, owner, ticket, &name));
            drop(state);
            Ok(data.as_deref().map(Value::str).unwrap_or(Value::Undefined))
        }
        "commitTx" => {
            let records = stores(realm, &arg(args, 3))?;
            let Some(db) = state.databases.get(&key) else { return Ok(Value::Bool(false)); };
            let Some(tx) = db.transactions.iter().find(|tx| tx.id == ticket && tx.owner == owner && tx.write)
                else { return Ok(Value::Bool(false)); };
            let Some(pinned) = &tx.pinned else { return Ok(Value::Bool(false)); };
            if tx.generation != db.generation { return Err(storage_error(realm, stale_transaction())); }
            if !records.keys().all(|name| pinned.contains_key(name)) { return Ok(Value::Bool(false)); }
            if !records.is_empty() {
                let pinned = pinned.clone();
                let reservation = match &tx.remote {
                    Some(Reservation::Renderer(lease)) => Some((lease.connection, lease.ticket)),
                    _ => None,
                };
                if let Err(error) = persist_changes(&mut state, &key, &pinned, &records, reservation) {
                    if reservation.is_some() && error.kind() == io::ErrorKind::WouldBlock {
                        let _ = state.refresh(&key);
                    }
                    return Err(storage_error(realm, error));
                }
            }
            Ok(Value::Bool(true))
        }
        "finishTx" => {
            if let Some(db) = state.databases.get_mut(&key) {
                db.transactions.retain(|tx| tx.id != ticket || tx.owner != owner);
            }
            Ok(Value::Undefined)
        }
        _ => Err(realm.throw_type_error("Unknown IndexedDB operation")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) struct Profile(pub(super) PathBuf);

    impl Profile {
        pub(super) fn new() -> Self {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("rh-idb-test-{}-{stamp}-{id}", std::process::id()));
            std::fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Profile {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn indexeddb_releases_profile_on_last_owner_even_with_a_duplicate_handle() {
        let dir = Profile::new();
        let disk = Disk::open(dir.0.clone()).unwrap();
        // Keep the OS handle alive without retaining a registry or a writer.
        let duplicate = disk.lock.try_clone().unwrap();
        let registry = IndexedDbRegistry::from_disk(disk).unwrap();
        let other_owner = registry.clone();
        let open = || IndexedDbRegistry::open(dir.0.clone());
        assert_eq!(open().unwrap_err().kind(), io::ErrorKind::WouldBlock);
        drop(registry);
        assert_eq!(open().unwrap_err().kind(), io::ErrorKind::WouldBlock);
        drop(other_owner);
        let reopened = open().expect("last owner released the profile");
        drop(duplicate);
        assert_eq!(open().unwrap_err().kind(), io::ErrorKind::WouldBlock);
        drop(reopened);
        open().expect("profile can be opened again");
    }

    #[test]
    fn indexeddb_snapshot_writer_preserves_v1_bytes_and_reports_write_failure() {
        const PREFIX: &str = concat!(
            "RHIDB\0\x01",
            "\x10\0\0\0\0\0\0\0https://idb.test",
            "\x03\0\0\0\0\0\0\0dβ",
        );
        const POPULATED: &str = concat!(
            "\x02\0\0\0\0\0\0\0",
            "\x01\0\0\0\0\0\0\0a\0\0\0\0\0\0\0\0",
            "\x03\0\0\0\0\0\0\0猫\x04\0\0\0\0\0\0\0💡",
        );
        const EMPTY: &str = "\0\0\0\0\0\0\0\0";
        let key = ("https://idb.test".into(), "dβ".into());
        let populated = Committed {
            version: 7,
            stores: Stores::from([
                ("猫".into(), Arc::from("💡")),
                ("a".into(), Arc::from("")),
            ]),
        };
        let cases = [
            (populated, POPULATED),
            (Committed { version: 7, stores: Stores::new() }, EMPTY),
            (Committed::default(), EMPTY),
        ];
        for (data, suffix) in cases {
            let expected = [PREFIX.as_bytes(), &data.version.to_le_bytes(), suffix.as_bytes()].concat();
            assert_eq!(encode_snapshot(&key, &data), expected);

            let mut out = BufWriter::with_capacity(16, Vec::new());
            write_snapshot(&mut out, &key, &data).unwrap();
            out.flush().unwrap();
            assert_eq!(out.get_ref(), &expected);

            let mut limited = vec![0; expected.len() - 1];
            let mut out = io::Cursor::new(limited.as_mut_slice());
            let error = write_snapshot(&mut out, &key, &data).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::WriteZero);
        }
    }

    #[test]
    fn indexeddb_bounded_broker_can_reopen_every_acknowledged_commit() {
        let registry = IndexedDbRegistry::default();
        let key = ("origin".to_owned(), "database".to_owned());
        let initial = Committed { version: 1, stores: Stores::from([("store".into(), Arc::from("first"))]) };
        let snapshot = encode_snapshot(&key, &initial);
        let limit = snapshot.len();
        let send = |revision, change, cap| registry.apply_change_with_snapshot_limit(&key.0, &key.1, revision, change, cap);
        let IdbChangeReply::Applied { revision, .. } = send(0, IdbChange::Replace(snapshot.clone()), limit).unwrap()
            else { panic!("initial commit was not accepted"); };
        let change = IdbChange::Stores(vec![("store".into(), crate::IdbStoreUpdate::Replace("longer".into()))]);
        assert_eq!(send(revision, change, limit).unwrap_err().kind(), io::ErrorKind::StorageFull);
        assert_eq!(send(0, IdbChange::Check, limit - 1).unwrap_err().kind(), io::ErrorKind::StorageFull);
        assert!(matches!(send(0, IdbChange::Check, limit).unwrap(), IdbChangeReply::Stale {
            revision: actual, snapshot: bytes, ..
        } if actual == revision && bytes == snapshot));
    }

    #[test]
    fn indexeddb_pins_an_owned_transaction_scope_at_first_start() {
        let original: Arc<str> = Arc::from("original");
        let updated: Arc<str> = Arc::from("updated");
        let mut db = Database {
            committed: Committed {
                version: 1,
                stores: Stores::from([
                    ("in scope".into(), Arc::clone(&original)),
                    ("out of scope".into(), Arc::from("unrelated")),
                ]),
            },
            ..Database::default()
        };
        let scope = BTreeSet::from(["in scope".to_owned()]);
        db.transactions.push_back(Transaction {
            id: 3, owner: 1, scope: scope.clone(), write: true, generation: 0, pinned: None, remote: None,
        });
        db.transactions.push_back(Transaction {
            id: 4, owner: 2, scope, write: false, generation: 0, pinned: None, remote: None,
        });

        assert_eq!(start_transaction(&mut db, 1, 3), TransactionStart::Started);
        assert_eq!(start_transaction(&mut db, 2, 4), TransactionStart::Queued);
        assert_eq!(start_transaction(&mut db, 2, 3), TransactionStart::Cancelled);
        assert!(read_transaction_store(&db, 2, 4, "in scope").is_none());
        assert!(read_transaction_store(&db, 2, 3, "in scope").is_none());
        assert!(read_transaction_store(&db, 1, 3, "out of scope").is_none());

        db.committed.stores.insert("in scope".into(), Arc::clone(&updated));
        assert_eq!(start_transaction(&mut db, 1, 3), TransactionStart::Started);
        let pinned = read_transaction_store(&db, 1, 3, "in scope").unwrap();
        assert!(Arc::ptr_eq(&pinned, &original));

        db.transactions.pop_front();
        assert_eq!(start_transaction(&mut db, 1, 3), TransactionStart::Cancelled);
        assert!(read_transaction_store(&db, 1, 3, "in scope").is_none());
        assert_eq!(start_transaction(&mut db, 2, 4), TransactionStart::Started);
        let pinned = read_transaction_store(&db, 2, 4, "in scope").unwrap();
        assert!(Arc::ptr_eq(&pinned, &updated));
    }
}

/// idbSplice(list, start, deleteCount[, item]): changes one of the module's own
/// record lists without consulting anything the page can replace.
pub(crate) fn splice(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let done = match args.first().and_then(Value::as_object) {
        Some(list) => {
            let at = realm.to_number(args.get(1).cloned().unwrap_or(Value::Undefined))? as usize;
            let count = realm.to_number(args.get(2).cloned().unwrap_or(Value::Undefined))? as usize;
            rabbithole_js::builtins::array::splice_dense(realm, list, at, count, args.get(3..).unwrap_or_default())
        }
        None => false,
    };
    if !done {
        return Err(realm.throw_type_error("Invalid record list"));
    }
    Ok(Value::Undefined)
}
