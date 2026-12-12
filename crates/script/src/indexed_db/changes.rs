//! Conditional IndexedDB commits shared by browser and renderer registries.
//! A revision belongs to one live authoritative registry. A rebase is legal
//! only within the same schema generation and an unchanged transaction scope.

use super::{
    encode_snapshot, invalid_snapshot, validated_snapshot, Backend, Committed, IndexedDbRegistry,
    Notice, Registry, Stores, MAX_ORIGIN_BYTES,
};
use crate::{IdbChange, IdbChangeReply, IdbStoreUpdate};
use rabbithole_js::{Realm, Value};
use std::{collections::BTreeSet, io, sync::Arc};

impl Registry {
    pub(super) fn change_broker(&self) -> Option<Arc<dyn crate::StorageBroker>> {
        match &self.backend {
            Some(Backend::Broker(broker)) if broker.0.supports_idb_changes() => {
                Some(broker.0.clone())
            }
            _ => None,
        }
    }

    /// Install a complete state received after a stale revision. Old JS
    /// connections cannot use handles from a different database incarnation.
    fn install_snapshot(
        &mut self,
        key: &(String, String),
        generation: u64,
        revision: u64,
        bytes: &[u8],
    ) -> io::Result<()> {
        let committed = if revision == 0 && generation == 0 && bytes.is_empty() {
            Committed::default()
        } else {
            if generation == 0 || revision < generation {
                return Err(invalid_snapshot());
            }
            validated_snapshot(key, bytes)?
        };
        let db = self.databases.entry(key.clone()).or_default();
        if db.generation != 0 && db.generation != generation {
            for (connection, owner) in std::mem::take(&mut db.connections) {
                self.notices
                    .entry(owner)
                    .or_default()
                    .push(Notice::ForcedClose(connection));
            }
            db.transactions.clear();
            db.opens.retain(|op| op.upgrade_connection.is_none());
            for op in &mut db.opens {
                op.awaiting = None;
                op.blocked = false;
            }
        }
        db.committed = committed;
        db.generation = generation;
        db.revision = revision;
        Ok(())
    }

    pub(super) fn refresh(&mut self, key: &(String, String)) -> io::Result<()> {
        let Some(broker) = self.change_broker() else {
            return Ok(());
        };
        let revision = self.databases.get(key).map_or(0, |db| db.revision);
        match broker.idb_change(&key.0, &key.1, revision, IdbChange::Check)? {
            IdbChangeReply::Stale {
                generation,
                revision,
                snapshot,
            } => self.install_snapshot(key, generation, revision, &snapshot)?,
            IdbChangeReply::Ticket { .. } => return Err(stale_transaction()),
            IdbChangeReply::Applied { revision: 0, .. } => self.install_snapshot(key, 0, 0, &[])?,
            IdbChangeReply::Applied { .. } => {}
        }
        Ok(())
    }
}

impl IndexedDbRegistry {
    /// Atomically compare a renderer revision and apply only its changed stores.
    /// A stale caller receives the authoritative state, without changing it.
    pub fn apply_change(
        &self,
        origin: &str,
        name: &str,
        expected: u64,
        change: IdbChange,
    ) -> io::Result<IdbChangeReply> {
        self.apply_change_with_snapshot_limit(origin, name, expected, change, usize::MAX)
    }

    /// The caller must be able to send a complete snapshot when a revision is
    /// stale. Avoid admitting commits that its transport cannot reopen.
    pub fn apply_change_with_snapshot_limit(
        &self,
        origin: &str,
        name: &str,
        expected: u64,
        change: IdbChange,
        snapshot_limit: usize,
    ) -> io::Result<IdbChangeReply> {
        let mut registry = self.0.lock().unwrap();
        apply_locked(
            &mut registry,
            (origin.to_owned(), name.to_owned()),
            expected,
            change,
            snapshot_limit,
            false,
        )
    }
}

pub(super) fn apply_locked(
    registry: &mut Registry,
    key: (String, String),
    expected: u64,
    change: IdbChange,
    snapshot_limit: usize,
    reserved: bool,
) -> io::Result<IdbChangeReply> {
    let (origin, name) = (&key.0, &key.1);
    let check_size = |size| {
        if size > snapshot_limit {
            Err(io::Error::new(
                io::ErrorKind::StorageFull,
                "IndexedDB snapshot exceeds the broker message limit",
            ))
        } else {
            Ok(())
        }
    };
    if matches!(registry.backend, Some(Backend::Broker(_))) {
        return Err(io::Error::from(io::ErrorKind::Unsupported));
    }
    let db = registry
        .databases
        .get(&key)
        .filter(|db| db.committed.version != 0);
    let (generation, revision) = db.map_or((0, 0), |db| (db.generation, db.revision));
    if expected != revision {
        if let Some(db) = db {
            check_size(db.committed.bytes(origin, name))?;
        }
        return Ok(IdbChangeReply::Stale {
            generation,
            revision,
            snapshot: db.map_or_else(Vec::new, |db| encode_snapshot(&key, &db.committed)),
        });
    }
    if registry.databases.get(&key).is_some_and(|db| {
        let upgrading = db
            .opens
            .front()
            .is_some_and(|op| op.upgrade_connection.is_some());
        match &change {
            IdbChange::Stores(_) => upgrading || (!reserved && !db.transactions.is_empty()),
            IdbChange::Replace(_) | IdbChange::Delete => {
                !db.connections.is_empty() || !db.transactions.is_empty() || upgrading
            }
            IdbChange::Check => false,
            _ => true,
        }
    }) {
        return Err(stale_transaction());
    }
    let (generation, revision) = match change {
        IdbChange::Check => (generation, revision),
        IdbChange::Queue { .. }
        | IdbChange::Start { .. }
        | IdbChange::Finish { .. }
        | IdbChange::Commit { .. } => return Err(stale_transaction()),
        IdbChange::Replace(bytes) => {
            check_size(bytes.len())?;
            let committed = validated_snapshot(&key, &bytes)?;
            if db.is_some_and(|db| committed.version <= db.committed.version) {
                return Err(stale_transaction());
            }
            store_authoritative(registry, &key, committed, true)?
        }
        IdbChange::Stores(stores) => {
            let db = db.ok_or_else(invalid_snapshot)?;
            if stores.is_empty() || stores.len() > db.committed.stores.len() {
                return Err(invalid_snapshot());
            }
            let mut seen = BTreeSet::new();
            let mut committed = db.committed.clone();
            let mut payload_bytes = 0usize;
            for (name, value) in stores {
                payload_bytes = payload_bytes
                    .saturating_add(name.len())
                    .saturating_add(value.payload_len());
                if payload_bytes > MAX_ORIGIN_BYTES {
                    return Err(invalid_snapshot());
                }
                if !seen.insert(name.clone()) {
                    return Err(invalid_snapshot());
                }
                let slot = committed
                    .stores
                    .get_mut(&name)
                    .ok_or_else(invalid_snapshot)?;
                *slot = value.apply(slot)?;
            }
            check_size(committed.bytes(origin, name))?;
            store_authoritative(registry, &key, committed, false)?
        }
        IdbChange::Delete => {
            if let Some(backend) = &registry.backend {
                backend.erase(&key)?;
            }
            if let Some(db) = registry.databases.get_mut(&key) {
                db.committed = Committed::default();
                db.generation = 0;
                db.revision = 0;
            }
            (0, 0)
        }
    };
    Ok(IdbChangeReply::Applied {
        generation,
        revision,
    })
}

fn validate_quota(registry: &Registry, key: &(String, String), data: &Committed) -> io::Result<()> {
    let existing = registry
        .databases
        .get(key)
        .map_or(0, |db| db.committed.bytes(&key.0, &key.1));
    let usage = registry.usage(&key.0);
    let proposed = usage
        .saturating_sub(existing)
        .saturating_add(data.bytes(&key.0, &key.1));
    if proposed > MAX_ORIGIN_BYTES && proposed > usage {
        return Err(io::Error::new(
            io::ErrorKind::StorageFull,
            "IndexedDB origin storage limit exceeded",
        ));
    }
    Ok(())
}

pub(super) fn store_authoritative(
    registry: &mut Registry,
    key: &(String, String),
    data: Committed,
    schema: bool,
) -> io::Result<(u64, u64)> {
    validate_quota(registry, key, &data)?;
    if let Some(backend) = &registry.backend {
        backend.save(key, &data)?;
    }
    let revision = registry.ticket();
    let db = registry.databases.entry(key.clone()).or_default();
    if schema || db.generation == 0 {
        db.generation = revision;
    }
    db.revision = revision;
    db.committed = data;
    Ok((db.generation, revision))
}

pub(super) fn stale_transaction() -> io::Error {
    io::Error::new(
        io::ErrorKind::WouldBlock,
        "The IndexedDB transaction snapshot is stale",
    )
}

pub(super) fn storage_error(realm: &mut Realm, error: io::Error) -> Value {
    let name = match error.kind() {
        io::ErrorKind::StorageFull => "QuotaExceededError",
        io::ErrorKind::WouldBlock => "AbortError",
        _ => "UnknownError",
    };
    crate::misc::dom_exception(realm, name, &error.to_string())
}

pub(super) fn persist_schema(
    registry: &mut Registry,
    key: &(String, String),
    committed: Committed,
) -> io::Result<()> {
    let Some(broker) = registry.change_broker() else {
        return store_authoritative(registry, key, committed, true).map(|_| ());
    };
    validate_quota(registry, key, &committed)?;
    let expected = registry.databases[key].revision;
    match broker.idb_change(
        &key.0,
        &key.1,
        expected,
        IdbChange::Replace(encode_snapshot(key, &committed)),
    )? {
        IdbChangeReply::Applied {
            generation,
            revision,
        } => {
            let db = registry.databases.get_mut(key).unwrap();
            db.committed = committed;
            db.generation = generation;
            db.revision = revision;
            Ok(())
        }
        IdbChangeReply::Stale { .. } | IdbChangeReply::Ticket { .. } => Err(stale_transaction()),
    }
}

pub(super) fn persist_changes(
    registry: &mut Registry,
    key: &(String, String),
    pinned: &Stores,
    changes: &Stores,
    reservation: Option<(u64, u64)>,
) -> io::Result<()> {
    let broker = registry.change_broker();
    let original_generation = registry.databases[key].generation;
    // At most one rebase. Only stores outside this transaction's entire
    // declared scope may have changed, including stores it only read.
    for _ in 0..2 {
        let db = &registry.databases[key];
        if db.generation != original_generation
            || !pinned.iter().all(|(name, old)| {
                db.committed
                    .stores
                    .get(name)
                    .is_some_and(|current| Arc::ptr_eq(old, current) || old == current)
            })
        {
            return Err(stale_transaction());
        }
        let mut committed = db.committed.clone();
        committed.stores.extend(changes.clone());
        let Some(broker) = &broker else {
            return store_authoritative(registry, key, committed, false).map(|_| ());
        };
        validate_quota(registry, key, &committed)?;
        let stores = changes
            .iter()
            .map(|(name, data)| (name.clone(), IdbStoreUpdate::between(&pinned[name], data)))
            .collect();
        let change = match reservation {
            Some((connection, ticket)) => IdbChange::Commit {
                connection,
                ticket,
                stores,
            },
            None => IdbChange::Stores(stores),
        };
        match broker.idb_change(&key.0, &key.1, db.revision, change)? {
            IdbChangeReply::Ticket { .. } => return Err(stale_transaction()),
            IdbChangeReply::Applied {
                generation,
                revision,
            } => {
                let db = registry.databases.get_mut(key).unwrap();
                db.committed = committed;
                db.generation = generation;
                db.revision = revision;
                return Ok(());
            }
            IdbChangeReply::Stale {
                generation,
                revision,
                snapshot,
            } => registry.install_snapshot(key, generation, revision, &snapshot)?,
        }
    }
    Err(stale_transaction())
}
