//! Which renderer process a document belongs in under the site process model.
//! Pure decisions, no processes: the browser (`gui/mod.rs`)
//! asks these before it sends a navigation to a tab and when a document
//! commits, and `host` uses the keys to share processes. See
//! docs/multiprocess.md ("Process model").

use rabbithole_engine::net::{site_key, Url};

/// The key of the process that shows the pages the browser generates itself
/// (home, settings, error pages). Never shared with web content.
pub const INTERNAL: &str = "internal:";
/// A local selection uses a private renderer, never a shared filesystem grant.
pub const FILE: &str = "file://";
/// The key of documents without a site (`data:`, `blob:`, `javascript:`...).
/// Each of them gets a process of its own, which is never shared.
pub const OPAQUE: &str = "opaque:";

/// Are site-bound renderer processes enabled?
pub fn active() -> bool {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    return super::host::site_mode();
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android", windows)))]
    false
}

/// A key that names no site: nothing else joins a process with this key.
pub fn is_opaque(key: &str) -> bool {
    key.starts_with(OPAQUE)
}

/// A full pool is a recoverable browser decision, never a renderer crash.
pub const FULL: &str = "Site process limit reached";

pub fn can_start(tab: u64, epoch: u64, key: Option<&str>) -> bool {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    return super::host::can_start_site(tab, epoch, key);
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android", windows)))]
    { let _ = (tab, epoch, key); true }
}

/// `can_start` for an embedded document of page `partition`.
pub fn can_start_frame(tab: u64, epoch: u64, key: &str, partition: u64) -> bool {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    return super::host::can_start_frame(tab, epoch, key, partition);
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android", windows)))]
    { let _ = (tab, epoch, key, partition); true }
}

/// The document of a frame was dropped (see `host::frame_left`).
pub fn frame_left(tab: u64, epoch: u64) {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    super::host::frame_left(tab, epoch);
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android", windows)))]
    let _ = (tab, epoch);
}

/// Whether a sandboxed frame only has to wait for processes that are leaving.
pub fn opaque_place_is_coming(tab: u64, epoch: u64, partition: u64) -> bool {
    frame_place_is_coming(tab, epoch, OPAQUE, partition)
}

/// The same for a frame with this key.
pub fn frame_place_is_coming(tab: u64, epoch: u64, key: &str, partition: u64) -> bool {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    return super::host::frame_place_is_coming(tab, epoch, key, partition);
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android", windows)))]
    { let _ = (tab, epoch, key, partition); false }
}

/// Let one more page have a process than the limit allows: every tab that has
/// one holds the user's work. False when no more can be lent.
pub fn lend_place() -> bool {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    return super::host::lend_place();
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android", windows)))]
    false
}

/// Take back the lent places nobody uses. True while there are pages over the limit.
pub fn take_places_back() -> bool {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    return super::host::take_places_back();
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android", windows)))]
    false
}

/// Poll `can_start` until it holds or `timeout` passes. A renderer that lost
/// its last tab leaves the pool asynchronously, in the host's forwarder thread.
pub fn wait_admission(tab: u64, epoch: u64, key: Option<&str>, timeout: std::time::Duration) -> bool {
    wait_until(timeout, || can_start(tab, epoch, key))
}

/// Poll `admitted` every few milliseconds until it holds or `timeout` passes.
pub fn wait_until(timeout: std::time::Duration, mut admitted: impl FnMut() -> bool) -> bool {
    let end = std::time::Instant::now() + timeout;
    loop {
        if admitted() {
            return true;
        }
        if std::time::Instant::now() >= end {
            return false;
        }
        #[cfg(test)]
        SLEEPS.with(|n| n.set(n.get() + 1));
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[cfg(test)]
rabbithole_tls::thread_local! {
    /// How often this thread slept in `wait_until`.
    pub static SLEEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Each cross-process handoff starts a new fetch. Bound the total number
/// of handoffs too, including a chain that alternates between two sites.
pub fn handoffs(previous: u8, redirected: bool) -> Option<u8> {
    if !redirected {
        return Some(0);
    }
    previous.checked_add(1).filter(|n| *n < 20)
}

/// Same-document history updates bypass a normal navigation. A site key
/// alone is too broad (subdomains and ports can share one process).
pub fn same_document_url(current: Option<&Url>, next: &Url) -> bool {
    let Some(current) = current else { return false };
    if Url::parse_absolute(&next.to_string()).as_ref() != Some(next) {
        return false;
    }
    if !current.is_http() {
        return rabbithole_engine::script::can_rewrite_url(current, next);
    }
    next.has_host && !next.opaque_path && !next.host.is_empty()
        && current.scheme == next.scheme && current.host == next.host && current.port == next.port
        && current.username == next.username && current.password == next.password
}

/// The key of the process a document at `url` belongs in. `about:` and
/// `rabbithole:` pages are generated by the browser; everything else follows
/// [`site_key`].
pub fn key_for_url(url: &Url) -> String {
    match url.scheme.as_str() {
        "about" | "rabbithole" => INTERNAL.to_string(),
        _ => site_key(url),
    }
}

/// Explicit Android VIEW navigation must include a web scheme and authority.
/// Reject ambiguous forms before using the browser's canonical representation.
#[cfg(any(target_os = "android", test))]
pub fn external_web_link(input: &str) -> Option<String> {
    let (scheme, rest) = input.split_once("://")?;
    if !(scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
        || rest.starts_with('/') || input.contains('\\')
        || input.chars().any(|c| c.is_ascii_control() || c == ' ')
    {
        return None;
    }
    let url = Url::parse_absolute(input)?;
    (url.is_http() && url.has_host && !url.host.is_empty()).then(|| url.to_string())
}

/// Does a navigation to `target` need a new process, and for which key?
/// `current` is the key the tab's renderer was started for (`None`: a process
/// without a key, like an opaque one); `loaded` says the tab already showed a
/// document (a fresh tab started for an opaque document may load it where it
/// is). Same-site navigations return `None`.
pub fn navigation_swap(current: Option<&str>, target: &Url, loaded: bool) -> Option<String> {
    let want = key_for_url(target);
    let current = current.unwrap_or(OPAQUE);
    if is_opaque(&want) {
        // Opaque documents are never shared: each navigation to one gets a
        // process of its own, except into the fresh one made for it.
        return if is_opaque(current) && !loaded { None } else { Some(want) };
    }
    (want != current).then_some(want)
}

/// The UI may correct an unexpected cross-site commit once for a GET.
/// A body or a second mismatch must stop rather than be replayed.
pub fn commit_swap(current: Option<&str>, committed: &Url, generated: bool) -> Option<String> {
    if generated || !matches!(committed.scheme.as_str(), "http" | "https" | "file") {
        return None;
    }
    let want = key_for_url(committed);
    (Some(want.as_str()) != current).then_some(want)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse_absolute(s).unwrap()
    }

    #[test]
    fn preview_view_links_require_explicit_web_addresses() {
        assert_eq!(external_web_link("HTTPS://EXAMPLE.TEST").as_deref(), Some("https://example.test/"));
        let link = "http://127.0.0.1:8765/test?q=a%20b#x";
        assert_eq!(external_web_link(link).as_deref(), Some(link));
        for raw in ["", "example.test", "https:", "https:///example.test", "https://", "http://?q",
            "https://ex ample.test", "https://ex\nample.test", "http://a\\b", "file:///test",
            "about:settings", "rabbithole://internal/", "javascript:void(0)", "data:text/plain,x"] {
            assert_eq!(external_web_link(raw), None, "{raw:?}");
        }
    }

    #[test]
    fn same_document_changes_keep_the_committed_origin_and_credentials() {
        let current = u("https://a.example.test/app");
        assert!(same_document_url(Some(&current), &u("https://a.example.test/next?q=1#c")));
        assert!(!same_document_url(None, &current));
        for other in ["http://a.example.test/", "https://a.example.test:8443/", "https://b.example.test/",
            "https://user@a.example.test/", "about:settings", "rabbithole://internal/"] {
            assert!(!same_document_url(Some(&current), &u(other)));
        }
        let mut malformed = current.clone();
        malformed.path = "?not-a-path".to_string();
        assert!(!same_document_url(Some(&current), &malformed));
        let internal = u("about:home");
        assert!(same_document_url(Some(&internal), &u("about:home#features")));
        assert!(!same_document_url(Some(&internal), &u("about:settings")));
        assert!(!same_document_url(Some(&u("data:text/plain,x")), &u("data:text/plain,y")));
        assert!(same_document_url(Some(&u("file:///d/a.html")), &u("file:///d/a.html?q=1#c")));
        assert!(!same_document_url(Some(&u("file:///d/a.html")), &u("file:///d/b.html")));
    }

    #[test]
    fn keys_follow_site_key_and_internal_pages() {
        assert_eq!(key_for_url(&u("https://www.example.test/a")), "https://example.test");
        assert_eq!(key_for_url(&u("http://127.0.0.1:8080/")), "http://127.0.0.1");
        assert_eq!(key_for_url(&u("file:///tmp/x.html")), "file://");
        assert_eq!(key_for_url(&u("about:home")), INTERNAL);
        assert_eq!(key_for_url(&u("about:blank")), INTERNAL);
        assert_eq!(key_for_url(&u("rabbithole://history/clear")), INTERNAL);
        assert_eq!(key_for_url(&u("data:text/html,hi")), OPAQUE);
        assert_eq!(key_for_url(&u("blob:https://example.test/id")), OPAQUE);
    }

    #[test]
    fn same_site_navigation_keeps_the_process() {
        let cur = Some("https://example.test");
        assert_eq!(navigation_swap(cur, &u("https://example.test/b"), true), None);
        assert_eq!(navigation_swap(cur, &u("https://www.example.test/b?x#y"), true), None);
        assert_eq!(navigation_swap(cur, &u("https://example.test:8443/"), true), None);
        assert_eq!(navigation_swap(Some("internal:"), &u("about:settings"), true), None);
        assert_eq!(navigation_swap(Some("file://"), &u("file:///etc/other.html"), true), None);
    }

    #[test]
    fn cross_site_navigation_needs_the_target_key() {
        let cur = Some("https://example.test");
        assert_eq!(navigation_swap(cur, &u("https://other.test/"), true).as_deref(), Some("https://other.test"));
        assert_eq!(navigation_swap(cur, &u("http://example.test/"), true).as_deref(), Some("http://example.test"));
        assert_eq!(navigation_swap(cur, &u("about:home"), true).as_deref(), Some(INTERNAL));
        assert_eq!(navigation_swap(Some(INTERNAL), &u("https://example.test/"), true).as_deref(), Some("https://example.test"));
        assert_eq!(navigation_swap(cur, &u("file:///tmp/a.html"), true).as_deref(), Some("file://"));
        assert_eq!(navigation_swap(Some("http://localhost"), &u("http://127.0.0.1/"), false).as_deref(), Some("http://127.0.0.1"));
        // A tab without a key (popup without opener) moves to any site.
        assert_eq!(navigation_swap(None, &u("https://example.test/"), false).as_deref(), Some("https://example.test"));
    }

    #[test]
    fn opaque_documents_get_fresh_processes() {
        let data = u("data:text/html,x");
        // A fresh tab started for it keeps its process; later ones move.
        assert_eq!(navigation_swap(Some(OPAQUE), &data, false), None);
        assert_eq!(navigation_swap(None, &data, false), None);
        assert_eq!(navigation_swap(Some(OPAQUE), &data, true).as_deref(), Some(OPAQUE));
        assert_eq!(navigation_swap(Some("https://example.test"), &data, false).as_deref(), Some(OPAQUE));
        assert_eq!(navigation_swap(Some(INTERNAL), &data, true).as_deref(), Some(OPAQUE));
    }

    #[test]
    fn a_commit_on_another_site_requires_a_new_renderer() {
        let cur = Some("https://example.test");
        let target = u("https://other.test/landing");
        assert_eq!(commit_swap(cur, &target, false).as_deref(), Some("https://other.test"));
        assert_eq!(commit_swap(cur, &u("https://www.example.test/x"), false), None);
        assert_eq!(commit_swap(Some(INTERNAL), &target, true), None);
        for url in ["about:blank", "data:text/html,x", "blob:https://other.test/x"] {
            assert_eq!(commit_swap(cur, &u(url), false), None);
        }
        assert_eq!(commit_swap(Some(INTERNAL), &target, false).as_deref(), Some("https://other.test"));
        assert_eq!(commit_swap(None, &target, false).as_deref(), Some("https://other.test"));
        assert_eq!(commit_swap(Some("http://localhost"), &u("http://127.0.0.1:9/"), false).as_deref(), Some("http://127.0.0.1"));
    }

    #[test]
    fn history_updates_cannot_cross_an_origin_or_change_a_local_document() {
        let old = u("https://a.example.test/path");
        assert!(same_document_url(Some(&old), &u("https://a.example.test/next?q=1#fragment")));
        for other in ["http://a.example.test/", "https://a.example.test:81/", "https://b.example.test/", "about:settings"] {
            assert!(!same_document_url(Some(&old), &u(other)));
        }
        let internal = u("about:home");
        assert!(same_document_url(Some(&internal), &u("about:home#top")));
        assert!(!same_document_url(Some(&internal), &u("about:settings")));
        assert!(!same_document_url(None, &old));
    }

    #[test]
    fn handoffs_are_bounded_and_reset_on_user_navigation() {
        assert_eq!(handoffs(19, false), Some(0));
        assert_eq!(handoffs(18, true), Some(19));
        assert_eq!(handoffs(19, true), None);
        assert_eq!(handoffs(u8::MAX, true), None);
    }
}
