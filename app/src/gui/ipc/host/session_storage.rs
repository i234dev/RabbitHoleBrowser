//! `sessionStorage` for a renderer. The areas belong to the tab entry the
//! call arrived on, so a renderer has no way to name a tab of its own choice,
//! and they live outside the renderer process.

use super::*;

/// How long a tab that was told to shut down may take to run its handlers
/// before its process is closed without it.
const LEAVE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Default)]
struct LeavingState {
    tabs: HashMap<(u64, u64), Arc<TabEntry>>,
    closed: bool,
}

/// The tabs of a process that are leaving it: kept until the renderer says the
/// document is gone, or its channel closes. Only session storage calls are
/// served for them.
#[derive(Default)]
pub(super) struct Leaving {
    state: Mutex<LeavingState>,
    left: std::sync::Condvar,
}

impl Leaving {
    pub(super) fn begin(&self, tab: u64, epoch: u64, entry: &Arc<TabEntry>) {
        lock(&self.state).tabs.insert((tab, epoch), entry.clone());
    }

    pub(super) fn end(&self, tab: u64, epoch: u64) {
        lock(&self.state).tabs.remove(&(tab, epoch));
        self.left.notify_all();
    }

    pub(super) fn channel_closed(&self) {
        let mut state = lock(&self.state);
        state.closed = true;
        state.tabs.clear();
        self.left.notify_all();
    }

    pub(super) fn wait(&self, tab: u64, epoch: u64) {
        let state = lock(&self.state);
        let waited = self.left.wait_timeout_while(state, LEAVE_TIMEOUT, |state| !state.closed && state.tabs.contains_key(&(tab, epoch)));
        if let Ok((mut state, _)) = waited {
            state.tabs.remove(&(tab, epoch));
        }
    }

    fn entry(&self, tab: u64, epoch: u64) -> Option<Arc<TabEntry>> {
        lock(&self.state).tabs.get(&(tab, epoch)).cloned()
    }
}

/// The one place that decides whose area a tab's renderer may reach: the
/// origins it may use for `localStorage`.
fn may_use(_entry: &TabEntry, origin: &str, scope: &Scope) -> bool {
    // One spelling per origin, so that a renderer cannot multiply areas.
    let canonical = origin == "file://" || Url::parse_absolute(origin).is_some_and(|url| url.origin() == origin);
    canonical && policy::allow_storage_origin(origin, scope)
}

pub(super) fn serve(process: &Process, scope: &Scope, tab: u64, epoch: u64, call: RpcCall) -> RpcReply {
    let Some(entry) = process.entry(tab, epoch).or_else(|| process.leaving.entry(tab, epoch)) else { return RpcReply::None };
    match call {
        RpcCall::SessionLoad { origin } => {
            if !may_use(&entry, &origin, scope) {
                process.refuse("session storage", "an origin of another site");
                return RpcReply::Entries(Vec::new());
            }
            RpcReply::Entries(lock(&entry.session_storage).entries(&origin))
        }
        RpcCall::SessionSet { origin, key, value } => {
            let sized = key.len() <= policy::MAX_STORAGE_KEY && value.as_ref().is_none_or(|v| v.len() <= policy::MAX_STORAGE_VALUE);
            if !may_use(&entry, &origin, scope) || !sized {
                process.refuse("session storage", "an origin of another site, or a huge entry");
                return RpcReply::None;
            }
            let mut areas = lock(&entry.session_storage);
            if value.as_ref().is_some_and(|v| areas.exceeds_quota(&origin, &key, v)) {
                process.refuse("session storage", "over the origin's quota");
            } else {
                areas.set(&origin, &key, value.as_deref());
            }
            RpcReply::None
        }
        RpcCall::SessionClear { origin } => {
            if may_use(&entry, &origin, scope) {
                lock(&entry.session_storage).clear_origin(&origin);
            } else {
                process.refuse("session storage", "an origin of another site");
            }
            RpcReply::None
        }
        RpcCall::SessionFits { origin, key, cost } => {
            let fits = may_use(&entry, &origin, scope) && !lock(&entry.session_storage).over_session_limit(&origin, &key, cost as usize);
            RpcReply::Bool(fits)
        }
        _ => RpcReply::None,
    }
}
