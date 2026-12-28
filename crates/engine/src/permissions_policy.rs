//! Permissions Policy: the `Permissions-Policy` response header and the
//! `allow` attribute of frames, evaluated for one feature.

use crate::frames::is_opaque_origin;
use rabbithole_script::POLICY_FEATURES;
use std::borrow::Cow;
use std::collections::HashMap;

/// Longest `allow` attribute and `Permissions-Policy` header a renderer
/// reports about a remote frame's containers.
pub const MAX_ALLOW: usize = 4096;
pub const MAX_PERMISSIONS_HEADER: usize = 8192;

/// A set of policy features, one bit each in the order of the feature list.
/// Only the browser makes one for a document in another process.
pub type FeatureSet = u64;
pub const ALL_FEATURES: FeatureSet = (1 << POLICY_FEATURES.len()) - 1;

/// The bit of `feature`, and whether its default allowlist is `'self'`.
pub fn feature_bit(feature: &str) -> Option<(FeatureSet, bool)> {
    let at = POLICY_FEATURES.iter().position(|(name, _)| *name == feature)?;
    Some((1 << at, POLICY_FEATURES[at].1))
}

/// One frame element on the way from a remote frame's document to the root
/// of the renderer that owns it, with the header of the document it is in.
/// All of it is what that renderer says about its own documents.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FrameContainer {
    pub allow: Option<String>,
    pub allowfullscreen: bool,
    /// The origin the element names for its document (`"null"`: none).
    pub declared_origin: String,
    pub header: Option<String>,
}

/// A local frame shares its owner's browser connection. Carry only the
/// constraints from its own container and headers to that connection.
/// The owner requests the navigation. The child policy applies to the
/// resulting document, including the first resource found while parsing.
#[derive(Clone, Default)]
pub(crate) struct NetworkPolicy {
    pub restrictions: rabbithole_net::local_network::Restrictions,
    container: Option<Box<(String, FrameContainer)>>,
}

impl NetworkPolicy {
    pub(crate) fn has_container(&self) -> bool { self.container.is_some() }

    fn bind(&mut self, url: &rabbithole_net::Url, headers: &[(String, String)]) {
        use rabbithole_net::local_network::Restrictions;
        let container = self.container.take();
        let header = headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("permissions-policy"))
            .map(|(_, v)| v.as_str()).collect::<Vec<_>>().join(", ");
        if container.is_none() && header.is_empty() { return; }
        let origin = match container.as_deref() {
            Some((parent, _)) if url.is_inherited_document() => parent.clone(),
            _ => url.origin(),
        };
        let denied = |feature| {
            !header_allows(Some(&header), feature, &origin, &origin, true)
                || container.as_deref().is_some_and(|(parent, frame)| {
                    !parent.starts_with("https://") || !step_allows(feature, true, frame.header.as_deref(),
                        parent, frame.allow.as_deref(), false, &frame.declared_origin, &origin)
                })
        };
        self.restrictions.include(Restrictions {
            deny_local: denied("local-network"),
            deny_loopback: denied("loopback-network"),
        });
    }
}

impl crate::Loader {
    pub(crate) fn frame_network_policy(&mut self, parent: &crate::Page, node: rabbithole_dom::NodeId, popup: bool) {
        if popup || !self.fetcher.checks_local_network() { return; }
        let allow = parent.doc.attr(node, "allow");
        if allow.is_some_and(|s| s.len() > MAX_ALLOW)
            || parent.permissions_policy.as_ref().is_some_and(|s| s.len() > MAX_PERMISSIONS_HEADER)
        {
            // An unrepresentable policy cannot grant either feature.
            self.network_policy.restrictions.deny_local = true;
            self.network_policy.restrictions.deny_loopback = true;
            self.fetcher.restrict_local_network(self.network_policy.restrictions);
            return;
        }
        let frame = FrameContainer {
            allow: allow.map(str::to_owned),
            declared_origin: crate::frames::declared_frame_origin(parent, node),
            header: parent.permissions_policy.clone(),
            ..Default::default()
        };
        self.network_policy.container = Some(Box::new((crate::frames::policy_origin(parent), frame)));
    }

    pub(crate) fn bind_network_policy(&mut self, url: &rabbithole_net::Url, headers: &[(String, String)]) {
        if !self.fetcher.checks_local_network() { return; }
        self.network_policy.bind(url, headers);
        self.fetcher.restrict_local_network(self.network_policy.restrictions);
    }
}

/// One step down the frame tree: does a document of `parent_origin`, whose
/// header is `parent_header` and which has the feature itself, pass it to the
/// `child_origin` document in this container?
pub(crate) fn step_allows(feature: &str, default_self: bool, parent_header: Option<&str>, parent_origin: &str, allow: Option<&str>, allowfullscreen: bool, declared_origin: &str, child_origin: &str) -> bool {
    // The parent's header restricts only what it declares: with nothing
    // declared, the `allow` attribute may delegate.
    header_allows(parent_header, feature, parent_origin, parent_origin, false)
        && header_allows(parent_header, feature, child_origin, parent_origin, false)
        && container_allows(effective_allow(feature, allow, allowfullscreen).as_deref(), feature, parent_origin, child_origin, declared_origin, default_self)
}

/// `allowfullscreen` stands for `fullscreen *` when `allow` says nothing
/// about the feature.
fn effective_allow<'a>(feature: &str, allow: Option<&'a str>, allowfullscreen: bool) -> Option<Cow<'a, str>> {
    if feature != "fullscreen" || !allowfullscreen || allow.is_some_and(|a| directive(a, feature).is_some()) {
        return allow.map(Cow::Borrowed);
    }
    Some(Cow::Owned(format!("{};fullscreen *", allow.unwrap_or_default())))
}

fn network_alias(feature: &str) -> Option<&'static str> {
    matches!(feature, "local-network" | "loopback-network").then_some("local-network-access")
}

fn directive<'a>(allow: &'a str, feature: &str) -> Option<&'a str> {
    let named = |name: &str| allow.split(';').map(str::trim).find(|d| d.split_ascii_whitespace().next().is_some_and(|n| n.eq_ignore_ascii_case(name)));
    named(feature).or_else(|| network_alias(feature).and_then(named))
}

/// What the document of `child_origin` in a frame of another process gets
/// from above, for the browser to decide. `ancestors` are the origins of its
/// ancestor documents, nearest first; `containers` those of the owning
/// renderer (the first `containers.len()` ancestors). `owner` is what the
/// browser gave the owning renderer's root and `owner_header` the header it
/// saw for that document, if it saw the response. The child's own header is
/// not applied here. Anything that does not add up gets nothing.
pub fn delegated_features(owner: FeatureSet, owner_header: Option<&str>, containers: &[FrameContainer], ancestors: &[String], child_origin: &str) -> FeatureSet {
    if containers.is_empty() || containers.len() > ancestors.len() { return 0; }
    let mut set = owner & ALL_FEATURES;
    for (level, container) in containers.iter().enumerate().rev() {
        let parent_origin = &ancestors[level];
        let child = if level == 0 { child_origin } else { &ancestors[level - 1] };
        let root = level + 1 == containers.len();
        for &(feature, default_self) in POLICY_FEATURES {
            let Some((bit, _)) = feature_bit(feature) else { continue };
            if set & bit == 0 { continue; }
            let allow = container.allow.as_deref();
            let ok = |header| step_allows(feature, default_self, header, parent_origin, allow, container.allowfullscreen, &container.declared_origin, child);
            // The browser's record of the root's header narrows the reported one.
            if !ok(container.header.as_deref()) || (root && owner_header.is_some() && !ok(owner_header)) {
                set &= !bit;
            }
        }
    }
    set
}

/// `set` as the document itself may use it, its own header applied.
pub fn own_features(set: FeatureSet, header: Option<&str>, origin: &str) -> FeatureSet {
    POLICY_FEATURES.iter().filter_map(|&(feature, default_self)| {
        let (bit, _) = feature_bit(feature)?;
        (set & bit != 0 && header_allows(header, feature, origin, origin, default_self)).then_some(bit)
    }).fold(0, |a, b| a | b)
}

#[derive(Debug, PartialEq)]
pub(crate) enum Item {
    Star,
    SelfOrigin,
    Src,
    Origin(String),
}

/// Split at `sep` outside parentheses and double quotes.
fn split_top(text: &str, sep: char) -> Vec<&str> {
    let (mut out, mut depth, mut quoted, mut start) = (Vec::new(), 0i32, false, 0usize);
    for (i, c) in text.char_indices() {
        match c {
            '"' => quoted = !quoted,
            '(' if !quoted => depth += 1,
            ')' if !quoted => depth -= 1,
            c if c == sep && !quoted && depth == 0 => {
                out.push(&text[start..i]);
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    out.push(&text[start..]);
    out
}

fn item(token: &str) -> Option<Item> {
    let t = token.trim();
    Some(match t {
        "*" => Item::Star,
        "self" | "'self'" => Item::SelfOrigin,
        "src" | "'src'" => Item::Src,
        "'none'" | "none" => return None,
        _ => Item::Origin(t.trim_matches('"').trim_end_matches('/').to_ascii_lowercase()),
    })
}

/// The header's dictionary: feature -> allowlist (empty: `()`, nobody).
pub(crate) fn parse_header(header: &str) -> HashMap<String, Vec<Item>> {
    let mut out = HashMap::new();
    for member in split_top(header, ',') {
        let Some((name, value)) = member.split_once('=') else { continue };
        let (name, value) = (name.trim().to_ascii_lowercase(), value.trim());
        let inner = value.strip_prefix('(').and_then(|v| v.split_once(')')).map(|(v, _)| v).unwrap_or(value);
        let items = inner.split_ascii_whitespace().filter_map(item).collect();
        out.insert(name, items);
    }
    out
}

/// The same origin. The serialization "null" stands for any opaque origin,
/// so it is never equal to anything, itself included; an opaque origin that
/// is to be recognized comes as `null#<id>` (see `frames::policy_origin`).
fn same(a: &str, b: &str) -> bool {
    a == b && a != "null"
}

/// Does an allowlist entry naming `listed` cover `origin`? An opaque origin
/// is covered by no written one.
fn names(listed: &str, origin: &str) -> bool {
    !is_opaque_origin(origin) && listed == origin.to_ascii_lowercase()
}

/// Does the document's own header enable `feature` for `origin`?
pub(crate) fn header_allows(header: Option<&str>, feature: &str, origin: &str, document_origin: &str, default_self: bool) -> bool {
    match header.map(parse_header).and_then(|mut m| {
        m.remove(feature).or_else(|| network_alias(feature).and_then(|alias| m.remove(alias)))
    }) {
        None => !default_self || same(origin, document_origin),
        Some(items) => items.iter().any(|i| match i {
            Item::Star => true,
            Item::SelfOrigin => same(origin, document_origin),
            Item::Src => false,
            Item::Origin(o) => names(o, origin),
        }),
    }
}

/// Does the frame's `allow` attribute enable `feature` for the document in
/// it (`child_origin`) embedded by a document of `parent_origin`?
/// `declared_origin` is the one the element names for its document (`'src'`,
/// which a bare entry means too): a document that navigated elsewhere does
/// not keep what was delegated.
pub(crate) fn container_allows(allow: Option<&str>, feature: &str, parent_origin: &str, child_origin: &str, declared_origin: &str, default_self: bool) -> bool {
    let found = allow.and_then(|a| directive(a, feature));
    let Some(directive) = found else { return !default_self || same(child_origin, parent_origin) };
    let is_src = || match is_opaque_origin(declared_origin) {
        true => is_opaque_origin(child_origin),
        false => same(child_origin, declared_origin),
    };
    let values: Vec<&str> = directive.split_ascii_whitespace().skip(1).collect();
    if values.is_empty() {
        return is_src();
    }
    values.iter().any(|v| match item(v) {
        Some(Item::Star) => true,
        Some(Item::Src) => is_src(),
        Some(Item::SelfOrigin) => same(child_origin, parent_origin),
        Some(Item::Origin(o)) => names(&o, child_origin),
        None => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_and_allow_attribute() {
        let h = Some("camera=(), geolocation=(self \"https://a.test\"), web-share=*");
        assert!(!header_allows(h, "camera", "https://x.test", "https://x.test", true));
        assert!(header_allows(h, "geolocation", "https://a.test", "https://x.test", true));
        assert!(header_allows(h, "geolocation", "https://x.test", "https://x.test", true));
        assert!(!header_allows(h, "geolocation", "https://b.test", "https://x.test", true));
        assert!(header_allows(h, "web-share", "https://b.test", "https://x.test", true));
        // Undeclared: the default allowlist.
        assert!(header_allows(None, "camera", "https://x.test", "https://x.test", true));
        assert!(!header_allows(None, "camera", "https://y.test", "https://x.test", true));
        assert!(header_allows(None, "sync-xhr", "https://y.test", "https://x.test", false));
        let allow = Some("camera 'self'; microphone *; web-share https://c.test; geolocation 'none'; fullscreen");
        let at = |feature, child| container_allows(allow, feature, "https://p.test", child, "https://c.test", true);
        assert!(at("camera", "https://p.test"));
        assert!(!at("camera", "https://c.test"));
        assert!(at("microphone", "https://c.test"));
        assert!(at("web-share", "https://c.test"));
        assert!(!at("geolocation", "https://p.test"));
        assert!(at("fullscreen", "https://c.test"));
        assert!(!container_allows(None, "camera", "https://p.test", "https://c.test", "https://c.test", true));
        assert!(container_allows(None, "camera", "https://p.test", "https://p.test", "https://c.test", true));
    }

    #[test]
    fn a_bare_entry_and_src_cover_the_declared_origin_only() {
        for allow in ["camera", "camera 'src'", "camera src"] {
            let at = |child, declared| container_allows(Some(allow), "camera", "https://p.test", child, declared, true);
            assert!(at("https://c.test", "https://c.test"), "{allow}");
            assert!(!at("https://evil.test", "https://c.test"), "{allow}");
            assert!(!at("https://p.test", "https://c.test"), "{allow}");
            assert!(!at("null#4", "https://c.test"), "{allow}");
            assert!(!at("https://c.test", "null"), "{allow}");
            assert!(at("null#4", "null"), "{allow}");
        }
        assert!(container_allows(Some("camera *"), "camera", "https://p.test", "https://evil.test", "https://c.test", true));
    }

    fn container(allow: &str, declared: &str) -> FrameContainer {
        FrameContainer { allow: (!allow.is_empty()).then(|| allow.into()), declared_origin: declared.into(), ..Default::default() }
    }

    fn has(set: FeatureSet, feature: &str) -> bool {
        set & feature_bit(feature).unwrap().0 != 0
    }

    const TOP: &str = "https://p.test";
    const CHILD: &str = "https://c.test";

    #[test]
    fn frame_network_policy_uses_the_final_origin_and_can_only_tighten() {
        use rabbithole_net::{local_network::Restrictions, Url};
        let child = |allow: &str| NetworkPolicy {
            container: Some(Box::new((TOP.into(), container(allow, CHILD)))),
            ..Default::default()
        };
        let mut policy = child("local-network");
        policy.bind(&Url::parse_absolute(CHILD).unwrap(), &[]);
        assert_eq!(policy.restrictions, Restrictions { deny_local: false, deny_loopback: true });
        let mut moved = child("local-network");
        moved.bind(&Url::parse_absolute("https://third.test/").unwrap(), &[]);
        assert!(moved.restrictions.deny_local && moved.restrictions.deny_loopback);
        let mut nested = child("local-network-access *");
        nested.restrictions = policy.restrictions;
        nested.bind(&Url::parse_absolute(CHILD).unwrap(), &[("Permissions-Policy".into(), "local-network=()".into())]);
        assert!(nested.restrictions.deny_local && nested.restrictions.deny_loopback);
        let mut inherited = child("local-network 'none'");
        inherited.bind(&Url::parse_absolute("about:srcdoc").unwrap(), &[]);
        assert_eq!(inherited.restrictions, Restrictions { deny_local: true, deny_loopback: false });
    }

    #[test]
    fn network_features_default_to_self_and_can_be_delegated_separately() {
        let delegated = |allow, header| delegated_features(ALL_FEATURES, header, &[container(allow, CHILD)], &[TOP.into()], CHILD);
        let neither = delegated("", None);
        assert!(!has(neither, "local-network") && !has(neither, "loopback-network"));
        let local = delegated("local-network", None);
        assert!(has(local, "local-network") && !has(local, "loopback-network"));
        let both = delegated("local-network-access", None);
        assert!(has(both, "local-network") && has(both, "loopback-network"));
        let one = delegated("local-network-access", Some("local-network=()"));
        assert!(!has(one, "local-network") && has(one, "loopback-network"));
        let none = own_features(both, Some("local-network-access=()"), CHILD);
        assert!(!has(none, "local-network") && !has(none, "loopback-network"));
    }

    #[test]
    fn a_remote_document_gets_only_what_every_level_delegates() {
        assert!(POLICY_FEATURES.len() < 64);
        let one = [TOP.to_string()];
        let of = |c: FrameContainer, child: &str| delegated_features(ALL_FEATURES, None, &[c], &one, child);
        let set = of(container("autoplay; camera", CHILD), CHILD);
        assert!(has(set, "autoplay") && has(set, "camera") && has(set, "sync-xhr"));
        assert!(!has(set, "microphone") && !has(set, "fullscreen") && !has(set, "clipboard-write"));
        // Navigated to another site: a bare entry does not follow.
        assert!(!has(of(container("camera", CHILD), "https://evil.test"), "camera"));
        assert!(has(of(container("camera *", CHILD), "https://evil.test"), "camera"));
        // allowfullscreen, unless allow speaks of it.
        let fs = |allow: &str| FrameContainer { allowfullscreen: true, ..container(allow, CHILD) };
        assert!(has(of(fs(""), "https://evil.test"), "fullscreen"));
        assert!(has(of(fs("autoplay; fullscreen"), CHILD), "fullscreen"));
        assert!(!has(of(fs("fullscreen"), "https://evil.test"), "fullscreen"));
        assert!(!has(of(fs("fullscreen 'none'"), CHILD), "fullscreen"));
    }

    #[test]
    fn the_owner_cannot_delegate_what_it_lacks() {
        let one = [TOP.to_string()];
        let lying = FrameContainer { allowfullscreen: true, ..container("camera *; fullscreen *", CHILD) };
        let of = |owner, header, c: &FrameContainer| delegated_features(owner, header, std::slice::from_ref(c), &one, CHILD);
        // The browser's header of the owner wins over the reported one.
        let set = of(ALL_FEATURES, Some("camera=(), fullscreen=(self)"), &lying);
        assert!(!has(set, "camera") && !has(set, "fullscreen"));
        // And what the owner was itself not given is not passed on.
        let owner = ALL_FEATURES & !feature_bit("camera").unwrap().0;
        assert!(!has(of(owner, None, &lying), "camera"));
        assert_eq!(of(0, None, &lying), 0);
        // A reported header narrows when the browser saw none.
        let reported = FrameContainer { header: Some("camera=()".into()), ..lying.clone() };
        assert!(!has(of(ALL_FEATURES, None, &reported), "camera"));
        // A header that lists the child but not the parent delegates nothing.
        assert!(!has(of(ALL_FEATURES, Some("camera=(\"https://c.test\")"), &lying), "camera"));
        assert!(has(of(ALL_FEATURES, Some("camera=(self \"https://c.test\")"), &lying), "camera"));
        // Missing or inconsistent data.
        assert_eq!(delegated_features(ALL_FEATURES, None, &[], &one, CHILD), 0);
        assert_eq!(delegated_features(ALL_FEATURES, None, &[lying.clone(), lying.clone()], &one, CHILD), 0);
        assert!(!has(delegated_features(ALL_FEATURES, None, &[container("", "")], &one, CHILD), "camera"));
    }

    #[test]
    fn a_local_chain_is_judged_at_each_level() {
        // Top p -> local same-site s -> remote c.
        let chain = ["https://s.p.test".to_string(), TOP.to_string()];
        let inner = container("camera", CHILD);
        let outer = container("camera", "https://s.p.test");
        let of = |levels: &[FrameContainer]| delegated_features(ALL_FEATURES, None, levels, &chain, CHILD);
        assert!(has(of(&[inner.clone(), outer.clone()]), "camera"));
        assert!(!has(of(&[inner.clone(), container("", "https://s.p.test")]), "camera"));
        assert!(!has(of(&[container("", CHILD), outer]), "camera"));
        let own = own_features(of(&[inner.clone(), container("camera; fullscreen", "https://s.p.test")]), Some("camera=()"), CHILD);
        assert!(!has(own, "camera") && has(own, "sync-xhr"));
    }

    #[test]
    fn opaque_origins_never_match_by_their_serialization() {
        let at = |allow, parent, child| container_allows(allow, "camera", parent, child, "https://c.test", true);
        assert!(!at(Some("camera 'self'"), "null", "null"));
        assert!(!at(Some("camera null"), "https://p.test", "null#4"));
        assert!(!at(Some("camera \"null\""), "https://p.test", "null"));
        assert!(!at(None, "null", "null"));
        // An inherited opaque origin is the same one.
        assert!(at(None, "null#2", "null#2"));
        assert!(!at(None, "null#2", "null#3"));
        assert!(!header_allows(None, "camera", "null", "null", true));
        assert!(!header_allows(Some("camera=self"), "camera", "null", "null", true));
        assert!(!header_allows(Some("camera=(\"null\")"), "camera", "null#4", "https://p.test", true));
        assert!(header_allows(None, "camera", "null#2", "null#2", true));
    }
}
