//! Browser-issued reservations use the same FIFO as direct transactions.
//! A renderer supplies a connection number, never the process owner.
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

pub struct IdbSession {
    registry: IndexedDbRegistry,
    owner: Ticket,
    closed: AtomicBool,
}

impl IndexedDbRegistry {
    pub fn session(&self) -> IdbSession {
        IdbSession {
            registry: self.clone(),
            owner: self.0.lock().unwrap().ticket(),
            closed: AtomicBool::new(false),
        }
    }
}

impl Drop for IdbSession {
    fn drop(&mut self) {
        self.disconnect();
    }
}

impl IdbSession {
    pub fn disconnect(&self) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        let mut registry = self.registry.0.lock().unwrap();
        for db in registry.databases.values_mut() {
            db.transactions.retain(|tx| tx.owner != self.owner);
        }
    }

    pub fn apply_change_with_snapshot_limit(
        &self,
        origin: &str,
        name: &str,
        revision: u64,
        change: IdbChange,
        limit: usize,
    ) -> io::Result<IdbChangeReply> {
        let key = (origin.to_owned(), name.to_owned());
        let mut registry = self.registry.0.lock().unwrap();
        if self.closed.load(Ordering::Acquire)
            || matches!(registry.backend, Some(Backend::Broker(_)))
        {
            return Err(stale_transaction());
        }
        match change {
            IdbChange::Queue {
                connection,
                generation,
                version,
                write,
                scope,
            } => {
                let ticket = registry.ticket();
                let db = registry
                    .databases
                    .get_mut(&key)
                    .ok_or_else(stale_transaction)?;
                if connection == 0
                    || version == 0
                    || version != db.committed.version
                    || generation != db.generation
                    || generation == 0
                    || db
                        .opens
                        .front()
                        .is_some_and(|op| op.upgrade_connection.is_some())
                {
                    return Err(stale_transaction());
                }
                let count = scope.len();
                let bytes = scope.iter().fold(0usize, |n, s| n.saturating_add(s.len()));
                if count == 0
                    || count > crate::IDB_SCOPE_COUNT_LIMIT
                    || bytes > crate::IDB_SCOPE_BYTES_LIMIT
                    || count > db.committed.stores.len()
                    || !scope.iter().all(|n| db.committed.stores.contains_key(n))
                {
                    return Err(invalid_snapshot());
                }
                let scope: BTreeSet<_> = scope.into_iter().collect();
                if count != scope.len() {
                    return Err(invalid_snapshot());
                }
                // A compromised renderer must not reserve arbitrary memory
                // by sending thousands of overlapping scopes.
                let mut count = 0;
                let mut budget = bytes + scope.len() * 64;
                for tx in db.transactions.iter().filter(|tx| tx.owner == self.owner) {
                    count += 1;
                    budget = tx
                        .scope
                        .iter()
                        .fold(budget, |sum, s| sum.saturating_add(s.len() + 64));
                }
                if count >= 1024 || budget > 8 * 1024 * 1024 {
                    return Err(io::Error::from(io::ErrorKind::StorageFull));
                }
                db.transactions.push_back(Transaction {
                    id: ticket,
                    owner: self.owner,
                    scope,
                    write,
                    generation,
                    pinned: None,
                    remote: Some(Reservation::Browser {
                        connection,
                        receipt: None,
                    }),
                });
                Ok(IdbChangeReply::Ticket {
                    ticket,
                    started: false,
                })
            }
            IdbChange::Start { connection, ticket } => {
                let db = registry
                    .databases
                    .get_mut(&key)
                    .ok_or_else(stale_transaction)?;
                lookup(db, self.owner, connection, ticket)?;
                let started =
                    start_transaction(db, self.owner, ticket) == TransactionStart::Started;
                Ok(IdbChangeReply::Ticket { ticket, started })
            }
            IdbChange::Finish { connection, ticket } => {
                let db = registry
                    .databases
                    .get_mut(&key)
                    .ok_or_else(stale_transaction)?;
                lookup(db, self.owner, connection, ticket)?;
                db.transactions.retain(|tx| tx.id != ticket);
                Ok(IdbChangeReply::Ticket {
                    ticket,
                    started: false,
                })
            }
            IdbChange::Commit {
                connection,
                ticket,
                stores,
            } => {
                let db = registry.databases.get(&key).ok_or_else(stale_transaction)?;
                let tx = lookup(db, self.owner, connection, ticket)?;
                if let Some(Reservation::Browser {
                    receipt: Some((generation, revision)),
                    ..
                }) = tx.remote
                {
                    // A ticket represents one commit. Replaying a request
                    // before Finish only reads its original durable receipt.
                    return Ok(IdbChangeReply::Applied {
                        generation,
                        revision,
                    });
                }
                let pinned = tx.pinned.as_ref().ok_or_else(stale_transaction)?;
                if !tx.write
                    || stores.len() > tx.scope.len()
                    || stores.iter().any(|(name, _)| !tx.scope.contains(name))
                    || !pinned
                        .iter()
                        .all(|(name, value)| db.committed.stores.get(name) == Some(value))
                {
                    return Err(stale_transaction());
                }
                let reply = changes::apply_locked(
                    &mut registry,
                    key.clone(),
                    revision,
                    IdbChange::Stores(stores),
                    limit,
                    true,
                )?;
                if let IdbChangeReply::Applied {
                    generation,
                    revision,
                } = reply
                {
                    let db = registry.databases.get_mut(&key).unwrap();
                    let tx = db
                        .transactions
                        .iter_mut()
                        .find(|tx| tx.id == ticket)
                        .unwrap();
                    tx.remote = Some(Reservation::Browser {
                        connection,
                        receipt: Some((generation, revision)),
                    });
                }
                Ok(reply)
            }
            _ => changes::apply_locked(&mut registry, key, revision, change, limit, false),
        }
    }
}

fn lookup(
    db: &Database,
    owner: Ticket,
    connection: Ticket,
    ticket: Ticket,
) -> io::Result<&Transaction> {
    db.transactions.iter().find(|tx| {
        tx.id == ticket && tx.owner == owner && tx.generation == db.generation
            && matches!(tx.remote, Some(Reservation::Browser { connection: c, .. }) if c == connection)
    }).ok_or_else(stale_transaction)
}

#[derive(Debug)]
pub(super) enum Reservation {
    Browser {
        connection: Ticket,
        receipt: Option<(u64, u64)>,
    },
    Renderer(Lease),
}

#[derive(Debug)]
pub(super) struct Lease {
    broker: BrokerHandle,
    key: (String, String),
    pub(super) connection: Ticket,
    pub(super) ticket: Ticket,
}

impl Drop for Lease {
    fn drop(&mut self) {
        let _ = self.broker.0.idb_change(
            &self.key.0,
            &self.key.1,
            0,
            IdbChange::Finish {
                connection: self.connection,
                ticket: self.ticket,
            },
        );
    }
}

impl Lease {
    pub(super) fn acquire(
        broker: Arc<dyn crate::StorageBroker>,
        key: &(String, String),
        db: &Database,
        connection: Ticket,
        write: bool,
        scope: &BTreeSet<String>,
    ) -> io::Result<Self> {
        match broker.idb_change(
            &key.0,
            &key.1,
            db.revision,
            IdbChange::Queue {
                connection,
                generation: db.generation,
                version: db.committed.version,
                write,
                scope: scope.iter().cloned().collect(),
            },
        )? {
            IdbChangeReply::Ticket { ticket, .. } if ticket != 0 => Ok(Self {
                broker: BrokerHandle(broker),
                key: key.clone(),
                connection,
                ticket,
            }),
            _ => Err(stale_transaction()),
        }
    }

    pub(super) fn start(&self) -> io::Result<bool> {
        match self.broker.0.idb_change(
            &self.key.0,
            &self.key.1,
            0,
            IdbChange::Start {
                connection: self.connection,
                ticket: self.ticket,
            },
        )? {
            IdbChangeReply::Ticket { ticket, started } if ticket == self.ticket => Ok(started),
            _ => Err(stale_transaction()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::IdbStoreUpdate;

    #[test]
    fn indexeddb_tickets_check_owner_scope_mode_generation_and_commit_once() {
        let registry = IndexedDbRegistry::default();
        let a = registry.session();
        let b = registry.session();
        let key = ("https://origin.test".to_owned(), "db".to_owned());
        let data = Committed {
            version: 1,
            stores: Stores::from([
                ("one".into(), Arc::from("before")),
                ("two".into(), Arc::from("cold")),
            ]),
        };
        let initial = encode_snapshot(&key, &data);
        let send = |session: &IdbSession, revision, change, limit| {
            session.apply_change_with_snapshot_limit(&key.0, &key.1, revision, change, limit)
        };
        let IdbChangeReply::Applied {
            generation,
            revision,
        } = send(&a, 0, IdbChange::Replace(initial.clone()), usize::MAX).unwrap()
        else {
            panic!()
        };
        let queue = |generation, write| IdbChange::Queue {
            connection: 7,
            generation,
            version: 1,
            write,
            scope: vec!["one".into()],
        };
        let call = |change| send(&a, revision, change, usize::MAX);
        assert!(call(queue(generation + 1, true)).is_err());
        assert!(call(IdbChange::Replace(initial.clone())).is_err());
        let IdbChangeReply::Ticket { ticket, .. } = call(queue(generation, true)).unwrap() else {
            panic!()
        };
        let start = IdbChange::Start {
            connection: 7,
            ticket,
        };
        let commit = |ticket, store: &str| IdbChange::Commit {
            connection: 7,
            ticket,
            stores: vec![(
                store.to_owned(),
                IdbStoreUpdate::Replace("longer value".into()),
            )],
        };
        assert!(call(commit(ticket, "one")).is_err());
        assert!(call(IdbChange::Start {
            connection: 8,
            ticket
        })
        .is_err());
        assert!(send(&b, revision, start.clone(), usize::MAX).is_err());
        assert!(matches!(
            call(start),
            Ok(IdbChangeReply::Ticket { started: true, .. })
        ));
        assert!(call(commit(ticket, "two")).is_err());
        let next = Committed {
            version: 2,
            ..data.clone()
        };
        assert!(send(
            &b,
            revision,
            IdbChange::Replace(encode_snapshot(&key, &next)),
            usize::MAX
        )
        .is_err());
        assert!(send(&b, revision, IdbChange::Delete, usize::MAX).is_err());
        assert!(send(&b, revision, commit(ticket, "one"), usize::MAX).is_err());
        assert_eq!(
            send(&a, revision, commit(ticket, "one"), initial.len())
                .unwrap_err()
                .kind(),
            io::ErrorKind::StorageFull
        );
        assert_eq!(registry.snapshots(&key.0)[0].1, initial);
        let IdbChangeReply::Applied {
            revision: after, ..
        } = call(commit(ticket, "one")).unwrap()
        else {
            panic!()
        };
        assert!(after > revision);
        assert!(
            matches!(call(commit(ticket, "one")), Ok(IdbChangeReply::Applied { revision: r, .. }) if r == after)
        );
        call(IdbChange::Finish {
            connection: 7,
            ticket,
        })
        .unwrap();
        assert!(call(commit(ticket, "one")).is_err());
        let IdbChangeReply::Ticket { ticket, .. } = call(queue(generation, false)).unwrap() else {
            panic!()
        };
        call(IdbChange::Start {
            connection: 7,
            ticket,
        })
        .unwrap();
        assert!(send(&a, after, commit(ticket, "one"), usize::MAX).is_err());
        a.disconnect();
        assert!(call(queue(generation, true)).is_err());
        assert!(registry.0.lock().unwrap().databases[&key]
            .transactions
            .is_empty());
    }
}
