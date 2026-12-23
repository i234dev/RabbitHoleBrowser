//! Glue between the fetcher and the `rabbithole_adblock` engine.
//!
//! A subresource request is checked only when all of these hold, tested in
//! this order so the common case costs a few comparisons and no allocation:
//! it is not a top-level document, its initiator is an http(s) page (pages
//! such as `about:` and `rabbithole://` are exempt), the request is not
//! same-origin with that page, and its URL is http(s) or ws(s).

use crate::fetch::{is_tracker_host, Destination, FetchError, Fetcher, Request};
use crate::url::Url;
use rabbithole_adblock::{RequestInfo, RequestType};
use std::path::Path;

/// Start building the filter engine on a background thread (idempotent).
/// Requests made before it is ready fall back to a small domain list.
pub fn preload() {
    rabbithole_adblock::start_background_load();
}

/// Is the full filter engine built? Starts loading it if needed.
pub fn engine_ready() -> bool {
    rabbithole_adblock::engine().is_some()
}

/// Build the filter engine now and wait for it (command-line tools and
/// measurements that must not run with the fallback list).
pub fn wait_until_ready() {
    rabbithole_adblock::ensure_ready();
}

fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme == b.scheme
        && a.host == b.host
        && a.port.or(a.default_port()) == b.port.or(b.default_port())
}

fn request_type(dest: Destination) -> RequestType {
    match dest {
        Destination::Image => RequestType::Image,
        Destination::Style => RequestType::Stylesheet,
        Destination::Script
        | Destination::Worker
        | Destination::SharedWorker
        | Destination::AudioWorklet
        | Destination::PaintWorklet => RequestType::Script,
        Destination::Font => RequestType::Font,
        Destination::Audio | Destination::Video => RequestType::Media,
        Destination::Empty => RequestType::XmlHttpRequest,
        Destination::Frame | Destination::IFrame => RequestType::SubDocument,
        Destination::Document => RequestType::Document,
    }
}

fn decide(url: &Url, initiator: &Url, ty: RequestType) -> bool {
    match rabbithole_adblock::engine() {
        Some(engine) => {
            let third_party = crate::site_of(&initiator.host) != crate::site_of(&url.host);
            let full = url.to_string();
            let host = url.host.trim_end_matches('.').to_ascii_lowercase();
            let info = RequestInfo {
                url: &full,
                url_host: &host,
                source_host: &initiator.host,
                request_type: ty,
                third_party,
            };
            engine.check(&info).blocked
        }
        // The engine is still being built: only the tiny fallback list.
        None => is_tracker_host(&url.host),
    }
}

/// Should the fetcher refuse this request as an ad or tracker request?
/// (The caller has checked `Fetcher::block_trackers`.)
pub(crate) fn should_block(req: &Request) -> bool {
    if req.dest == Destination::Document {
        return false;
    }
    // The page the request is made for, also a sandboxed one.
    let Some(initiator) = req.client().creator().filter(|i| i.is_http()) else {
        return false;
    };
    if !req.url.is_http() || same_origin(initiator, &req.url) {
        return false;
    }
    decide(&req.url, initiator, request_type(req.dest))
}

/// The same for a WebSocket handshake to `url` (`ws:` or `wss:`).
pub(crate) fn should_block_websocket(url: &Url, client: &crate::Initiator) -> bool {
    let Some(initiator) = client.creator().filter(|i| i.is_http()) else {
        return false;
    };
    // Hosts only: the scheme differs between `https:` and `wss:`, so a
    // same-origin comparison would never hold. A socket to another port of
    // the page's own host is therefore also treated as first-party.
    if initiator.host == url.host {
        return false;
    }
    decide(url, initiator, RequestType::WebSocket)
}

/// Download the bundled lists' current versions with `fetcher`, validate
/// them and install them under `<profile_dir>/filters/`. If the engine is
/// loaded, it is rebuilt from the selected lists. Returns each `! Version:` or
/// the reason it was not updated. Blocking: run it on a worker thread.
pub fn download_lists(
    fetcher: &Fetcher,
    profile_dir: &Path,
) -> Vec<(&'static str, Result<String, String>)> {
    if fetcher.network_broker.is_some() {
        // List updates write the profile directory: browser process only.
        return rabbithole_adblock::LISTS.iter().map(|(name, _)| (*name, Err("filter lists are updated by the browser process".to_string()))).collect();
    }
    rabbithole_adblock::LISTS
        .iter()
        .map(|(name, url)| {
            let result = (|| {
                let u = Url::parse(url).ok_or_else(|| format!("bad URL {url}"))?;
                let r = fetcher.fetch(&u).map_err(|e: FetchError| e.to_string())?;
                if r.status != 200 {
                    return Err(format!("HTTP {}", r.status));
                }
                let text = String::from_utf8(r.body).map_err(|_| "not UTF-8".to_string())?;
                rabbithole_adblock::install_downloaded(profile_dir, name, &text)
            })();
            (*name, result)
        })
        .collect()
}

/// Register the directory for newer downloaded lists before the first build.
pub fn configure_profile(profile_dir: &Path) {
    rabbithole_adblock::configure_profile(profile_dir);
}

/// The newer user copies of the filter lists in `<profile_dir>/filters/` as
/// `(name, text)`, for a process that cannot read the profile (see
/// [`set_list_overrides`]).
pub fn user_list_overrides(profile_dir: &Path) -> Vec<(String, String)> {
    rabbithole_adblock::user_list_overrides(profile_dir)
}

/// Use these list texts (and the bundled lists) when the filter engine is
/// first built, without reading the profile.
pub fn set_list_overrides(lists: Vec<(String, String)>) {
    rabbithole_adblock::set_list_overrides(lists);
}

/// One filter list as shown in the settings page.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ListInfo {
    pub name: &'static str,
    /// `! Version:` of the copy in use.
    pub version: String,
    /// `"bundled"` or `"downloaded YYYY-MM-DD"`.
    pub source: String,
    /// Network and cosmetic rules counted by the loaded engine, if any.
    pub rules: Option<usize>,
    /// Lines the engine skipped as unsupported.
    pub unsupported: Option<usize>,
}

/// `YYYY-MM-DD` of a Unix time (UTC).
pub fn civil_date(secs: u64) -> String {
    let z = (secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{:04}-{:02}-{:02}", y + (m <= 2) as i64, m, d)
}

/// Which copy of each list is in use (a newer valid downloaded copy in
/// `<profile_dir>/filters/` wins over the bundled one, as in the engine's
/// own selection) and what the engine made of it. Reads and decompresses
/// the lists: call it when the settings page is built, not per frame.
pub fn list_status(profile_dir: &Path) -> Vec<ListInfo> {
    let engine = rabbithole_adblock::loaded_engine();
    let dir = rabbithole_adblock::filters_dir(profile_dir);
    rabbithole_adblock::LISTS
        .iter()
        .enumerate()
        .map(|(i, (name, _))| {
            let bundled = rabbithole_adblock::bundled_list(name).unwrap_or_default();
            let bundled_v = rabbithole_adblock::list_version(&bundled).unwrap_or("").to_string();
            let path = dir.join(format!("{name}.txt"));
            let user = std::fs::read_to_string(&path).ok().and_then(|t| {
                rabbithole_adblock::validate_list(&t).ok()
            });
            let (version, source) = match user {
                Some(uv) if is_newer(&uv, &bundled_v) => {
                    let when = std::fs::metadata(&path)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| civil_date(d.as_secs()))
                        .unwrap_or_default();
                    (uv, format!("downloaded {when}").trim().to_string())
                }
                _ => (bundled_v, "bundled".to_string()),
            };
            let stats = engine.as_ref().and_then(|e| e.stats().lists.get(i).cloned());
            ListInfo {
                name,
                version,
                source,
                rules: stats.as_ref().map(|s| s.supported()),
                unsupported: stats.as_ref().map(|s| s.unsupported_total()),
            }
        })
        .collect()
}

fn is_newer(candidate: &str, than: &str) -> bool {
    match (candidate.parse::<u64>(), than.parse::<u64>()) {
        (Ok(a), Ok(b)) => a > b,
        _ => candidate > than,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_date_known_days() {
        assert_eq!(civil_date(0), "1970-01-01");
        assert_eq!(civil_date(1_765_238_400), "2025-12-09");
        assert_eq!(civil_date(951_782_400), "2000-02-29");
    }

    #[test]
    fn list_status_reports_bundled_without_profile_copies() {
        let dir = std::env::temp_dir().join(format!("rh-blocker-status-{}", std::process::id()));
        let info = list_status(&dir);
        assert_eq!(info.len(), rabbithole_adblock::LISTS.len());
        assert!(info.iter().all(|l| l.source == "bundled" && !l.version.is_empty()));
    }

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn sub(url: &str, from: &str, dest: Destination) -> Request {
        let mut r = Request::get(u(url));
        r.dest = dest;
        r.set_client(crate::Initiator::of(&u(from)));
        r
    }

    #[test]
    fn an_opaque_client_is_blocked_like_its_creator() {
        rabbithole_adblock::ensure_ready();
        let mut r = Request::get(u("https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js"));
        r.dest = Destination::Script;
        r.set_client(crate::Initiator::Opaque(Some(u("https://page.test/"))));
        assert!(should_block(&r));
        assert!(should_block_websocket(&u("wss://pagead2.googlesyndication.com/s"), r.client()) == should_block_websocket(&u("wss://pagead2.googlesyndication.com/s"), &crate::Initiator::of(&u("https://page.test/"))));
    }

    #[test]
    fn fast_paths_skip_the_engine() {
        rabbithole_adblock::ensure_ready();
        // Navigations are never blocked.
        let mut nav = Request::get(u("https://doubleclick.net/"));
        nav.set_client(crate::Initiator::of(&u("https://page.test/")));
        assert!(!should_block(&nav));
        // No initiator, or a non-http initiator (about:, rabbithole:): exempt.
        let mut r = Request::get(u(
            "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js",
        ));
        r.dest = Destination::Script;
        assert!(!should_block(&r));
        r.set_client(crate::Initiator::of(&u("about:home")));
        assert!(!should_block(&r));
        // Same origin: exempt, even for a host on a list.
        assert!(!should_block(&sub(
            "https://pagead2.googlesyndication.com/a.js",
            "https://pagead2.googlesyndication.com/",
            Destination::Script
        )));
        // Cross-origin tracker script: blocked.
        assert!(should_block(&sub(
            "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js",
            "https://news.test/",
            Destination::Script
        )));
        assert!(!should_block(&sub(
            "https://cdn.example.org/lib.js",
            "https://news.test/",
            Destination::Script
        )));
    }

    #[test]
    fn counter_and_error_text() {
        rabbithole_adblock::ensure_ready();
        let f = Fetcher::isolated();
        let req = sub(
            "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js",
            "https://news.test/",
            Destination::Script,
        );
        let e = f.request(&req).unwrap_err();
        assert_eq!(
            e.to_string(),
            "blocked ad/tracker host: pagead2.googlesyndication.com"
        );
        assert_eq!(
            f.blocked_requests
                .load(std::sync::atomic::Ordering::Relaxed),
            1
        );
    }
}
