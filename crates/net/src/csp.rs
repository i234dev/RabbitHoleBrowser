//! Content Security Policy (CSP Level 3), the URL-checking part: parsing
//! serialized policies from `Content-Security-Policy` headers and `<meta>`
//! elements, directive fallback lists, and matching a request URL against
//! a source list (`*`, schemes, hosts with wildcards, ports and paths,
//! `'self'`, `'none'`).

use crate::url::{percent_decode, Url};

/// One policy of a CSP list.
#[derive(Debug, Clone, PartialEq)]
pub struct Policy {
    /// Directive names (ASCII lowercase) and their values, first one wins.
    pub directives: Vec<(String, Vec<String>)>,
    /// The policy as delivered (for `originalPolicy`).
    pub serialized: String,
    /// `Content-Security-Policy-Report-Only`: violations are reported only.
    pub report_only: bool,
    /// URL of the protected resource (its origin is `'self'`).
    self_url: Url,
}

impl Policy {
    /// Whose requests the policy is for, or the creator of who makes them.
    pub fn client(&self) -> crate::Initiator {
        crate::Initiator::of(&self.self_url)
    }
}

/// A request blocked (or reported) by a policy.
#[derive(Debug, Clone, PartialEq)]
pub struct Violation {
    pub effective_directive: String,
    pub violated_directive: String,
    pub original_policy: String,
    pub report_only: bool,
}

/// Parse a serialized CSP list (a header value; policies separated by
/// commas). Policies without directives are dropped.
pub fn parse_header(value: &str, self_url: &Url, report_only: bool) -> Vec<Policy> {
    value.split(',').filter_map(|p| parse_policy(p, self_url, report_only)).collect()
}

fn is_ascii_ws(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\u{c}' | '\r' | ' ')
}

/// CSP3 §2.2.1, parse a serialized CSP.
pub fn parse_policy(text: &str, self_url: &Url, report_only: bool) -> Option<Policy> {
    let mut directives: Vec<(String, Vec<String>)> = Vec::new();
    for token in text.split(';') {
        let token = token.trim_matches(is_ascii_ws);
        if token.is_empty() {
            continue;
        }
        let (name, rest) = token.split_once(is_ascii_ws).unwrap_or((token, ""));
        let name = name.to_ascii_lowercase();
        if !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            continue;
        }
        if directives.iter().any(|(n, _)| *n == name) {
            continue;
        }
        // Values are runs of visible ASCII separated by ASCII whitespace;
        // a directive with anything else is ignored.
        if rest.chars().any(|c| !(is_ascii_ws(c) || ('\u{21}'..='\u{7e}').contains(&c))) {
            continue;
        }
        let values = rest.split(is_ascii_ws).filter(|v| !v.is_empty()).map(str::to_string).collect();
        directives.push((name, values));
    }
    if directives.is_empty() {
        return None;
    }
    Some(Policy { directives, serialized: text.trim_matches(is_ascii_ws).to_string(), report_only, self_url: self_url.clone() })
}

/// The directives consulted for `effective`, most specific first (CSP3
/// §6.8.3, directive fallback list).
pub fn fallback_list(effective: &str) -> &'static [&'static str] {
    match effective {
        "script-src-elem" => &["script-src-elem", "script-src", "default-src"],
        "script-src-attr" => &["script-src-attr", "script-src", "default-src"],
        "style-src-elem" => &["style-src-elem", "style-src", "default-src"],
        "style-src-attr" => &["style-src-attr", "style-src", "default-src"],
        "worker-src" => &["worker-src", "child-src", "script-src", "default-src"],
        "connect-src" => &["connect-src", "default-src"],
        "manifest-src" => &["manifest-src", "default-src"],
        "object-src" => &["object-src", "default-src"],
        "frame-src" => &["frame-src", "child-src", "default-src"],
        "media-src" => &["media-src", "default-src"],
        "font-src" => &["font-src", "default-src"],
        "img-src" => &["img-src", "default-src"],
        "form-action" => &["form-action"],
        _ => &[],
    }
}

impl Policy {
    pub fn directive(&self, name: &str) -> Option<&[String]> {
        self.directives.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_slice())
    }

    /// Check a request for `url` whose effective directive is `effective`;
    /// `redirected` skips path matching (CSP3 §6.7.2.5).
    pub fn check_url(&self, effective: &str, url: &Url, redirected: bool) -> Option<Violation> {
        for name in fallback_list(effective) {
            if let Some(list) = self.directive(name) {
                if matches_source_list(url, list, &self.self_url, redirected) {
                    return None;
                }
                // 'strict-dynamic' trusts script-loaded scripts and workers
                // instead of URL allowlists.
                if name.starts_with("script-src") && effective != "script-src-attr" && list.iter().any(|e| e.eq_ignore_ascii_case("'strict-dynamic'")) {
                    return None;
                }
                return Some(Violation {
                    effective_directive: effective.to_string(),
                    violated_directive: name.to_string(),
                    original_policy: self.serialized.clone(),
                    report_only: self.report_only,
                });
            }
        }
        None
    }
}

/// Check `url` against every policy: all violations, enforced or not.
pub fn check_url(policies: &[Policy], effective: &str, url: &Url, redirected: bool) -> Vec<Violation> {
    policies.iter().filter_map(|p| p.check_url(effective, url, redirected)).collect()
}

/// [`check_url`] for a request that `client` is about to make: a policy that
/// only reports sees the address as it was written, and an enforced one the
/// address that insecure images and media are upgraded to.
pub fn check_request(policies: &[Policy], effective: &str, url: &Url, client: &crate::Initiator) -> Vec<Violation> {
    let dest = match effective {
        "img-src" => crate::Destination::Image,
        "media-src" => crate::Destination::Video,
        _ => return check_url(policies, effective, url, false),
    };
    let secure = crate::fetch::upgraded_url(url, dest, client);
    let sent = secure.as_ref().unwrap_or(url);
    policies.iter().filter_map(|p| p.check_url(effective, if p.report_only { url } else { sent }, false)).collect()
}

/// The hashes that integrity `metadata` asks for, as (strength, digest without
/// padding): what Subresource Integrity verifies, and so all of it that a
/// policy may rely on. As Chrome does, an item is ignored when its algorithm
/// is not one of these in lower case, or its digest is not base64 or
/// base64url.
pub fn integrity_hashes(metadata: &str) -> Vec<(usize, &str)> {
    metadata.split_ascii_whitespace().filter_map(|item| {
        let (alg, value) = item.split('?').next().unwrap_or(item).split_once('-')?;
        let rank = match alg { "sha256" => 1, "sha384" => 2, "sha512" => 3, _ => return None };
        let digits = value.trim_end_matches('=');
        let base64 = !digits.is_empty() && value.len() - digits.len() <= 2
            && digits.bytes().all(|b| b.is_ascii_alphanumeric() || b"+/-_".contains(&b));
        base64.then_some((rank, digits))
    }).collect()
}

/// CSP3 §6.7.2.4, does integrity metadata match source list: it has hashes,
/// and the list has each of them as a hash source (whose algorithm is in any
/// case). Other sources do not count.
fn integrity_matches_source_list(metadata: &str, list: &[String]) -> bool {
    let plain = |digest: &str| digest.replace('-', "+").replace('_', "/");
    let sources: Vec<(usize, String)> = list.iter().filter_map(|e| {
        let (alg, value) = e.strip_prefix('\'')?.strip_suffix('\'')?.split_once('-')?;
        let source = format!("{}-{value}", alg.to_ascii_lowercase());
        integrity_hashes(&source).first().map(|(rank, digest)| (*rank, plain(digest)))
    }).collect();
    let hashes = integrity_hashes(metadata);
    !hashes.is_empty() && hashes.iter().all(|(rank, digest)| sources.contains(&(*rank, plain(digest))))
}

/// Check an external `<script>` element's request (CSP3 §6.7.1.1, the
/// script-src pre-request check): a matching nonce allows it, so do
/// integrity hashes listed as hash sources; with `'strict-dynamic'`, only
/// scripts not inserted by the parser are allowed; otherwise the URL must
/// match the source list.
/// Whether the script element directive of `p` (or its fallback) lists
/// `'strict-dynamic'`.
pub fn script_strict_dynamic(p: &Policy) -> bool {
    fallback_list("script-src-elem").iter().find_map(|n| p.directive(n)).is_some_and(|list| list.iter().any(|e| e.eq_ignore_ascii_case("'strict-dynamic'")))
}

pub fn check_script_element(policies: &[Policy], url: &Url, nonce: Option<&str>, integrity: Option<&str>, parser_inserted: bool, redirected: bool) -> Vec<Violation> {
    let mut out = Vec::new();
    for p in policies {
        let Some((name, list)) = fallback_list("script-src-elem").iter().find_map(|n| p.directive(n).map(|l| (*n, l))) else { continue };
        if nonce.is_some_and(|n| !n.is_empty() && list.iter().any(|e| e.len() > 8 && e.to_ascii_lowercase().starts_with("'nonce-") && e.ends_with('\'') && &e[7..e.len() - 1] == n)) {
            continue;
        }
        if integrity.is_some_and(|metadata| integrity_matches_source_list(metadata, list)) {
            continue;
        }
        if list.iter().any(|e| e.eq_ignore_ascii_case("'strict-dynamic'")) {
            if !parser_inserted {
                continue;
            }
        } else if matches_source_list(url, list, &p.self_url, redirected) {
            continue;
        }
        out.push(Violation { effective_directive: "script-src-elem".to_string(), violated_directive: name.to_string(), original_policy: p.serialized.clone(), report_only: p.report_only });
    }
    out
}

/// Check a `<link rel=stylesheet>` request (`style-src-elem`): a matching
/// nonce allows it, otherwise the URL must match the source list.
pub fn check_style_element(policies: &[Policy], url: &Url, nonce: Option<&str>, redirected: bool) -> Vec<Violation> {
    let mut out = Vec::new();
    for p in policies {
        let Some((name, list)) = fallback_list("style-src-elem").iter().find_map(|n| p.directive(n).map(|l| (*n, l))) else { continue };
        if nonce.is_some_and(|n| !n.is_empty() && list.iter().any(|e| e.len() > 8 && e.to_ascii_lowercase().starts_with("'nonce-") && e.ends_with('\'') && &e[7..e.len() - 1] == n)) {
            continue;
        }
        if matches_source_list(url, list, &p.self_url, redirected) {
            continue;
        }
        out.push(Violation { effective_directive: "style-src-elem".to_string(), violated_directive: name.to_string(), original_policy: p.serialized.clone(), report_only: p.report_only });
    }
    out
}

/// The `form-action` rules of the document whose form a navigation submits.
/// They go with the request, wherever its redirects are followed.
#[derive(Debug, Clone, PartialEq)]
pub struct FormAction {
    policies: std::sync::Arc<Vec<Policy>>,
    /// The submitting document's frame id, in its own process.
    source: u64,
    /// The address submitted to, which reports name.
    url: Url,
}

impl FormAction {
    /// None: none of `policies` has the directive.
    pub fn new(policies: &[Policy], source: u64, url: &Url) -> Option<FormAction> {
        let policies: Vec<_> = policies.iter().filter(|p| p.directive("form-action").is_some()).cloned().collect();
        (!policies.is_empty()).then(|| FormAction { policies: policies.into(), source, url: url.clone() })
    }

    /// The refusal of a redirect to `next`.
    pub fn refuses(&self, next: &Url) -> Option<RefusedForm> {
        let by: Vec<u32> = (0u32..).zip(self.policies.iter())
            .filter(|(_, p)| !p.report_only && p.check_url("form-action", next, true).is_some()).map(|(i, _)| i).collect();
        (!by.is_empty()).then(|| RefusedForm { source: self.source, by, url: self.url.clone() })
    }

    pub fn parts(&self) -> (Vec<(String, Url, bool)>, u64, Url) {
        (self.policies.iter().map(|p| (p.serialized.clone(), p.self_url.clone(), p.report_only)).collect(), self.source, self.url.clone())
    }

    pub fn from_parts((policies, source, url): (Vec<(String, Url, bool)>, u64, Url)) -> Option<FormAction> {
        let policies: Vec<_> = policies.iter().filter_map(|(text, own, report_only)| parse_policy(text, own, *report_only)).collect();
        FormAction::new(&policies, source, &url)
    }
}

/// A form's navigation stopped at a redirect, as its document reports it: it
/// is not told where the redirect led.
#[derive(Debug, Clone, PartialEq)]
pub struct RefusedForm {
    pub source: u64,
    /// The policies that refused, among those with the directive.
    pub by: Vec<u32>,
    pub url: Url,
}

const REFUSED_FORM: &str = "form redirect refused by Content Security Policy:";

/// As the text of the fetch's error, which [`RefusedForm::parse`] reads.
impl std::fmt::Display for RefusedForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let by: Vec<_> = self.by.iter().map(u32::to_string).collect();
        write!(f, "{REFUSED_FORM} {} {} {}", self.source, by.join(","), self.url)
    }
}

impl RefusedForm {
    pub fn parse(error: &str) -> Option<RefusedForm> {
        let (_, rest) = error.split_once(REFUSED_FORM)?;
        let mut parts = rest.trim_start().splitn(3, ' ');
        let source = parts.next()?.parse().ok()?;
        let by = parts.next()?.split(',').map(str::parse).collect::<Result<_, _>>().ok()?;
        Some(RefusedForm { source, by, url: Url::parse_absolute(parts.next()?)? })
    }
}

/// Check a framed response against its `frame-ancestors` directives (CSP3
/// §6.4.2): per policy that has the directive (no fallback), every ancestor
/// origin (`"https://host:port"` or `"null"` for an opaque origin, nearest
/// first) must match its source list, `'self'` being the response's origin.
/// Paths never apply.
pub fn check_frame_ancestors(policies: &[Policy], ancestors: &[String]) -> Vec<Violation> {
    let mut out = Vec::new();
    for p in policies {
        let Some(list) = p.directive("frame-ancestors") else { continue };
        let all = ancestors.iter().all(|a| Url::parse_absolute(a).filter(|_| a != "null").is_some_and(|u| matches_source_list(&u, list, &p.self_url, true)));
        if !all {
            out.push(Violation { effective_directive: "frame-ancestors".to_string(), violated_directive: "frame-ancestors".to_string(), original_policy: p.serialized.clone(), report_only: p.report_only });
        }
    }
    out
}

/// `X-Frame-Options` check for a framed response (HTML "check a navigation
/// response's adherence to X-Frame-Options"): `header_value` is all the
/// header values joined with ", "; origins are serialized (`"null"` when
/// opaque). Returns whether the navigation must be blocked.
pub fn x_frame_options_blocks(header_value: &str, response_origin: &str, ancestor_origins: &[String]) -> bool {
    // "Get, decode, and split": commas inside quoted strings do not split.
    let mut items: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_quote = false;
    let mut chars = header_value.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                in_quote = !in_quote;
                cur.push(c);
            }
            '\\' if in_quote => {
                cur.push(c);
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            ',' if !in_quote => items.push(std::mem::take(&mut cur)),
            c => cur.push(c),
        }
    }
    items.push(cur);
    let mut set: Vec<String> = Vec::new();
    for item in items {
        let v = item.trim_matches(|c| c == ' ' || c == '\t').to_ascii_lowercase();
        if !set.contains(&v) {
            set.push(v);
        }
    }
    let has = |name: &str| set.iter().any(|v| v == name);
    if set.len() > 1 {
        return has("deny") || has("allowall") || has("sameorigin");
    }
    if has("deny") {
        return true;
    }
    if has("sameorigin") {
        return ancestor_origins.iter().any(|a| a != response_origin || a == "null");
    }
    false
}

/// The `application/csp-report` JSON body of a violation report (CSP3 §5.3,
/// the deprecated format).
pub fn csp_report_body(violation: &Violation, document_uri: &str, blocked_uri: &str, sample: &str, status: u16) -> String {
    csp_report_body_at(violation, document_uri, blocked_uri, sample, status, None)
}

/// Where a violation happened: the script's URL (as the event's
/// `sourceFile`, see [`source_file_of`]) and position.
#[derive(Debug, Clone, PartialEq)]
pub struct Location {
    pub file: String,
    pub line: u32,
    pub column: u32,
}

/// The `sourceFile` of a violation raised by code from `url` (CSP3 §2.4.2
/// "strip URL for use in reports"): http(s) and ws(s) URLs without
/// credentials, query and fragment; other schemes only by scheme; text that is
/// not a URL gives "".
pub fn source_file_of(url: &str) -> String {
    let Some(mut u) = Url::parse_absolute(url) else { return String::new() };
    if matches!(u.scheme.as_str(), "http" | "https" | "ws" | "wss" | "ftp") {
        u.username.clear();
        u.password.clear();
        u.fragment = None;
        u.query = None;
        u.to_string()
    } else {
        u.scheme.clone()
    }
}

/// [`csp_report_body`] for a violation raised at `at`.
pub fn csp_report_body_at(violation: &Violation, document_uri: &str, blocked_uri: &str, sample: &str, status: u16, at: Option<&Location>) -> String {
    let field = |k: &str, v: &str| format!("\"{k}\":{}", json_string(v));
    let (line, column) = at.map_or((0, 0), |l| (l.line, l.column));
    let source = at.filter(|l| !l.file.is_empty()).map(|l| format!("{},", field("source-file", &l.file))).unwrap_or_default();
    format!(
        "{{\"csp-report\":{{{},{},{},{},{},{},{},\"status-code\":{status},{source}\"line-number\":{line},\"column-number\":{column},{}}}}}",
        field("document-uri", document_uri),
        field("referrer", ""),
        field("violated-directive", &violation.effective_directive),
        field("effective-directive", &violation.effective_directive),
        field("original-policy", &violation.original_policy),
        field("disposition", if violation.report_only { "report" } else { "enforce" }),
        field("blocked-uri", blocked_uri),
        field("script-sample", sample),
    )
}

pub(crate) fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Check inline content (a `<script>` or `<style>` element's text) for
/// `effective` (`script-src-elem`, `style-src-elem`): allowed by a
/// matching `'nonce-…'`, a matching hash source (`hash` returns the
/// base64 digest of the content for "sha256", "sha384" or "sha512"), or
/// `'unsafe-inline'` when the list has no nonce or hash sources (and, for
/// scripts, no `'strict-dynamic'`). CSP3 §6.7.3.3.
pub fn check_inline(policies: &[Policy], effective: &str, nonce: Option<&str>, hash: &dyn Fn(&str) -> Option<String>) -> Vec<Violation> {
    check_inline_as(policies, effective, effective.ends_with("-attr"), nonce, hash)
}

/// A `javascript:` URL navigation (CSP3 "navigation" inline check): governed
/// by `script-src-elem`, but like an attribute: a nonce never allows it and
/// a hash needs `'unsafe-hashes'`. `hash` digests the whole URL.
pub fn check_javascript_url(policies: &[Policy], hash: &dyn Fn(&str) -> Option<String>) -> Vec<Violation> {
    check_inline_as(policies, "script-src-elem", true, None, hash)
}

fn check_inline_as(policies: &[Policy], effective: &str, attr: bool, nonce: Option<&str>, hash: &dyn Fn(&str) -> Option<String>) -> Vec<Violation> {
    let mut out = Vec::new();
    for p in policies {
        let Some((name, list)) = fallback_list(effective).iter().find_map(|n| p.directive(n).map(|l| (*n, l))) else { continue };
        if inline_allowed(list, effective.starts_with("script"), attr, nonce, hash) {
            continue;
        }
        out.push(Violation { effective_directive: effective.to_string(), violated_directive: name.to_string(), original_policy: p.serialized.clone(), report_only: p.report_only });
    }
    out
}

fn inline_allowed(list: &[String], script: bool, attr: bool, nonce: Option<&str>, hash: &dyn Fn(&str) -> Option<String>) -> bool {
    let mut has_nonce_or_hash = false;
    let mut unsafe_inline = false;
    let mut strict_dynamic = false;
    // Attribute hashes only match with 'unsafe-hashes'.
    let hashes_match = !attr || list.iter().any(|e| e.eq_ignore_ascii_case("'unsafe-hashes'"));
    for expr in list {
        let lower = expr.to_ascii_lowercase();
        if lower == "'unsafe-inline'" {
            unsafe_inline = true;
        } else if lower == "'strict-dynamic'" {
            strict_dynamic = true;
        } else if let Some(value) = expr.strip_suffix('\'').and_then(|e| e.get(7..).filter(|_| lower.starts_with("'nonce-"))) {
            has_nonce_or_hash = true;
            if !attr && nonce.is_some_and(|n| !n.is_empty() && n == value) {
                return true;
            }
        } else if let Some((alg, value)) = expr.strip_prefix('\'').and_then(|e| e.strip_suffix('\'')).and_then(|e| e.split_once('-')) {
            let alg = alg.to_ascii_lowercase();
            if matches!(alg.as_str(), "sha256" | "sha384" | "sha512") {
                has_nonce_or_hash = true;
                // base64url and base64 encodings are equivalent.
                let value = value.replace('-', "+").replace('_', "/");
                if hashes_match && hash(&alg).is_some_and(|actual| actual.trim_end_matches('=') == value.trim_end_matches('=')) {
                    return true;
                }
            }
        }
    }
    unsafe_inline && !has_nonce_or_hash && !(script && strict_dynamic)
}

/// CSP3 §6.7.2.5, does url match source list in origin.
pub fn matches_source_list(url: &Url, list: &[String], self_url: &Url, redirected: bool) -> bool {
    if list.len() == 1 && list[0].eq_ignore_ascii_case("'none'") {
        return false;
    }
    list.iter().any(|expr| matches_expression(url, expr, self_url, redirected))
}

/// CSP3 §6.7.2.7, scheme-part match.
fn scheme_part_match(a: &str, b: &str) -> bool {
    let (a, b) = (a.to_ascii_lowercase(), b.to_ascii_lowercase());
    a == b || (a == "http" && b == "https") || (a == "ws" && matches!(b.as_str(), "wss" | "http" | "https")) || (a == "wss" && b == "https")
}

fn default_port(scheme: &str) -> Option<u16> {
    match scheme {
        "http" | "ws" => Some(80),
        "https" | "wss" => Some(443),
        "ftp" => Some(21),
        _ => None,
    }
}

fn effective_port(url: &Url) -> Option<u16> {
    url.port.or_else(|| default_port(&url.scheme))
}

fn matches_expression(url: &Url, expr: &str, self_url: &Url, redirected: bool) -> bool {
    if expr == "*" {
        return matches!(url.scheme.as_str(), "http" | "https" | "ws" | "wss") || url.scheme == self_url.scheme;
    }
    if expr.eq_ignore_ascii_case("'self'") {
        // Local schemes need a scheme source (`blob:`, `data:`), even
        // when the URL's origin is the protected resource's.
        if matches!(url.scheme.as_str(), "blob" | "data" | "filesystem") {
            return false;
        }
        if url.origin() != "null" && url.origin() == self_url.origin() {
            return true;
        }
        let same_host = !url.host.is_empty() && url.host.eq_ignore_ascii_case(&self_url.host);
        let ports = url.port == self_url.port || (effective_port(url) == default_port(&url.scheme) && effective_port(self_url) == default_port(&self_url.scheme));
        return same_host && ports && (matches!(url.scheme.as_str(), "https" | "wss") || (self_url.scheme == "http" && matches!(url.scheme.as_str(), "http" | "ws")));
    }
    if expr.starts_with('\'') {
        return false;
    }
    // scheme-source: `https:`.
    if let Some(scheme) = expr.strip_suffix(':') {
        if is_scheme(scheme) {
            return scheme_part_match(scheme, &url.scheme);
        }
    }
    // host-source: [scheme://]host[:port][path]
    let (scheme, rest) = match expr.split_once("://") {
        Some((s, r)) if is_scheme(s) => (Some(s), r),
        Some(_) => return false,
        None => (None, expr),
    };
    match scheme {
        Some(s) if !scheme_part_match(s, &url.scheme) => return false,
        None if !scheme_part_match(&self_url.scheme, &url.scheme) => return false,
        _ => {}
    }
    if url.host.is_empty() {
        return false;
    }
    let path_start = rest.find('/').unwrap_or(rest.len());
    let (authority, path) = rest.split_at(path_start);
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if !h.ends_with(']') || h.starts_with('[') => (h, Some(p)),
        _ => (authority, None),
    };
    if !host_part_match(host, &url.host) {
        return false;
    }
    if !port_part_match(port, url) {
        return false;
    }
    if redirected || path.is_empty() {
        return true;
    }
    path_part_match(path, &url.path)
}

fn is_scheme(s: &str) -> bool {
    let mut b = s.bytes();
    b.next().is_some_and(|c| c.is_ascii_alphabetic()) && b.all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'-' | b'.'))
}

fn host_part_match(pattern: &str, host: &str) -> bool {
    if pattern.is_empty() {
        return false;
    }
    let host = host.to_ascii_lowercase();
    let pattern = pattern.to_ascii_lowercase();
    let pattern = pattern.strip_suffix('.').unwrap_or(&pattern);
    let host = host.strip_suffix('.').unwrap_or(&host);
    if pattern == "*" {
        return true;
    }
    if let Some(suffix) = pattern.strip_prefix('*') {
        return suffix.starts_with('.') && host.ends_with(suffix) && host.len() > suffix.len();
    }
    pattern == host
}

fn port_part_match(pattern: Option<&str>, url: &Url) -> bool {
    match pattern {
        None => url.port.is_none() || url.port == default_port(&url.scheme),
        Some("*") => true,
        Some(p) => match p.parse::<u16>() {
            Ok(p) => effective_port(url) == Some(p) || (p == 80 && url.scheme == "https" && effective_port(url) == Some(443)),
            Err(_) => false,
        },
    }
}

fn path_part_match(pattern: &str, path: &str) -> bool {
    let pattern = percent_decode(pattern);
    let path = percent_decode(if path.is_empty() { "/" } else { path });
    if pattern.ends_with('/') {
        path.starts_with(&pattern)
    } else {
        path == pattern
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse_absolute(s).unwrap()
    }

    #[test]
    fn an_enforced_policy_sees_the_address_after_the_upgrade() {
        let page = Url::parse_absolute("https://a.test/").unwrap();
        let policies = [parse_header("img-src https:; media-src https:; font-src https:", &page, false), parse_header("img-src https:; media-src https:", &page, true)].concat();
        let found = |effective: &str, url: &str, client: &crate::Initiator| -> Vec<bool> {
            check_request(&policies, effective, &Url::parse_absolute(url).unwrap(), client).iter().map(|v| v.report_only).collect()
        };
        let client = crate::Initiator::of(&page);
        for effective in ["img-src", "media-src"] {
            assert_eq!(found(effective, "http://b.test/x", &client), [true], "{effective}");
            assert!(found(effective, "https://b.test/x", &client).is_empty());
            // One that may be asked for as it is, with the permission.
            assert_eq!(found(effective, "http://printer.local/x", &client), [false, true], "{effective}");
        }
        assert_eq!(found("font-src", "http://b.test/x", &client), [false], "a font is not upgraded");
        let insecure = crate::Initiator::of(&Url::parse_absolute("http://a.test/").unwrap());
        assert_eq!(found("img-src", "http://b.test/x", &insecure), [false, true]);
    }

    #[test]
    fn source_lists_and_fallbacks() {
        let me = u("http://example.test:8000/page");
        let p = &parse_header("script-src 'self' https://cdn.test/js/ *.static.test:*; img-src 'none'", &me, false);
        assert_eq!(p.len(), 1);
        let ok = |effective: &str, url: &str| check_url(p, effective, &u(url), false).is_empty();
        assert!(ok("script-src-elem", "http://example.test:8000/a.js"));
        assert!(!ok("script-src-elem", "http://www.example.test:8000/a.js"));
        assert!(ok("script-src-elem", "https://cdn.test/js/x.js"));
        assert!(!ok("script-src-elem", "https://cdn.test/other.js"));
        assert!(ok("script-src-elem", "http://a.static.test:81/x.js") && !ok("script-src-elem", "http://static.test/x.js"));
        // Worker requests fall back to script-src; img-src 'none'.
        assert!(ok("worker-src", "https://cdn.test/js/w.js"));
        assert!(!ok("img-src", "http://example.test:8000/i.png"));
        let v = check_url(p, "worker-src", &u("http://evil.test/w.js"), false);
        assert_eq!((v[0].violated_directive.as_str(), v[0].effective_directive.as_str()), ("script-src", "worker-src"));
        // Every policy of a list applies.
        let two = parse_header("script-src *, default-src data:", &me, false);
        assert_eq!(two.len(), 2);
        assert_eq!(check_url(&two, "script-src-elem", &u("https://cdn.test/a.js"), false).len(), 1);
        // Paths are ignored after a redirect.
        assert!(p[0].check_url("script-src-elem", &u("https://cdn.test/other.js"), true).is_none());
        // '*' does not cover data:, scheme sources do; 'self' upgrades.
        let p = parse_header("connect-src *; img-src data: 'self'", &me, false);
        assert!(check_url(&p, "connect-src", &u("https://any.test/"), false).is_empty());
        assert!(!check_url(&p, "connect-src", &u("data:,x"), false).is_empty());
        assert!(check_url(&p, "img-src", &u("data:,x"), false).is_empty());
        let plain = u("http://example.test/");
        let p = parse_header("img-src 'self'", &plain, false);
        assert!(check_url(&p, "img-src", &u("https://example.test/i.png"), false).is_empty());
        // 'self' needs a scheme source for local schemes.
        let p = parse_header("worker-src 'self'", &me, false);
        assert!(!check_url(&p, "worker-src", &u("blob:http://example.test:8000/1"), false).is_empty());
        assert!(!check_url(&p, "worker-src", &u("data:text/javascript,"), false).is_empty());
        assert!(parse_header(" ; ,", &me, false).is_empty());
        // Inline content: nonces, hashes and 'unsafe-inline'.
        let none = |_: &str| None;
        let p = parse_header("script-src 'self' 'nonce-abc' 'sha256-AbC-_'; style-src 'unsafe-inline'", &me, false);
        assert!(check_inline(&p, "script-src-elem", Some("abc"), &none).is_empty());
        assert_eq!(check_inline(&p, "script-src-elem", Some("abd"), &none).len(), 1);
        assert!(check_inline(&p, "script-src-elem", None, &|alg| (alg == "sha256").then(|| "AbC+/".to_string())).is_empty());
        assert!(check_inline(&p, "style-src-elem", None, &none).is_empty());
        let p = parse_header("script-src 'unsafe-inline' 'nonce-x'", &me, false);
        assert_eq!(check_inline(&p, "script-src-elem", None, &none).len(), 1);
        assert!(check_inline(&parse_header("img-src 'none'", &me, false), "script-src-elem", None, &none).is_empty());
        // Script elements: nonces, integrity hashes and 'strict-dynamic'.
        let p = parse_header("script-src 'nonce-n' 'sha256-abc' 'strict-dynamic'", &me, false);
        let far = u("https://far.test/a.js");
        assert!(check_script_element(&p, &far, Some("n"), None, true, false).is_empty());
        assert!(check_script_element(&p, &far, None, Some("sha256-abc"), true, false).is_empty());
        assert_eq!(check_script_element(&p, &far, None, None, true, false).len(), 1);
        assert!(check_script_element(&p, &far, None, None, false, false).is_empty());
        let p = parse_header("script-src 'self'", &me, false);
        assert_eq!(check_script_element(&p, &far, Some("n"), None, false, false).len(), 1);
        // Integrity metadata is compared with hash sources only.
        for source in ["'self'", "'none'", "'unsafe-inline'", "'unsafe-eval'", "'strict-dynamic'", "'nonce-n'", "'sha256-abc'"] {
            let p = parse_header(&format!("script-src {source}"), &me, false);
            for metadata in [source.trim_matches('\''), "self none", "SHA256-abc", "Sha256-abc", "sha256-ABC", "md5-abc", "sha256-", "sha256", ""] {
                let allowed = source == "'sha256-abc'" && metadata == "sha256-abc";
                assert_eq!(check_script_element(&p, &far, None, Some(metadata), true, false).is_empty(), allowed, "{source} {metadata}");
            }
        }
        let p = parse_header("script-src 'SHA256-a-_=' 'sha512-b'", &me, false);
        for (metadata, allowed) in [
            ("sha256-a+/", true), ("sha256-a-_=?options", true), ("sha256-a+/ sha512-b", true), ("sha256-a+/ md5-c self", true),
            ("sha256-a+/ sha384-c", false), ("sha256-c sha512-b", false), ("sha384-b", false),
        ] {
            assert_eq!(check_script_element(&p, &far, None, Some(metadata), true, false).is_empty(), allowed, "{metadata}");
        }
        // Style attributes: nonces never apply, hashes need 'unsafe-hashes'.
        let h = |alg: &str| (alg == "sha256").then(|| "AbC+/".to_string());
        let p = parse_header("style-src 'unsafe-hashes' 'sha256-AbC-_'", &me, false);
        assert!(check_inline(&p, "style-src-attr", None, &h).is_empty());
        let p = parse_header("style-src 'sha256-AbC-_'", &me, false);
        assert_eq!(check_inline(&p, "style-src-attr", None, &h).len(), 1);
        assert!(check_inline(&p, "style-src-elem", None, &h).is_empty());
        let p = parse_header("style-src 'nonce-q' 'unsafe-inline'", &me, false);
        assert_eq!(check_inline(&p, "style-src-attr", Some("q"), &none).len(), 1);
        assert!(check_inline(&p, "style-src-elem", Some("q"), &none).is_empty());
        let p = parse_header("style-src 'unsafe-inline'", &me, false);
        assert!(check_inline(&p, "style-src-attr", None, &none).is_empty());
        // Stylesheet links.
        let p = parse_header("style-src 'self' 'nonce-n'", &me, false);
        assert!(check_style_element(&p, &far, Some("n"), false).is_empty());
        assert_eq!(check_style_element(&p, &far, None, false).len(), 1);
        assert!(check_style_element(&p, &u("http://example.test:8000/a.css"), None, false).is_empty());
        assert_eq!(check_style_element(&p, &far, Some("n"), false)[..].len(), 0);
        // frame-ancestors and X-Frame-Options.
        let framed = u("https://app.test/frame");
        let org = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let p = parse_header("frame-ancestors 'self' https://*.ok.test", &framed, false);
        assert!(check_frame_ancestors(&p, &org(&["https://app.test", "https://a.ok.test"])).is_empty());
        assert_eq!(check_frame_ancestors(&p, &org(&["https://app.test", "https://evil.test"])).len(), 1);
        assert_eq!(check_frame_ancestors(&p, &org(&["http://app.test"])).len(), 1);
        let p = parse_header("frame-ancestors 'none'", &framed, true);
        let v = check_frame_ancestors(&p, &org(&["https://app.test"]));
        assert!(v.len() == 1 && v[0].report_only && v[0].violated_directive == "frame-ancestors");
        let p = parse_header("frame-ancestors *", &framed, false);
        assert!(check_frame_ancestors(&p, &org(&["https://x.test"])).is_empty());
        assert_eq!(check_frame_ancestors(&p, &org(&["null"])).len(), 1);
        assert!(check_frame_ancestors(&parse_header("default-src 'none'", &framed, false), &org(&["https://x.test"])).is_empty());
        let xfo = |h: &str, anc: &[&str]| x_frame_options_blocks(h, "https://app.test", &org(anc));
        assert!(xfo("SAMEORIGIN, DENY", &[]) && xfo("SAMEORIGIN,INVALID", &[]));
        assert!(!xfo("INVALID,INVALID2", &[]) && !xfo("\"DENY\"", &[]) && !xfo("\u{b}DENY", &[]));
        assert!(xfo("  DENY ", &[]) && xfo("deny", &[]) && !xfo("", &[]) && !xfo("invalid", &[]));
        assert!(xfo("deny,deny", &[]));
        assert!(!xfo("sameorigin", &["https://app.test", "https://app.test"]));
        assert!(xfo("sameorigin", &["https://app.test", "https://other.test"]));
        assert!(xfo("sameorigin", &["null"]));
        assert!(!xfo("\"a,b\"", &[]));
        let body = csp_report_body(&check_frame_ancestors(&parse_header("frame-ancestors 'none'; report-uri /r", &framed, false), &org(&["https://x.test"]))[0], "https://app.test/frame", "https://app.test/frame", "", 200);
        assert!(body.contains("\"effective-directive\":\"frame-ancestors\"") && body.contains("\"disposition\":\"enforce\""));
    }
}
