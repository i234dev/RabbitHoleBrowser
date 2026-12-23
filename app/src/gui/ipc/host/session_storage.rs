//! `sessionStorage` for a renderer. The areas belong to the tab entry the
//! call arrived on, so a renderer has no way to name a tab of its own choice,
//! and they live outside the renderer process.

use super::*;

/// The one place that decides whose area a tab's renderer may reach: the
/// origins it may use for `localStorage`.
fn may_use(_entry: &TabEntry, origin: &str, scope: &Scope) -> bool {
    policy::allow_storage_origin(origin, scope)
}

pub(super) fn serve(process: &Process, scope: &Scope, tab: u64, epoch: u64, call: RpcCall) -> RpcReply {
    let Some(entry) = process.entry(tab, epoch) else { return RpcReply::None };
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
        _ => RpcReply::None,
    }
}
