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
    // The engine's loaders set `referer` to the page URL on subresource
    // requests (the referrer policy is applied later, inside `Fetcher::run`,
    // so `no-referrer` pages are still covered); `initiator` is set by
    // script-originated requests.
    let Some(initiator) = req
        .initiator
        .as_ref()
        .or(req.referer.as_ref())
        .filter(|i| i.is_http())
    else {
        return false;
    };
    if !req.url.is_http() || same_origin(initiator, &req.url) {
        return false;
    }
    decide(&req.url, initiator, request_type(req.dest))
}

/// The same for a WebSocket handshake to `url` (`ws:` or `wss:`).
pub(crate) fn should_block_websocket(url: &Url, initiator: Option<&Url>) -> bool {
    let Some(initiator) = initiator.filter(|i| i.is_http()) else {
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
/// them and install them under `<profile_dir>/filters/`; the process-wide
/// engine is rebuilt from them. Returns, per list, its new `! Version:` or
/// the reason it was not updated. Blocking: run it on a worker thread.
pub fn download_lists(
    fetcher: &Fetcher,
    profile_dir: &Path,
) -> Vec<(&'static str, Result<String, String>)> {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn sub(url: &str, from: &str, dest: Destination) -> Request {
        let mut r = Request::get(u(url));
        r.dest = dest;
        r.initiator = Some(u(from));
        r
    }

    #[test]
    fn fast_paths_skip_the_engine() {
        rabbithole_adblock::ensure_ready();
        // Navigations are never blocked.
        let mut nav = Request::get(u("https://doubleclick.net/"));
        nav.initiator = Some(u("https://page.test/"));
        assert!(!should_block(&nav));
        // No initiator, or a non-http initiator (about:, rabbithole:): exempt.
        let mut r = Request::get(u(
            "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js",
        ));
        r.dest = Destination::Script;
        assert!(!should_block(&r));
        r.initiator = Some(u("about:home"));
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
