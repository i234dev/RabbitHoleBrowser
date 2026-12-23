//! Agent clusters, as far as messages care about them: the realms that may
//! hand each other a compiled `WebAssembly.Module`.
//!
//! A Module travels as a random handle. The bytes stay in a table that the
//! sender's cluster owns, and a receiver looks only in its own cluster's
//! table: an unknown handle, a made up one and one of another cluster are all
//! the same `messageerror`. A message may be delivered many times or never,
//! so entries are not counted per message: there is one per distinct module
//! the cluster has sent, and all are freed with the cluster's last realm.
//! The table holds up to `MODULE_TABLE_CAP` bytes of binaries.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};

/// The most bytes of module binaries the table of one cluster holds. A module
/// that does not fit cannot be sent; those in the table still can.
const MODULE_TABLE_CAP: usize = 256 << 20;

static CAP_OVERRIDE: AtomicUsize = AtomicUsize::new(0);

/// Test hook: the cap of every cluster (0: `MODULE_TABLE_CAP`).
#[doc(hidden)]
pub fn override_message_module_cap(bytes: usize) {
    CAP_OVERRIDE.store(bytes, Ordering::Relaxed);
}

fn module_table_cap() -> usize {
    match CAP_OVERRIDE.load(Ordering::Relaxed) {
        0 => MODULE_TABLE_CAP,
        cap => cap,
    }
}

/// Bytes in the tables of all live clusters.
static KEPT_BYTES: AtomicUsize = AtomicUsize::new(0);

/// Binaries of the WebAssembly modules the process keeps so messages can
/// carry them (for the memory report).
pub fn message_module_bytes() -> usize {
    KEPT_BYTES.load(Ordering::Relaxed)
}

#[derive(Default)]
pub(crate) struct AgentCluster {
    modules: Mutex<Modules>,
}

#[derive(Default)]
struct Modules {
    /// Keyed by the bytes themselves (hashed, then compared).
    handles: HashMap<Arc<[u8]>, String>,
    by_handle: HashMap<String, Arc<[u8]>>,
    bytes: usize,
}

/// The clusters of the windows of each site.
static SITES: Mutex<Option<HashMap<String, Weak<AgentCluster>>>> = Mutex::new(None);

impl AgentCluster {
    /// A cluster that nothing else joins through its site.
    pub(crate) fn alone() -> Arc<AgentCluster> {
        Arc::default()
    }

    /// The cluster the windows of `site` (a `site_key`) share.
    pub(crate) fn for_site(site: &str) -> Arc<AgentCluster> {
        let mut sites = SITES.lock().unwrap_or_else(|e| e.into_inner());
        let sites = sites.get_or_insert_with(HashMap::new);
        if let Some(cluster) = sites.get(site).and_then(Weak::upgrade) {
            return cluster;
        }
        sites.retain(|_, cluster| cluster.strong_count() > 0);
        let cluster = AgentCluster::alone();
        sites.insert(site.to_string(), Arc::downgrade(&cluster));
        cluster
    }

    /// The handle of the module `bytes`, if the cluster has sent it before.
    pub(crate) fn handle_of(&self, bytes: &[u8]) -> Option<String> {
        self.modules.lock().unwrap_or_else(|e| e.into_inner()).handles.get(bytes).cloned()
    }

    /// Keep `bytes` under `handle` (fresh random text), unless they are
    /// there already, and return the handle they are under. `None` if
    /// `handle` names other bytes (an entry is never replaced) or the bytes
    /// would take the table past its cap.
    pub(crate) fn keep(&self, bytes: &[u8], handle: String) -> Option<String> {
        let mut modules = self.modules.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(handle) = modules.handles.get(bytes) {
            return Some(handle.clone());
        }
        if modules.by_handle.contains_key(&handle) {
            return None;
        }
        // Under the lock that inserts, so two senders cannot both take the last room.
        let total = modules.bytes.checked_add(bytes.len()).filter(|&total| total <= module_table_cap())?;
        let bytes: Arc<[u8]> = bytes.into();
        modules.bytes = total;
        KEPT_BYTES.fetch_add(bytes.len(), Ordering::Relaxed);
        modules.handles.insert(bytes.clone(), handle.clone());
        modules.by_handle.insert(handle.clone(), bytes);
        Some(handle)
    }

    pub(crate) fn module(&self, handle: &str) -> Option<Arc<[u8]>> {
        self.modules.lock().unwrap_or_else(|e| e.into_inner()).by_handle.get(handle).cloned()
    }

    /// Bytes of the modules in the table.
    pub(crate) fn module_bytes(&self) -> usize {
        self.modules.lock().unwrap_or_else(|e| e.into_inner()).bytes
    }
}

impl Drop for AgentCluster {
    fn drop(&mut self) {
        KEPT_BYTES.fetch_sub(self.module_bytes(), Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_handle_is_never_given_to_other_bytes() {
        let cluster = AgentCluster::alone();
        assert_eq!(cluster.keep(b"one", "h".into()).as_deref(), Some("h"));
        assert_eq!(cluster.keep(b"two", "h".into()), None);
        assert_eq!(cluster.module("h").as_deref(), Some(&b"one"[..]));
        assert_eq!(cluster.handle_of(b"two"), None);
        // The same bytes keep the handle they have.
        assert_eq!(cluster.keep(b"one", "other".into()).as_deref(), Some("h"));
        assert_eq!(cluster.module("other"), None);
        assert_eq!(cluster.module_bytes(), 3);
    }
}
