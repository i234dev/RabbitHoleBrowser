//! Fetch-standard request semantics used by scripts: request modes,
//! credentials modes, redirect modes, referrer policies, CORS checks,
//! CORS preflight (with a preflight cache) and response filtering
//! (basic / cors / opaque / opaqueredirect).

use crate::url::Url;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Request mode (Fetch `request.mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestMode {
    Navigate,
    SameOrigin,
    NoCors,
    Cors,
}

impl RequestMode {
    pub fn as_str(self) -> &'static str {
        match self {
            RequestMode::Navigate => "navigate",
            RequestMode::SameOrigin => "same-origin",
            RequestMode::NoCors => "no-cors",
            RequestMode::Cors => "cors",
        }
    }

    pub fn parse(s: &str) -> Option<RequestMode> {
        Some(match s {
            "navigate" => RequestMode::Navigate,
            "same-origin" => RequestMode::SameOrigin,
            "no-cors" => RequestMode::NoCors,
            "cors" => RequestMode::Cors,
            _ => return None,
        })
    }
}

/// Credentials mode (Fetch `request.credentials`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CredentialsMode {
    Omit,
    #[default]
    SameOrigin,
    Include,
}

impl CredentialsMode {
    pub fn parse(s: &str) -> Option<CredentialsMode> {
        Some(match s {
            "omit" => CredentialsMode::Omit,
            "same-origin" => CredentialsMode::SameOrigin,
            "include" => CredentialsMode::Include,
            _ => return None,
        })
    }
}

/// Redirect mode (Fetch `request.redirect`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RedirectMode {
    #[default]
    Follow,
    Error,
    Manual,
}

impl RedirectMode {
    pub fn parse(s: &str) -> Option<RedirectMode> {
        Some(match s {
            "follow" => RedirectMode::Follow,
            "error" => RedirectMode::Error,
            "manual" => RedirectMode::Manual,
            _ => return None,
        })
    }
}

/// Response type (Fetch `response.type`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResponseType {
    Basic,
    Cors,
    Default,
    Opaque,
    OpaqueRedirect,
}

impl ResponseType {
    pub fn as_str(self) -> &'static str {
        match self {
            ResponseType::Basic => "basic",
            ResponseType::Cors => "cors",
            ResponseType::Default => "default",
            ResponseType::Opaque => "opaque",
            ResponseType::OpaqueRedirect => "opaqueredirect",
        }
    }
}

/// Referrer policy (W3C Referrer Policy).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReferrerPolicy {
    NoReferrer,
    NoReferrerWhenDowngrade,
    Origin,
    OriginWhenCrossOrigin,
    SameOrigin,
    StrictOrigin,
    /// The default in modern browsers.
    #[default]
    StrictOriginWhenCrossOrigin,
    UnsafeUrl,
}

impl ReferrerPolicy {
    /// Parse a policy token; for a `Referrer-Policy` header with several
    /// comma-separated tokens the last recognized one wins.
    pub fn parse(s: &str) -> Option<ReferrerPolicy> {
        s.split(',').filter_map(|t| ReferrerPolicy::parse_one(t.trim())).last()
    }

    /// The policy of a response's `Referrer-Policy` header lines
    /// (Referrer Policy §8.1): the last recognized token of the combined
    /// comma-separated list, or none when any token is not a valid
    /// `policy-token` (letters and `-`).
    pub fn from_header_values<'a>(values: impl IntoIterator<Item = &'a str>) -> Option<ReferrerPolicy> {
        let mut policy = None;
        for value in values {
            for token in value.split(',') {
                let token = token.trim_matches([' ', '\t']);
                if token.is_empty() {
                    continue;
                }
                if !token.bytes().all(|b| b.is_ascii_alphabetic() || b == b'-') {
                    return None;
                }
                if let Some(p) = ReferrerPolicy::parse_one(token) {
                    policy = Some(p);
                }
            }
        }
        policy
    }

    /// [`ReferrerPolicy::from_header_values`] over a response's headers.
    pub fn from_headers(headers: &[(String, String)]) -> Option<ReferrerPolicy> {
        ReferrerPolicy::from_header_values(headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("referrer-policy")).map(|(_, v)| v.as_str()))
    }

    fn parse_one(s: &str) -> Option<ReferrerPolicy> {
        Some(match s.to_ascii_lowercase().as_str() {
            "no-referrer" => ReferrerPolicy::NoReferrer,
            "no-referrer-when-downgrade" => ReferrerPolicy::NoReferrerWhenDowngrade,
            "origin" => ReferrerPolicy::Origin,
            "origin-when-cross-origin" => ReferrerPolicy::OriginWhenCrossOrigin,
            "same-origin" => ReferrerPolicy::SameOrigin,
            "strict-origin" => ReferrerPolicy::StrictOrigin,
            "strict-origin-when-cross-origin" => ReferrerPolicy::StrictOriginWhenCrossOrigin,
            "unsafe-url" => ReferrerPolicy::UnsafeUrl,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ReferrerPolicy::NoReferrer => "no-referrer",
            ReferrerPolicy::NoReferrerWhenDowngrade => "no-referrer-when-downgrade",
            ReferrerPolicy::Origin => "origin",
            ReferrerPolicy::OriginWhenCrossOrigin => "origin-when-cross-origin",
            ReferrerPolicy::SameOrigin => "same-origin",
            ReferrerPolicy::StrictOrigin => "strict-origin",
            ReferrerPolicy::StrictOriginWhenCrossOrigin => "strict-origin-when-cross-origin",
            ReferrerPolicy::UnsafeUrl => "unsafe-url",
        }
    }
}

fn is_downgrade(from: &Url, to: &Url) -> bool {
    let trustworthy = |url: &Url| url.scheme == "file" || crate::cookies::is_secure_url(url);
    trustworthy(from) && !trustworthy(to)
}

/// The `Referer` value for a request to `target` from `referrer` under
/// `policy` (None = no header).
pub fn referrer_for(referrer: &Url, target: &Url, policy: ReferrerPolicy) -> Option<String> {
    if !referrer.is_http() {
        return None;
    }
    let full = {
        let s = strip_for_referrer(referrer);
        // Browsers strip the referrer to its origin above 4 KB.
        if s.len() > 4096 {
            format!("{}/", referrer.origin())
        } else {
            s
        }
    };
    let origin = format!("{}/", referrer.origin());
    let same = referrer.origin() == target.origin();
    match policy {
        ReferrerPolicy::NoReferrer => None,
        ReferrerPolicy::UnsafeUrl => Some(full),
        ReferrerPolicy::Origin => Some(origin),
        ReferrerPolicy::NoReferrerWhenDowngrade => (!is_downgrade(referrer, target)).then_some(full),
        ReferrerPolicy::OriginWhenCrossOrigin => Some(if same { full } else { origin }),
        ReferrerPolicy::SameOrigin => same.then_some(full),
        ReferrerPolicy::StrictOrigin => (!is_downgrade(referrer, target)).then_some(origin),
        ReferrerPolicy::StrictOriginWhenCrossOrigin => {
            if same {
                Some(full)
            } else if is_downgrade(referrer, target) {
                None
            } else {
                Some(origin)
            }
        }
    }
}

/// Value of the `Origin` header for a non-CORS request with an unsafe
/// method (Fetch "append a request Origin header"), or None.
pub fn origin_for_unsafe_request(origin: &Url, target: &Url, policy: ReferrerPolicy) -> String {
    let null = match policy {
        ReferrerPolicy::NoReferrer => true,
        ReferrerPolicy::NoReferrerWhenDowngrade | ReferrerPolicy::StrictOrigin | ReferrerPolicy::StrictOriginWhenCrossOrigin => is_downgrade(origin, target),
        ReferrerPolicy::SameOrigin => origin.origin() != target.origin(),
        _ => false,
    };
    if null {
        "null".into()
    } else {
        origin.origin()
    }
}

/// CORS-safelisted method.
pub fn is_simple_method(m: &str) -> bool {
    matches!(m, "GET" | "HEAD" | "POST")
}

/// Forbidden request headers scripts may not set.
pub fn is_forbidden_request_header(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    matches!(
        n.as_str(),
        "accept-charset"
            | "accept-encoding"
            | "access-control-request-headers"
            | "access-control-request-method"
            | "connection"
            | "content-length"
            | "cookie"
            | "cookie2"
            | "date"
            | "dnt"
            | "expect"
            | "host"
            | "keep-alive"
            | "origin"
            | "referer"
            | "set-cookie"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "via"
    ) || n.starts_with("proxy-")
        || n.starts_with("sec-")
}

/// CORS-safelisted request header (name + value check).
pub fn is_safelisted_request_header(name: &str, value: &str) -> bool {
    is_safelisted_request_header_bytes(name, value.as_bytes())
}

pub fn is_safelisted_request_header_bytes(name: &str, value: &[u8]) -> bool {
    if value.len() > 128 {
        return false;
    }
    let unsafe_byte = |b: u8| (b < 0x20 && b != b'\t') || matches!(b, b'"' | b'(' | b')' | b':' | b'<' | b'>' | b'?' | b'@' | b'[' | b'\\' | b']' | b'{' | b'}' | 0x7f);
    match name.to_ascii_lowercase().as_str() {
        "accept" => !value.iter().copied().any(unsafe_byte),
        "accept-language" | "content-language" => value.iter().copied().all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'*' | b',' | b'-' | b'.' | b';' | b'=')),
        "content-type" => {
            if value.iter().copied().any(unsafe_byte) {
                return false;
            }
            let mime = value.split(|&byte| byte == b';').next().unwrap_or(b"").trim_ascii();
            [b"application/x-www-form-urlencoded".as_slice(), b"multipart/form-data", b"text/plain"]
                .iter().any(|name| mime.eq_ignore_ascii_case(name))
        }
        "range" => simple_range_start(value).is_some(),
        _ => false,
    }
}

/// Fetch "parse a single range header value" without whitespace, for the
/// `Range` safelist: `bytes=<start>-[<end>]` with a start, and an end not
/// before it. Returns the start.
pub(crate) fn simple_range_start(value: &[u8]) -> Option<u64> {
    let rest = value.strip_prefix(b"bytes=")?;
    let digits = |s: &[u8]| s.iter().take_while(|b| b.is_ascii_digit()).count();
    let n = digits(rest);
    if n == 0 {
        return None;
    }
    let start: u64 = std::str::from_utf8(&rest[..n]).ok()?.parse().ok()?;
    let rest = rest[n..].strip_prefix(b"-")?;
    let m = digits(rest);
    if m != rest.len() {
        return None;
    }
    if m > 0 {
        let end: u64 = std::str::from_utf8(rest).ok()?.parse().ok()?;
        if start > end {
            return None;
        }
    }
    Some(start)
}

/// Names of the (author) request headers that are not safelisted, sorted
/// and lower-cased, for `Access-Control-Request-Headers`.
pub fn unsafe_request_header_names(headers: &[(String, String)]) -> Vec<String> {
    unsafe_header_names(headers.iter().map(|(name, value)| (name.as_str(), value.as_bytes())))
}

pub(crate) fn unsafe_header_names<'a>(headers: impl Iterator<Item = (&'a str, &'a [u8])>) -> Vec<String> {
    let mut names: Vec<String> = headers.filter(|(name, value)| !is_safelisted_request_header_bytes(name, value))
        .map(|(name, _)| name.to_ascii_lowercase()).collect();
    names.sort();
    names.dedup();
    names
}

/// The cross-origin resource policy check of one response at `url` (Fetch
/// 3.7), for a page without an embedder policy: may `client` load it without
/// CORS? Only the two restricting values restrict; anything else, a list
/// included, is no policy. The browser itself and its own pages may load all.
pub fn resource_policy_allows(headers: &[(String, String)], client: &crate::Initiator, url: &Url) -> bool {
    let Some(origin) = client.origin() else { return true };
    if origin == url.origin() || matches!(client, crate::Initiator::Opaque(Some(page)) if crate::Initiator::is_browser_page(page)) {
        return true;
    }
    let mut values = headers.iter().filter(|(name, _)| name.eq_ignore_ascii_case("cross-origin-resource-policy")).map(|(_, value)| value.trim_matches([' ', '\t']));
    let (Some(policy), None) = (values.next(), values.next()) else { return true };
    match policy {
        "same-origin" => false,
        "same-site" => match client {
            // A secure page's file does not go to an insecure one.
            crate::Initiator::Page(page) => crate::url::site_of(&page.host) == crate::url::site_of(&url.host) && (page.scheme == "https" || url.scheme != "https"),
            _ => false,
        },
        _ => true,
    }
}

/// CORS check of a response (Fetch 4.9): `Access-Control-Allow-Origin`
/// must match the request origin (`*` only without credentials), and
/// `Access-Control-Allow-Credentials: true` is needed with credentials.
pub fn cors_check(resp_headers: &[(String, String)], origin: &str, include_credentials: bool) -> Result<(), String> {
    // Repeated header lines combine, so two `Access-Control-Allow-Origin`
    // lines are a list (never equal to one origin).
    let combined = |n: &str| -> Option<String> {
        let mut values = resp_headers.iter().filter(|(k, _)| k == n).map(|(_, v)| v.trim_matches([' ', '\t']));
        let first = values.next()?;
        Some(values.fold(first.to_string(), |acc, v| format!("{acc}, {v}")))
    };
    let get = |n: &str| combined(n);
    let acao = get("access-control-allow-origin").ok_or_else(|| "No 'Access-Control-Allow-Origin' header is present on the requested resource".to_string())?;
    let acao = acao.as_str();
    if acao == "*" && !include_credentials {
        return Ok(());
    }
    if acao != origin {
        return Err(format!("The 'Access-Control-Allow-Origin' header has a value '{acao}' that is not equal to the supplied origin '{origin}'"));
    }
    if include_credentials && get("access-control-allow-credentials").as_deref() != Some("true") {
        return Err("The value of the 'Access-Control-Allow-Credentials' header in the response is not 'true' while the request's credentials mode is 'include'".into());
    }
    Ok(())
}

fn split_list(v: Option<&str>) -> Vec<String> {
    v.map(|v| v.split(',').map(|t| t.trim_matches([' ', '\t']).to_string()).filter(|t| !t.is_empty()).collect()).unwrap_or_default()
}

/// Result of a successful preflight, cached per (origin, URL, credentials).
#[derive(Debug, Clone)]
pub struct PreflightResult {
    pub methods: Vec<String>,
    pub headers: Vec<String>,
    pub any_method: bool,
    pub any_header: bool,
    pub expires: Instant,
}

impl PreflightResult {
    pub fn allows(&self, method: &str, unsafe_headers: &[String], credentials: bool) -> Result<(), String> {
        if !is_simple_method(method) && !self.methods.iter().any(|m| m == method) && !(self.any_method && !credentials) {
            return Err(format!("Method {method} is not allowed by Access-Control-Allow-Methods in preflight response"));
        }
        for h in unsafe_headers {
            let listed = self.headers.iter().any(|a| a.eq_ignore_ascii_case(h));
            // `*` never covers Authorization.
            let wildcard = self.any_header && !credentials && h != "authorization";
            if !listed && !wildcard {
                return Err(format!("Request header field {h} is not allowed by Access-Control-Allow-Headers in preflight response"));
            }
        }
        Ok(())
    }
}

/// Validate a preflight response.
pub fn check_preflight(status: u16, resp_headers: &[(String, String)], origin: &str, credentials: bool, method: &str, unsafe_headers: &[String]) -> Result<PreflightResult, String> {
    if !(200..300).contains(&status) {
        return Err(format!("Response to preflight request doesn't pass access control check: HTTP status {status}"));
    }
    cors_check(resp_headers, origin, credentials)?;
    let get = |n: &str| resp_headers.iter().find(|(k, _)| k == n).map(|(_, v)| v.as_str());
    // Every element of both lists must be a token, or the response is invalid.
    let list = |name: &str| -> Result<Vec<String>, String> {
        let mut out = Vec::new();
        for (_, value) in resp_headers.iter().filter(|(k, _)| k == name) {
            for item in split_list(Some(value)) {
                if !item.bytes().all(is_token_byte) {
                    return Err(format!("Invalid value '{item}' in the {name} header of the preflight response"));
                }
                out.push(item);
            }
        }
        Ok(out)
    };
    let methods = list("access-control-allow-methods")?;
    let headers = list("access-control-allow-headers")?;
    let max_age = get("access-control-max-age").and_then(|v| v.trim_matches([' ', '\t']).parse::<u64>().ok()).unwrap_or(5).min(7200);
    let r = PreflightResult {
        any_method: methods.iter().any(|m| m == "*"),
        any_header: headers.iter().any(|h| h == "*"),
        methods,
        headers,
        expires: Instant::now() + Duration::from_secs(max_age),
    };
    r.allows(method, unsafe_headers, credentials)?;
    Ok(r)
}

/// Preflight cache.
#[derive(Debug, Default)]
pub struct PreflightCache {
    map: Mutex<HashMap<(String, String, bool), PreflightResult>>,
}

impl PreflightCache {
    pub fn get(&self, origin: &str, url: &Url, credentials: bool) -> Option<PreflightResult> {
        let key = (origin.to_string(), url.without_fragment().to_string(), credentials);
        let mut m = self.map.lock().unwrap();
        match m.get(&key) {
            Some(r) if r.expires > Instant::now() => Some(r.clone()),
            Some(_) => {
                m.remove(&key);
                None
            }
            None => None,
        }
    }

    pub fn put(&self, origin: &str, url: &Url, credentials: bool, r: PreflightResult) {
        let mut m = self.map.lock().unwrap();
        if m.len() > 1000 {
            let now = Instant::now();
            m.retain(|_, v| v.expires > now);
        }
        m.insert((origin.to_string(), url.without_fragment().to_string(), credentials), r);
    }
}

/// CORS-safelisted response header names.
const SAFELISTED_RESPONSE: &[&str] = &["cache-control", "content-language", "content-length", "content-type", "expires", "last-modified", "pragma"];

/// Headers visible to script for a `cors` response.
pub fn filter_cors_headers(headers: &[(String, String)], include_credentials: bool) -> Vec<(String, String)> {
    let exposed = expose_headers(headers);
    let all = exposed.iter().any(|e| e == "*") && !include_credentials;
    headers
        .iter()
        .filter(|(k, _)| k != "set-cookie" && k != "set-cookie2")
        .filter(|(k, _)| all || SAFELISTED_RESPONSE.contains(&k.as_str()) || exposed.iter().any(|e| e.eq_ignore_ascii_case(k)))
        .cloned()
        .collect()
}

/// `Access-Control-Expose-Headers` as a list of field names (Fetch,
/// "extract header list values": every header line, combined); any
/// element that is not a token makes the whole list a failure (nothing
/// exposed).
fn expose_headers(headers: &[(String, String)]) -> Vec<String> {
    let mut out = Vec::new();
    for (_, value) in headers.iter().filter(|(k, _)| k == "access-control-expose-headers") {
        for item in value.split(',') {
            let item = item.trim_matches([' ', '\t']);
            if item.is_empty() {
                continue;
            }
            if !item.bytes().all(is_token_byte) {
                return Vec::new();
            }
            out.push(item.to_string());
        }
    }
    out
}

fn is_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

/// Headers visible for a `basic` response (everything but Set-Cookie).
pub fn filter_basic_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    headers.iter().filter(|(k, _)| k != "set-cookie" && k != "set-cookie2").cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse_absolute(s).unwrap()
    }

    fn hv(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    #[test]
    fn referrer_policies() {
        let from = u("https://a.com/page?q=1#frag");
        let same = u("https://a.com/x");
        let cross = u("https://b.com/x");
        let down = u("http://b.com/x");
        let p = ReferrerPolicy::default();
        assert_eq!(referrer_for(&from, &same, p).unwrap(), "https://a.com/page?q=1");
        assert_eq!(referrer_for(&from, &cross, p).unwrap(), "https://a.com/");
        assert!(referrer_for(&from, &down, p).is_none());
        let loopback = Url::parse("http://127.0.0.1/private").unwrap();
        assert_eq!(referrer_for(&from, &loopback, p).as_deref(), Some("https://a.com/"));
        assert!(referrer_for(&loopback, &down, p).is_none());
        assert!(referrer_for(&from, &same, ReferrerPolicy::NoReferrer).is_none());
        assert_eq!(referrer_for(&from, &down, ReferrerPolicy::UnsafeUrl).unwrap(), "https://a.com/page?q=1");
        assert!(referrer_for(&from, &cross, ReferrerPolicy::SameOrigin).is_none());
        assert_eq!(referrer_for(&from, &cross, ReferrerPolicy::NoReferrerWhenDowngrade).unwrap(), "https://a.com/page?q=1");
        assert_eq!(ReferrerPolicy::parse("unknown, origin, bogus"), Some(ReferrerPolicy::Origin));
        // Header lines: unknown tokens are skipped, malformed ones void it.
        assert_eq!(ReferrerPolicy::from_header_values(["unknown, origin", "bogus"]), Some(ReferrerPolicy::Origin));
        assert_eq!(ReferrerPolicy::from_header_values(["origin", "origin no-referrer"]), None);
        assert_eq!(ReferrerPolicy::from_header_values(["no-referrer,", " unsafe-url "]), Some(ReferrerPolicy::UnsafeUrl));
        assert_eq!(origin_for_unsafe_request(&from, &down, p), "null");
        assert_eq!(origin_for_unsafe_request(&from, &cross, p), "https://a.com");
    }

    #[test]
    fn safelist() {
        assert!(is_safelisted_request_header("Content-Type", "text/plain;charset=UTF-8"));
        assert!(!is_safelisted_request_header("content-type", "application/json"));
        assert!(is_safelisted_request_header("accept", "*/*"));
        assert!(!is_safelisted_request_header("x-custom", "1"));
        assert!(is_safelisted_request_header("range", "bytes=0-100"));
        assert!(is_safelisted_request_header("range", "bytes=200-"));
        for bad in ["bytes=-200", "bytes=200-100", "bytes= 0-100", "bytes=0-100,200-300", "Bytes=0-1", "bytes=+0-1", "bytes=0-1x"] {
            assert!(!is_safelisted_request_header("range", bad), "{bad}");
        }
        assert_eq!(unsafe_request_header_names(&hv(&[("X-B", "1"), ("accept", "a"), ("Content-Type", "application/json")])), vec!["content-type", "x-b"]);
        assert!(is_forbidden_request_header("Sec-Fetch-Mode"));
        assert!(is_forbidden_request_header("Cookie"));
        assert!(!is_forbidden_request_header("X-Requested-With"));
    }

    #[test]
    fn response_header_octets_only_trim_http_whitespace() {
        let origin = "https://a.com";
        let allowed = hv(&[("access-control-allow-origin", " https://a.com\t")]);
        assert!(cors_check(&allowed, origin, false).is_ok());

        let retained = hv(&[("access-control-allow-origin", "\u{a0}https://a.com\u{85}")]);
        assert!(cors_check(&retained, origin, false).is_err());
    }

    #[test]
    fn resource_policies() {
        use crate::Initiator;
        let u = |url: &str| Url::parse_absolute(url).unwrap();
        let page = |url: &str| Initiator::of(&u(url));
        let allows = |policy: &str, client: Initiator, url: &str| resource_policy_allows(&hv(&[("cross-origin-resource-policy", policy)]), &client, &u(url));
        let (home, file) = ("https://www.a.test/", "https://cdn.a.test/x");
        assert!(allows("same-origin", page("https://cdn.a.test/page"), file));
        assert!(!allows("same-origin", page(home), file) && allows(" same-site\t", page(home), file) && allows("cross-origin", page("https://b.test/"), file));
        assert!(!allows("same-site", page("https://b.test/"), file));
        // Same site, whatever the scheme; but no secure file for an insecure page.
        assert!(!allows("same-site", page("http://www.a.test/"), file) && allows("same-site", page(home), "http://cdn.a.test/x"));
        assert!(allows("same-site", page("http://www.a.test:8080/"), "http://cdn.a.test/x"));
        // No policy: other values, other case, lists, several headers.
        for other in ["", "same", "Same-Origin", "same-origin, same-origin", "same-origin, <>"] {
            assert!(allows(other, page("https://b.test/"), file), "{other}");
        }
        let twice = hv(&[("cross-origin-resource-policy", "same-origin"), ("cross-origin-resource-policy", "same-origin")]);
        assert!(resource_policy_allows(&twice, &page("https://b.test/"), &u(file)) && resource_policy_allows(&[], &page("https://b.test/"), &u(file)));
        // An opaque origin is neither the same origin nor the same site.
        for opaque in [Initiator::Opaque(Some(u(file))), Initiator::Opaque(None)] {
            assert!(!allows("same-origin", opaque.clone(), file) && !allows("same-site", opaque, file));
        }
        assert!(allows("same-origin", Initiator::Browser, file) && allows("same-origin", page("about:home"), file));
    }

    #[test]
    fn cors_checks() {
        let o = "https://a.com";
        assert!(cors_check(&hv(&[("access-control-allow-origin", "*")]), o, false).is_ok());
        assert!(cors_check(&hv(&[("access-control-allow-origin", "*")]), o, true).is_err());
        assert!(cors_check(&hv(&[("access-control-allow-origin", "https://a.com")]), o, true).is_err());
        assert!(cors_check(&hv(&[("access-control-allow-origin", "https://a.com"), ("access-control-allow-credentials", "true")]), o, true).is_ok());
        assert!(cors_check(&hv(&[("access-control-allow-origin", "https://b.com")]), o, false).is_err());
        assert!(cors_check(&[], o, false).is_err());
        let pre = hv(&[("access-control-allow-origin", "*"), ("access-control-allow-methods", "PUT, DELETE"), ("access-control-allow-headers", "X-A, content-type")]);
        let r = check_preflight(204, &pre, o, false, "PUT", &["content-type".into(), "x-a".into()]).unwrap();
        assert!(r.allows("PATCH", &[], false).is_err());
        assert!(r.allows("GET", &["x-b".into()], false).is_err());
        let star = hv(&[("access-control-allow-origin", "*"), ("access-control-allow-methods", "*"), ("access-control-allow-headers", "*")]);
        let r = check_preflight(200, &star, o, false, "PATCH", &["x-z".into()]).unwrap();
        assert!(r.allows("PATCH", &["authorization".into()], false).is_err());
        assert!(check_preflight(500, &star, o, false, "PATCH", &[]).is_err());
        let h = hv(&[("content-type", "a"), ("x-secret", "1"), ("x-pub", "2"), ("set-cookie", "a=b"), ("access-control-expose-headers", "X-Pub")]);
        let f = filter_cors_headers(&h, false);
        assert!(f.iter().any(|(k, _)| k == "content-type") && f.iter().any(|(k, _)| k == "x-pub"));
        assert!(!f.iter().any(|(k, _)| k == "x-secret" || k == "set-cookie"));
        // Every header line counts; an invalid element exposes nothing.
        let h = hv(&[("x-pub", "2"), ("access-control-expose-headers", ""), ("access-control-expose-headers", "x-pub")]);
        assert!(filter_cors_headers(&h, false).iter().any(|(k, _)| k == "x-pub"));
        let h = hv(&[("x-pub", "2"), ("access-control-expose-headers", "x-pub, no no")]);
        assert!(!filter_cors_headers(&h, false).iter().any(|(k, _)| k == "x-pub"));
        // Several Access-Control-Allow-Origin lines are a list, never a match.
        assert!(cors_check(&hv(&[("access-control-allow-origin", "*"), ("access-control-allow-origin", "https://a.com")]), o, false).is_err());
        // A preflight list with a non-token element is invalid.
        let bad = hv(&[("access-control-allow-origin", "*"), ("access-control-allow-headers", "x-a,Bad value")]);
        assert!(check_preflight(200, &bad, o, false, "GET", &["x-a".into()]).is_err());
    }
}

/// A referrer URL as sent: no fragment and no credentials (Referrer
/// Policy "strip url for use as a referrer").
fn strip_for_referrer(u: &Url) -> String {
    Url { username: String::new(), password: String::new(), fragment: None, ..u.clone() }.to_string()
}
