//! The browser owns the document's network identity. Only a response that
//! passed the navigation checks can grant a document a local address space.

mod decisions;
mod prompt;
pub(super) use decisions::Decisions;
pub use prompt::Message;
pub(super) use prompt::Prompt;

use rabbithole_engine::net::local_network::{AddressSpace, LocalNetwork, Peer};
use rabbithole_engine::net::{Initiator, Url};
use rabbithole_engine::{feature_bit, own_features, FeatureSet, ALL_FEATURES};

impl super::App {
    /// A browser operation on behalf of a page must use the live owner of
    /// that origin. The active tab may have changed since it was requested.
    pub(super) fn document_network(&self, tab: u64, epoch: u64, client: &Initiator) -> Option<&LocalNetwork> {
        let handle = self.tabs.get(self.tab_index(tab)?)?.content.as_ref()?;
        if handle.epoch != epoch { return None; }
        handle.local_network.as_ref().filter(|network| network.represents(client))
    }
}

fn features(url: &Url, headers: &[(String, String)], inherited: FeatureSet, ancestors: &[String]) -> (bool, bool) {
    if url.scheme != "https" || ancestors.iter().any(|a| {
        Url::parse_absolute(a).is_none_or(|u| u.scheme != "https" || u.origin() != *a)
    }) {
        return (false, false);
    }
    let policies = headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("permissions-policy"))
        .map(|(_, v)| v.as_str()).collect::<Vec<_>>().join(", ");
    let own = own_features(inherited, Some(&policies), &url.origin());
    let has = |space: AddressSpace| feature_bit(space.feature()).is_some_and(|(bit, _)| own & bit != 0);
    (has(AddressSpace::Local), has(AddressSpace::Loopback))
}

pub(super) fn delivered(
    network: &LocalNetwork, url: &Url, peer: Option<Peer>, headers: &[(String, String)],
    inherited: FeatureSet, ancestors: &[String],
) {
    if peer.is_none() {
        network.forget_document();
        return;
    }
    let (local, loopback) = features(url, headers, inherited, ancestors);
    network.delivered(url, peer, local, loopback);
    if rabbithole_engine::response_is_opaque(headers, url) { network.make_opaque(); }
}

/// The document at `url` came from a service worker, not from a response the
/// browser gave this load. `policy` is the header the browser knows for that
/// origin; the renderer applies the worker's own on top.
pub(super) fn delivered_by_worker(network: &LocalNetwork, url: &Url, answer: Option<AddressSpace>, policy: Option<String>) {
    let headers: Vec<_> = policy.into_iter().map(|value| ("permissions-policy".to_string(), value)).collect();
    let (local, loopback) = features(url, &headers, ALL_FEATURES, &[]);
    network.delivered_by_worker(url, answer, local, loopback);
}

/// In the in-process loader, only the navigation job installs this hook.
/// It runs before preload discovery and parsing, never for a download.
pub(super) fn direct(network: &LocalNetwork, url: &Url, peer: Option<Peer>, headers: &[(String, String)], mime: &str) {
    let disposition = headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("content-disposition")).map(|(_, v)| v.as_str());
    if !rabbithole_engine::is_download(disposition, mime) {
        delivered(network, url, peer, headers, ALL_FEATURES, &[]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_features_require_a_secure_chain_and_their_own_policy_bit() {
        let page = Url::parse_absolute("https://a.test/").unwrap();
        let top = ["https://b.test".to_owned()];
        let deny = [("Permissions-Policy".into(), "loopback-network=()".into())];
        assert_eq!(features(&page, &deny, ALL_FEATURES, &top), (true, false));
        assert_eq!(features(&page, &[], ALL_FEATURES, &["https://b.test".into(), "http://c.test".into()]), (false, false));
        assert_eq!(features(&page, &[], ALL_FEATURES, &["null".into()]), (false, false));
        let local = feature_bit("local-network").unwrap().0;
        assert_eq!(features(&page, &[], ALL_FEATURES & !local, &top), (false, true));
        assert_eq!(features(&page, &deny, ALL_FEATURES & !local, &top), (false, false));
        let http = Url::parse_absolute("http://a.test/").unwrap();
        assert_eq!(features(&http, &[], ALL_FEATURES, &[]), (false, false));
    }
}
