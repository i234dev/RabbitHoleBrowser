//! What a renderer's request may ask for without a Fetch mode, and what of
//! the answer crosses back. The browser decides: the request and the claims
//! about its client come from a process that may run anything.

use rabbithole_engine::net::{cors, BrokeredResponse, Destination, RedirectMode, RequestMode};

use super::{Request, Url};

/// What element, font and media loaders (and their timing entries) read of
/// another origin's answer.
const READ_BY_LOADERS: &[&str] = &[
    "access-control-allow-credentials", "access-control-allow-origin", "content-encoding", "content-length",
    "content-range", "content-type", "timing-allow-origin", "x-content-type-options",
];

fn safelisted(name: &str, value: &[u8]) -> bool {
    cors::is_safelisted_request_header_bytes(name, value)
}

/// Some URL the response came through is not of `origin`.
fn leaves(origin: Option<&str>, response: &BrokeredResponse) -> bool {
    std::iter::once(&response.url).chain(&response.url_list).any(|url: &Url| origin != Some(url.origin().as_str()))
}

/// A subresource request without a mode is an element or media load: a GET
/// without a body, with no headers of its own towards another origin. A
/// `no-cors` request drops the headers a page could not have given it.
pub(super) fn limit_request(req: &mut Request) -> Result<(), &'static str> {
    if req.dest.is_navigation() {
        return Ok(());
    }
    match req.mode {
        Some(RequestMode::NoCors) => {
            req.headers.retain(|(name, value)| safelisted(name, value.as_bytes()));
            // A body's type travels beside the headers. The engine's own
            // policy violation report keeps its type: it follows no redirect,
            // so it stays on the origin it names.
            let report = req.redirect == RedirectMode::Error;
            if let Some(body) = &mut req.body {
                if !(report && body.content_type == "application/csp-report") && !safelisted("content-type", body.content_type.as_bytes()) {
                    body.content_type.clear();
                }
            }
        }
        None => {
            if !req.method.eq_ignore_ascii_case("GET") || req.body.is_some() {
                return Err("an element load may only GET");
            }
            // Forbidden names are removed before the transport.
            let own_headers = req.headers.iter().any(|(name, value)| !cors::is_forbidden_request_header(name) && !safelisted(name, value.as_bytes()));
            if req.client().origin() != Some(req.url.origin()) {
                if own_headers {
                    return Err("request headers on a cross-origin element load");
                }
                if !req.follow_redirects || req.redirect != RedirectMode::Follow {
                    return Err("redirect mode of a cross-origin element load");
                }
            } else if own_headers {
                // They may not follow a redirect to another origin.
                req.follow_redirects = false;
            }
        }
        Some(_) => {}
    }
    Ok(())
}

/// Fonts are CORS loads even without a mode (CSS Fonts 4, 4.9).
pub(super) fn cors_allows(req: &Request, response: &BrokeredResponse, opaque_frame: bool) -> bool {
    if req.mode.is_some() || req.dest != Destination::Font {
        return true;
    }
    if opaque_frame {
        return cors::cors_check(&response.headers, "null", false).is_ok();
    }
    // A sandboxed document may still load from the server it came from.
    let home = req.client().creator().map(Url::origin);
    if !leaves(home.as_deref(), response) {
        return true;
    }
    // Which credentials the font needs stays with the loader.
    [req.client().origin(), home].into_iter().any(|origin| cors::cors_check(&response.headers, origin.as_deref().unwrap_or("null"), false).is_ok())
}

/// The headers that cross. Cookies are the browser's alone.
pub(super) fn trim_headers(req: &Request, response: &mut BrokeredResponse) {
    response.headers.retain(|(name, _)| !name.eq_ignore_ascii_case("set-cookie") && !name.eq_ignore_ascii_case("set-cookie2"));
    if req.mode.is_none() && !req.dest.is_navigation() && leaves(req.client().origin().as_deref(), response) {
        response.headers.retain(|(name, _)| READ_BY_LOADERS.iter().any(|read| name.eq_ignore_ascii_case(read)));
    }
}
