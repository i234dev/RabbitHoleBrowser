//! What of a response crosses to a renderer. The browser decides.

use rabbithole_engine::net::BrokeredResponse;

/// The headers that cross. Cookies are the browser's alone.
pub(super) fn trim_headers(response: &mut BrokeredResponse) {
    response.headers.retain(|(name, _)| !name.eq_ignore_ascii_case("set-cookie") && !name.eq_ignore_ascii_case("set-cookie2"));
}
