//! Content Security Policy for requests made by scripts: the realm's CSP
//! list (a worker's own, or the document's header and `<meta>` policies),
//! checks before and after a fetch, and `securitypolicyviolation` events.

use crate::env::with_env;
use crate::host::{with_doc, NodeRef};
use rabbithole_dom::Document;
use rabbithole_js::{Realm, Value};
use rabbithole_net::csp::{self, Policy, Violation};
use rabbithole_net::Url;

/// The CSP list of the running realm.
pub(crate) fn policies() -> Vec<Policy> {
    policies_before(None)
}

/// The CSP list as it applied when the parser reached `before`: a
/// `<meta>` policy only applies from its insertion, and the parser
/// creates nodes in document order.
fn policies_before(before: Option<rabbithole_dom::NodeId>) -> Vec<Policy> {
    let worker = crate::host::try_state().and_then(|s| s.try_borrow().ok().and_then(|s| s.worker_csp.clone()));
    if let Some(list) = worker {
        return list;
    }
    let (url, headers) = with_env(|env| (env.document_url(), env.csp_headers()));
    // A blank or srcdoc document's 'self' is its origin, or (sandboxed into
    // an opaque one) its creator's, which its fallback base URL names.
    let url = if url.is_inherited_document() {
        let own = Url::parse(&format!("{}/", with_env(|env| env.security_origin()))).filter(Url::is_http);
        own.or_else(|| Some(with_env(|env| env.base_url())).filter(Url::is_http)).unwrap_or(url)
    } else {
        url
    };
    let mut out: Vec<Policy> = headers.iter().flat_map(|(value, report_only)| csp::parse_header(value, &url, *report_only)).collect();
    // <meta http-equiv> policies count only as children of <head>.
    let metas: Vec<String> = with_doc(0, |doc| {
        let head = doc.child_elements(Document::ROOT).next().and_then(|html| doc.child_elements(html).find(|&c| doc.is_element(c, "head")));
        let Some(head) = head else { return Vec::new() };
        doc.child_elements(head)
            .filter(|&n| before.is_none_or(|b| n < b))
            .filter(|&n| doc.is_element(n, "meta") && doc.attr(n, "http-equiv").is_some_and(|v| v.trim().eq_ignore_ascii_case("content-security-policy")))
            .filter_map(|n| doc.attr(n, "content").map(str::to_owned))
            .collect()
    });
    for value in metas {
        out.extend(csp::parse_header(&value, &url, false));
    }
    out
}

/// Would an enforced policy block a module request (`effective`: as in
/// [`blocks_module`]) for `url` whose
/// importing script had `nonce`? (No reports: for speculative requests
/// such as module prefetches.)
pub(crate) fn would_block_module(realm: &Realm, effective: &str, url: &Url, nonce: Option<&str>) -> bool {
    if let Some(policies) = worker_graph_policies(realm) {
        return csp::check_url(&policies, "worker-src", url, false).iter().any(|v| !v.report_only);
    }
    let policies = policies();
    if effective != "script-src-elem" {
        return csp::check_url(&policies, effective, url, false).iter().any(|v| !v.report_only);
    }
    !policies.is_empty() && csp::check_script_element(&policies, url, nonce, None, false, false).iter().any(|v| !v.report_only)
}

/// Check a module request: script modules as script elements that are not
/// parser-inserted, with the nonce of the script that imports them; JSON
/// and CSS modules by their own directive.
pub(crate) fn blocks_module(realm: &mut Realm, effective: &str, url: &Url, nonce: Option<&str>, redirected_from: Option<&Url>) -> bool {
    if effective != "script-src-elem" {
        return blocks(realm, effective, url, redirected_from, None);
    }
    let policies = policies();
    if policies.is_empty() {
        return false;
    }
    let violations = csp::check_script_element(&policies, url, nonce, None, false, redirected_from.is_some());
    let blocked = violations.iter().any(|v| !v.report_only);
    for v in &violations {
        report(realm, v, redirected_from.unwrap_or(url), None);
    }
    blocked
}

/// Check a request for `url` (`effective`: its effective directive, e.g.
/// `script-src-elem`), reporting every violation at `target` (an element,
/// else the document or the worker global). Returns whether an enforced
/// policy blocks it.
///
/// `redirected_from` is the URL first requested when `url` is where a
/// redirect led: policies match `url`, and reports name the first one
/// (CSP3 "strip URL for use in reports").
pub(crate) fn blocks(realm: &mut Realm, effective: &str, url: &Url, redirected_from: Option<&Url>, target: Option<NodeRef>) -> bool {
    let policies = policies();
    if policies.is_empty() {
        return false;
    }
    let violations = match redirected_from {
        None => csp::check_request(&policies, effective, url, &with_env(|env| env.client())),
        Some(_) => csp::check_url(&policies, effective, url, true),
    };
    let blocked = violations.iter().any(|v| !v.report_only);
    for v in &violations {
        report(realm, v, redirected_from.unwrap_or(url), target);
    }
    blocked
}

/// How the redirect targets of a request are checked: by URL for an
/// effective directive, or as an external script element's request.
#[derive(Clone)]
pub(crate) enum RedirectKind {
    Url(&'static str),
    ScriptElement { nonce: Option<String>, integrity: Option<String>, parser_inserted: bool },
}

/// The redirect targets a request's [`rabbithole_net::RedirectCheck`]
/// found in violation (blocked or report-only), to report once the fetch
/// returns.
pub(crate) struct RedirectGuard {
    hits: std::sync::Arc<std::sync::Mutex<Vec<Url>>>,
}

impl RedirectGuard {
    /// The redirect targets in violation, in order.
    pub(crate) fn take(&self) -> Vec<Url> {
        std::mem::take(&mut *self.hits.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

/// A check of each redirect target of a request against the realm's CSP
/// list (Fetch runs "should request be blocked" before following a
/// redirect). `None` without policies (a cached flag), or when no policy
/// has a directive for the request.
pub(crate) fn redirect_check(kind: RedirectKind) -> Option<(rabbithole_net::RedirectCheck, RedirectGuard)> {
    if !has_policies() {
        return None;
    }
    redirect_check_with(policies(), kind)
}

/// Static imports of a module worker are governed by its creator.
fn worker_graph_policies(realm: &Realm) -> Option<Vec<Policy>> {
    if realm.is_dynamic_module_load() {
        return None;
    }
    let st = crate::host::try_state()?;
    let policies = st.try_borrow().ok()?.worker_graph_csp.as_ref()?.0.clone();
    Some(policies)
}

/// Apply the same redirect policy to speculative and ordinary imports.
pub(crate) fn module_redirect_check(realm: &Realm, directive: &'static str, nonce: Option<&str>) -> Option<(rabbithole_net::RedirectCheck, RedirectGuard)> {
    if let Some(policies) = worker_graph_policies(realm) {
        return redirect_check_with(policies, RedirectKind::Url("worker-src"));
    }
    let kind = match directive {
        "script-src-elem" => RedirectKind::ScriptElement { nonce: nonce.map(str::to_owned), integrity: None, parser_inserted: false },
        _ => RedirectKind::Url(directive),
    };
    redirect_check(kind)
}

fn redirect_check_with(policies: Vec<Policy>, kind: RedirectKind) -> Option<(rabbithole_net::RedirectCheck, RedirectGuard)> {
    let effective = match &kind {
        RedirectKind::Url(d) => d,
        RedirectKind::ScriptElement { .. } => "script-src-elem",
    };
    if !policies.iter().any(|p| csp::fallback_list(effective).iter().any(|n| p.directive(n).is_some())) {
        return None;
    }
    let hits = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let found = hits.clone();
    let check = move |url: &Url| {
        let violations = match &kind {
            RedirectKind::Url(d) => csp::check_url(&policies, d, url, true),
            RedirectKind::ScriptElement { nonce, integrity, parser_inserted } => csp::check_script_element(&policies, url, nonce.as_deref(), integrity.as_deref(), *parser_inserted, true),
        };
        if violations.is_empty() {
            return false;
        }
        found.lock().unwrap_or_else(|e| e.into_inner()).push(url.clone());
        violations.iter().any(|v| !v.report_only)
    };
    Some((rabbithole_net::RedirectCheck(std::sync::Arc::new(check)), RedirectGuard { hits }))
}

/// During a module worker's top-level graph fetch, check a static import
/// of `url` as a worker-src request of the worker's creator (HTML's
/// "fetch a module worker script graph" fetches with the outside
/// settings); violations are queued for the creator. `None` otherwise.
pub(crate) fn worker_graph_blocks(realm: &Realm, url: &Url, redirected_from: Option<&Url>) -> Option<bool> {
    if realm.is_dynamic_module_load() {
        return None;
    }
    let st = crate::host::try_state()?;
    let mut s = st.try_borrow_mut().ok()?;
    let (policies, queue) = s.worker_graph_csp.as_mut()?;
    let violations = csp::check_url(policies, "worker-src", url, redirected_from.is_some());
    let blocked = violations.iter().any(|v| !v.report_only);
    queue.extend(violations.into_iter().map(|v| (v, redirected_from.unwrap_or(url).clone())));
    Some(blocked)
}

/// Report a violation found elsewhere (a worker's graph fetch) in the
/// running realm.
pub(crate) fn report_violation(realm: &mut Realm, violation: &Violation, blocked: &Url) {
    // (Raised by a fetch, not by the running script: no source position.)
    let _scope = no_source_scope();
    report(realm, violation, blocked, None);
}

/// Report a form's navigation that a redirect ended.
pub(crate) fn report_refused_form(realm: &mut Realm, refused: &csp::RefusedForm) {
    let policies: Vec<_> = policies().into_iter().filter(|p| p.directive("form-action").is_some()).collect();
    for policy in refused.by.iter().filter_map(|&i| policies.get(i as usize)) {
        let violation = Violation {
            effective_directive: "form-action".into(),
            violated_directive: "form-action".into(),
            original_policy: policy.serialized.clone(),
            report_only: policy.report_only,
        };
        report_violation(realm, &violation, &refused.url);
    }
}

/// While alive, violations carry no source position (those of fetches
/// made for the document that no script of it raised).
pub(crate) struct NoSource(bool);

pub(crate) fn no_source_scope() -> NoSource {
    NoSource(NO_SOURCE.with(|f| f.replace(true)))
}

impl Drop for NoSource {
    fn drop(&mut self) {
        NO_SOURCE.with(|f| f.set(self.0));
    }
}

rabbithole_tls::thread_local! {
    static NO_SOURCE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The element's nonce unless the element is not nonceable (CSP3 §6.7.3.2
/// "Is element nonceable?"): a script or style element with an attribute
/// whose name or value contains "<script", "<style" or "<link" could have
/// been produced by markup injection swallowing a nonced element.
fn nonceable_nonce(n: NodeRef) -> Option<String> {
    let nonce = crate::reflect::element_nonce(n)?;
    let tainted = with_doc(n.doc, |doc| {
        doc.element(n.node).is_some_and(|el| {
            el.attrs.iter().any(|(name, value)| {
                let hit = |t: &str| {
                    let t = t.to_ascii_lowercase();
                    t.contains("<script") || t.contains("<style") || t.contains("<link")
                };
                hit(name) || hit(value)
            })
        })
    });
    (!tainted).then_some(nonce)
}

/// Check an external `<script>` element's request for `url` (its nonce
/// and integrity attributes count, see `csp::check_script_element`).
pub(crate) fn blocks_script_element(realm: &mut Realm, n: NodeRef, url: &Url, parser_inserted: bool, redirected_from: Option<&Url>) -> bool {
    let policies = policies_before(parser_inserted.then_some(n.node));
    if policies.is_empty() {
        return false;
    }
    let nonce = nonceable_nonce(n);
    let integrity = with_doc(n.doc, |doc| doc.attr(n.node, "integrity").map(str::to_owned));
    let violations = csp::check_script_element(&policies, url, nonce.as_deref(), integrity.as_deref(), parser_inserted, redirected_from.is_some());
    let blocked = violations.iter().any(|v| !v.report_only);
    for v in &violations {
        report(realm, v, redirected_from.unwrap_or(url), Some(n));
    }
    blocked
}

/// Check an inline `<script>` element's text (`script-src-elem`): its
/// `nonce` attribute, hashes of `source`, `'unsafe-inline'`. Reports
/// violations at the element; returns whether it must not run.
pub(crate) fn blocks_inline_script(realm: &mut Realm, n: NodeRef, source: &str, parser_inserted: bool) -> bool {
    let policies = policies_before(parser_inserted.then_some(n.node));
    if policies.is_empty() {
        return false;
    }
    let nonce = nonceable_nonce(n);
    let hash = |alg: &str| digest_base64(alg, source.as_bytes());
    // 'strict-dynamic' trusts scripts that trusted scripts insert, inline
    // ones included (WebAppSec CSP §8.2): such a policy allows a script
    // element that is not parser-inserted.
    let policies: Vec<Policy> = if parser_inserted {
        policies
    } else {
        policies.into_iter().filter(|p| !csp::script_strict_dynamic(p)).collect()
    };
    let violations = csp::check_inline(&policies, "script-src-elem", nonce.as_deref(), &hash);
    let blocked = violations.iter().any(|v| !v.report_only);
    for v in &violations {
        report_inline(realm, v, n, source);
    }
    blocked
}

rabbithole_tls::thread_local! {
    /// The verdict on each inline event handler attribute checked so far
    /// (attribute value, blocked): a handler is checked when its attribute
    /// is parsed or set, and not reported again when it is compiled.
    static HANDLER_VERDICTS: std::cell::RefCell<std::collections::HashMap<(usize, NodeRef, String), (String, bool)>> = std::cell::RefCell::new(std::collections::HashMap::new());
}

/// Forget the verdicts of the handlers of the realm at `agent` (a host is created).
pub(crate) fn forget_realm_verdicts(agent: *const Realm) {
    HANDLER_VERDICTS.with(|m| m.borrow_mut().retain(|(r, _, _), _| *r != agent as usize));
}

/// Forget the verdicts of the handlers of document `doc`'s nodes.
pub(crate) fn forget_handler_verdicts(doc: u32) {
    HANDLER_VERDICTS.with(|m| m.borrow_mut().retain(|(_, n, _), _| n.doc != doc));
}

/// Check an inline event handler attribute (`onclick="..."`, `script-src-attr`):
/// its nonce never counts, hashes count only with `'unsafe-hashes'`. Reports
/// violations at `n` the first time a value is seen; returns whether the
/// handler must not be compiled.
pub(crate) fn blocks_inline_handler(realm: &mut Realm, n: NodeRef, attr: &str, source: &str) -> bool {
    let policies = policies();
    if policies.is_empty() {
        return false;
    }
    let key = (realm as *const Realm as usize, n, attr.to_string());
    if let Some((_, blocked)) = HANDLER_VERDICTS.with(|m| m.borrow().get(&key).filter(|(s, _)| s == source).cloned()) {
        return blocked;
    }
    let hash = |alg: &str| digest_base64(alg, source.as_bytes());
    let violations = csp::check_inline(&policies, "script-src-attr", None, &hash);
    let blocked = violations.iter().any(|v| !v.report_only);
    HANDLER_VERDICTS.with(|m| m.borrow_mut().insert(key, (source.to_string(), blocked)));
    for v in &violations {
        report_inline(realm, v, n, source);
    }
    blocked
}

/// Check every inline event handler attribute of element `n` (when its
/// document is parsed, or the attribute is set).
pub(crate) fn check_handler_attributes(realm: &mut Realm, n: NodeRef) {
    let attrs: Vec<(String, String)> = with_doc(n.doc, |doc| {
        doc.element(n.node).map(|el| el.attrs.iter().filter(|(name, _)| name.starts_with("on")).cloned().collect()).unwrap_or_default()
    });
    for (name, value) in attrs {
        blocks_inline_handler(realm, n, &name, &value);
    }
}

/// Check a `javascript:` URL navigation started from `n` (`script-src-elem`
/// as an inline check of the whole URL). Reports violations at `n`; returns
/// whether it must not run.
pub(crate) fn blocks_javascript_url(realm: &mut Realm, n: NodeRef, url: &str) -> bool {
    let policies = policies();
    if policies.is_empty() {
        return false;
    }
    let hash = |alg: &str| digest_base64(alg, url.as_bytes());
    let violations = csp::check_javascript_url(&policies, &hash);
    let blocked = violations.iter().any(|v| !v.report_only);
    for v in &violations {
        report_inline(realm, v, n, url);
    }
    blocked
}

/// The base64 digest of `bytes` for "sha256", "sha384" or "sha512".
pub fn digest_base64(alg: &str, bytes: &[u8]) -> Option<String> {
    use ring::digest;
    let alg = match alg {
        "sha256" => &digest::SHA256,
        "sha384" => &digest::SHA384,
        "sha512" => &digest::SHA512,
        _ => return None,
    };
    Some(rabbithole_net::transport::base64_encode(digest::digest(alg, bytes).as_ref()))
}

/// Check inline style content for `effective` (`style-src-elem` for a
/// `<style>` element's text, `style-src-attr` for a `style` attribute):
/// reports violations at `n`; returns whether it must not apply.
pub(crate) fn blocks_inline_style(realm: &mut Realm, n: NodeRef, effective: &str, source: &str) -> bool {
    let policies = policies();
    if policies.is_empty() {
        return false;
    }
    let nonce = if effective == "style-src-elem" { nonceable_nonce(n) } else { None };
    let hash = |alg: &str| digest_base64(alg, source.as_bytes());
    let violations = csp::check_inline(&policies, effective, nonce.as_deref(), &hash);
    let blocked = violations.iter().any(|v| !v.report_only);
    for v in &violations {
        report_inline(realm, v, n, source);
    }
    blocked
}

/// Check a `<link rel=stylesheet>` request for `url` (`style-src-elem`):
/// reports violations at `n`; returns whether it must not be applied.
pub(crate) fn blocks_style_link(realm: &mut Realm, n: NodeRef, url: &Url) -> bool {
    let policies = policies();
    if policies.is_empty() {
        return false;
    }
    let nonce = nonceable_nonce(n);
    let violations = csp::check_style_element(&policies, url, nonce.as_deref(), false);
    let blocked = violations.iter().any(|v| !v.report_only);
    for v in &violations {
        report(realm, v, url, Some(n));
    }
    blocked
}

fn report_inline(realm: &mut Realm, violation: &Violation, n: NodeRef, source: &str) {
    let inline = Url::parse_absolute("about:inline");
    if let Some(u) = inline {
        let sample = violation_sample(violation, source);
        report_with_uri(realm, violation, &u, "inline", &sample, Some(n));
    }
}

/// The report's sample: the first 40 characters of the blocked `source`
/// when the violated directive lists `'report-sample'` (CSP3 §2.4.2).
fn violation_sample(violation: &Violation, source: &str) -> String {
    let wanted = policies()
        .iter()
        .find(|p| p.serialized == violation.original_policy && p.report_only == violation.report_only)
        .and_then(|p| p.directive(&violation.violated_directive).map(|l| l.iter().any(|e| e.eq_ignore_ascii_case("'report-sample'"))))
        .unwrap_or(false);
    if wanted {
        source.chars().take(40).collect()
    } else {
        String::new()
    }
}

/// Fire a `securitypolicyviolation` event (CSP3 §5.3, report a violation).
pub(crate) fn report(realm: &mut Realm, violation: &Violation, blocked: &Url, target: Option<NodeRef>) {
    let mut u = blocked.without_fragment();
    u.username.clear();
    u.password.clear();
    // Reports name a WebSocket URL by its HTTP counterpart (CSP3 §2.4.2).
    match u.scheme.as_str() {
        "ws" => u.scheme = "http".to_string(),
        "wss" => u.scheme = "https".to_string(),
        // Other schemes (data:, blob:, ...) only by scheme.
        "http" | "https" | "ftp" => {}
        scheme => {
            let scheme = scheme.to_string();
            report_with_uri(realm, violation, blocked, &scheme, "", target);
            return;
        }
    }
    report_with_uri(realm, violation, blocked, &u.to_string(), "", target);
}

fn report_with_uri(realm: &mut Realm, violation: &Violation, _blocked: &Url, blocked_uri: &str, sample: &str, target: Option<NodeRef>) {
    let document_url = with_env(|env| env.document_url());
    let worker = crate::host::try_state().is_some_and(|s| s.try_borrow().is_ok_and(|s| s.worker_info.is_some()));
    let global = Value::Object(realm.global());
    let Ok(ctor) = realm.get_str(global.clone(), "SecurityPolicyViolationEvent") else { return };
    if !ctor.is_object() {
        return;
    }
    let _ctor_root = realm.root(ctor.clone());
    // Where the violation happened: the running script's position; with no
    // script running (the parser, an element's own load), the document.
    let at = if NO_SOURCE.with(|f| f.get()) {
        None
    } else {
        let running = realm.current_position(|file| !file.starts_with("rabbithole:")).map(|(file, line, column)| {
            // Code without a URL of its own (inline scripts, handlers) is the document's.
            let file = if rabbithole_net::Url::parse_absolute(&file).is_some() { file } else { document_url.to_string() };
            csp::Location { file: csp::source_file_of(&file), line, column }
        });
        Some(running.unwrap_or_else(|| csp::Location { file: csp::source_file_of(&document_url.to_string()), line: 0, column: 0 }))
    };
    let init = Value::Object(realm.new_object());
    let _init_root = realm.root(init.clone());
    let document_uri = stripped(&document_url).to_string();
    let fields: [(&str, Value); 14] = [
        ("bubbles", Value::Bool(true)),
        ("composed", Value::Bool(true)),
        ("documentURI", Value::str(&document_uri)),
        ("referrer", Value::str("")),
        ("blockedURI", Value::str(blocked_uri)),
        ("violatedDirective", Value::str(&violation.effective_directive)),
        ("effectiveDirective", Value::str(&violation.effective_directive)),
        ("originalPolicy", Value::str(&violation.original_policy)),
        ("sourceFile", Value::str(at.as_ref().map_or("", |l| l.file.as_str()))),
        ("sample", Value::str(sample)),
        ("disposition", Value::str(if violation.report_only { "report" } else { "enforce" })),
        ("statusCode", Value::Number(if document_url.is_http() { 200.0 } else { 0.0 })),
        ("lineNumber", Value::Number(at.as_ref().map_or(0.0, |l| l.line as f64))),
        ("columnNumber", Value::Number(at.as_ref().map_or(0.0, |l| l.column as f64))),
    ];
    for (key, value) in fields {
        let _ = realm.set_str(init.clone(), key, value);
    }
    let Ok(event) = realm.construct(ctor.clone(), &[Value::str("securitypolicyviolation"), init], ctor) else { return };
    let _event_root = realm.root(event.clone());
    let target = match target {
        Some(n) if !worker && with_doc(n.doc, |doc| doc.is_connected(n.node)) => crate::host::wrap(realm, n),
        _ if worker => global,
        _ => crate::host::wrap_main(realm, Document::ROOT),
    };
    let _target_root = realm.root(target.clone());
    if let Ok(dispatch) = realm.get_str(target.clone(), "dispatchEvent") {
        if let Err(e) = realm.call(dispatch, target, &[event]) {
            crate::host::report_error(realm, &e, "securitypolicyviolation");
        }
    }
    // The Reporting API: the report reaches this global's observers, and
    // (from a window) the endpoint a `report-to` directive names.
    let status = if document_url.is_http() { 200 } else { 0 };
    let body = rabbithole_net::reporting::csp_violation_body_json_at(violation, &document_uri, blocked_uri, sample, status, at.as_ref());
    crate::reporting::generate(realm, "csp-violation", &document_uri, &body);
    if !worker && send_report_to(violation, &document_url, &document_uri, &body) {
        return;
    }
    send_reports(violation, &document_uri, blocked_uri, sample, at.as_ref());
}

/// CSP3 "strip URL for use in reports", for an HTTP(S) document URL.
fn stripped(url: &Url) -> Url {
    let mut url = url.without_fragment();
    url.username.clear();
    url.password.clear();
    url
}

/// A background report POST from the document at `document_url`, referred
/// by it as its referrer policy says.
fn report_request(document_url: &Url, endpoint: Url, content_type: &str, body: String, mode: rabbithole_net::RequestMode) -> rabbithole_net::Request {
    let mut request = rabbithole_net::Request::post(endpoint, rabbithole_net::Body { content_type: content_type.into(), data: body.into_bytes() })
        .with_referer(stripped(document_url))
        .with_referrer_policy(crate::window::request_referrer_policy())
        .with_mode(mode, rabbithole_net::CredentialsMode::SameOrigin);
    request.dest = rabbithole_net::Destination::Empty;
    request
}

/// Deliver a violation report to the `Reporting-Endpoints` endpoint named by
/// the first token of the violated policy's `report-to` directive (a
/// background `application/reports+json` POST, response ignored). Returns
/// whether the policy has `report-to`, which replaces `report-uri`.
fn send_report_to(violation: &Violation, document_url: &Url, document_uri: &str, body: &str) -> bool {
    let Some(policy) = policies().into_iter().find(|p| p.serialized == violation.original_policy && p.report_only == violation.report_only) else { return false };
    let Some(group) = policy.directive("report-to") else { return false };
    let Some(group) = group.first() else { return true };
    let Some((_, endpoint)) = with_env(|env| env.reporting_endpoints()).into_iter().find(|(name, _)| name == group) else { return true };
    let Some(url) = Url::parse_absolute(&endpoint).filter(|u| u.is_http() || u.scheme == "https") else { return true };
    let user_agent = with_env(|env| env.user_agent());
    let payload = rabbithole_net::reporting::report_delivery_json("csp-violation", 0, document_uri, &user_agent, body);
    let mut request = report_request(document_url, url, "application/reports+json", payload, rabbithole_net::RequestMode::Cors);
    request.redirect = rabbithole_net::RedirectMode::Error;
    let _ = with_env(|env| env.fetch_background(request));
    true
}

/// Send a violation report to each `report-uri` endpoint of the violated
/// policy (CSP3 §5.3, the deprecated `application/csp-report` format): a
/// background POST whose response is ignored. Endpoints are resolved
/// against the document's URL, not its base URL.
fn send_reports(violation: &Violation, document_uri: &str, blocked_uri: &str, sample: &str, at: Option<&csp::Location>) {
    let Some(policy) = policies().into_iter().find(|p| p.serialized == violation.original_policy && p.report_only == violation.report_only) else { return };
    let Some(endpoints) = policy.directive("report-uri").filter(|e| !e.is_empty()) else { return };
    let document_url = with_env(|env| env.document_url());
    let status = if document_url.is_http() { 200 } else { 0 };
    let body = csp::csp_report_body_at(violation, document_uri, blocked_uri, sample, status, at);
    for endpoint in endpoints {
        let Some(url) = document_url.join(endpoint).filter(|u| u.is_http()) else { continue };
        let request = report_request(&document_url, url, "application/csp-report", body.clone(), rabbithole_net::RequestMode::NoCors).refusing_redirects();
        let _ = with_env(|env| env.fetch_background(request));
    }
}

/// The CSP list a worker started from `url` gets: its response's policies,
/// or its creator's for local schemes (data:, blob:).
pub(crate) fn worker_policies(url: &Url, headers: &[(String, String)], creator: Vec<Policy>) -> Vec<Policy> {
    if matches!(url.scheme.as_str(), "data" | "blob") {
        return creator;
    }
    headers
        .iter()
        .filter_map(|(k, v)| {
            if k.eq_ignore_ascii_case("content-security-policy") {
                Some(csp::parse_header(v, url, false))
            } else if k.eq_ignore_ascii_case("content-security-policy-report-only") {
                Some(csp::parse_header(v, url, true))
            } else {
                None
            }
        })
        .flatten()
        .collect()
}

// ------------------------------------------------------------ nonces

/// Nonces of the scripts each realm ran, by script name, and the latest
/// one: module imports are fetched with the nonce of the script that
/// imports them. Keyed by agent and realm index, not by the host state
/// that happens to be active, because same-origin frames share one agent
/// and its job queue.
#[derive(Default)]
struct RealmNonces {
    by_script: std::collections::HashMap<String, String>,
    latest: Option<String>,
}

rabbithole_tls::thread_local! {
    static NONCES: std::cell::RefCell<std::collections::HashMap<(usize, u16), RealmNonces>> = Default::default();
}

fn realm_key(agent: *const Realm, index: u16) -> (usize, u16) {
    (agent as usize, index)
}

/// Remember that realm `index` of `agent` ran script `name` with `nonce`.
pub(crate) fn note_nonce(agent: *const Realm, index: u16, name: &str, nonce: &str) {
    NONCES.with(|n| {
        let mut n = n.borrow_mut();
        let entry = n.entry(realm_key(agent, index)).or_default();
        entry.by_script.insert(name.to_string(), nonce.to_string());
        entry.latest = Some(nonce.to_string());
    });
}

/// Forget a realm's nonces (its index is being given to a new realm).
pub(crate) fn forget_nonces(agent: *const Realm, index: u16) {
    NONCES.with(|n| n.borrow_mut().remove(&realm_key(agent, index)));
}

/// The nonce for an import made by `referrer` in the running realm: the
/// nonce of that script, or, for code without a script URL of its own
/// (`new Function`, `eval`), of the latest nonced script of the realm.
pub(crate) fn nonce_for(realm: &Realm, referrer: &str) -> Option<String> {
    NONCES.with(|n| {
        let n = n.borrow();
        let entry = n.get(&realm_key(realm as *const Realm, realm.current_realm))?;
        if let Some(nonce) = entry.by_script.get(referrer) {
            return Some(nonce.clone());
        }
        let has_url = Url::parse_absolute(referrer.strip_suffix("#inline").unwrap_or(referrer)).is_some();
        if has_url { None } else { entry.latest.clone() }
    })
}

// ------------------------------------------------------------ Trusted Types

/// Does a policy of the realm's CSP list require Trusted Types for
/// `'script'` sinks, enforced or report-only ("does sink type require
/// trusted types?" with report-only policies included)?
///
/// Sinks on hot paths (innerHTML, setAttribute) call this: in a document
/// realm the answer is cached for a state of `<head>` (its node and its
/// first and last children), where `<meta>` policies are inserted; header
/// policies do not change. A policy inserted in the middle of `<head>`
/// applies once `<head>` next changes at either end.
pub(crate) fn trusted_types_required() -> bool {
    csp_flags().trusted_types
}

/// What the realm's CSP list restricts beyond URLs, for checks on hot
/// paths (see [`trusted_types_required`] for the caching).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct CspFlags {
    /// Trusted Types are required for `'script'` sinks.
    pub trusted_types: bool,
    /// A policy has a script-src (or default-src) without
    /// `'unsafe-eval'`: compiling strings must be checked.
    pub eval: bool,
    /// The CSP list is not empty.
    pub any: bool,
}

/// Whether the realm has any policy (cached, see [`CspFlags`]).
pub(crate) fn has_policies() -> bool {
    csp_flags().any
}

fn csp_flags() -> CspFlags {
    let Some(st) = crate::host::try_state() else { return compute_flags() };
    let (worker, cached) = match st.try_borrow() {
        Ok(s) => (s.worker_info.is_some() || s.worker_csp.is_some(), s.trusted_types_cache.get()),
        Err(_) => return compute_flags(),
    };
    if worker {
        return compute_flags();
    }
    let key = with_doc(0, |doc| {
        let html = doc.child_elements(Document::ROOT).next();
        let head = html.and_then(|html| doc.child_elements(html).find(|&c| doc.is_element(c, "head")));
        head.map(|h| (h, doc.node(h).first_child, doc.node(h).last_child))
    });
    if let Some((k, required)) = cached {
        if k == key {
            return required;
        }
    }
    let flags = compute_flags();
    if let Ok(s) = st.try_borrow() {
        s.trusted_types_cache.set(Some((key, flags)));
    }
    flags
}

/// The state of document 0's `<head>` the Trusted Types cache is valid for.
pub(crate) type HeadKey = Option<(rabbithole_dom::NodeId, Option<rabbithole_dom::NodeId>, Option<rabbithole_dom::NodeId>)>;

fn compute_flags() -> CspFlags {
    if !may_have_policies() {
        return CspFlags::default();
    }
    let policies = policies();
    let trusted_types = policies.iter().any(|p| p.directive("require-trusted-types-for").is_some_and(|v| v.iter().any(|t| t.eq_ignore_ascii_case("'script'"))));
    CspFlags {
        any: !policies.is_empty(),
        trusted_types,
        eval: policies.iter().any(|p| eval_list(p).is_some_and(|l| !allows_all_eval(l, trusted_types))),
    }
}

/// The source list governing string compilation: script-src, else
/// default-src (CSP3 §4.2.3, EnsureCSPDoesNotBlockStringCompilation).
fn eval_list(p: &Policy) -> Option<&[String]> {
    p.directive("script-src").or_else(|| p.directive("default-src"))
}

/// `'unsafe-eval'` allows compiling any string. With Trusted Types
/// required, `'trusted-types-eval'` does too (the Trusted Types checks of
/// the sinks apply instead).
fn allows_all_eval(list: &[String], trusted_types: bool) -> bool {
    list.iter().any(|e| e.eq_ignore_ascii_case("'unsafe-eval'")) || (trusted_types && list.iter().any(|e| e.eq_ignore_ascii_case("'trusted-types-eval'")))
}

/// Whether `list` allows compiling `source`: [`allows_all_eval`], or an
/// `'eval-sha256-…'` (sha384, sha512) source matching its digest
/// (tentative CSP extension).
fn allows_eval(list: &[String], source: &str, trusted_types: bool) -> bool {
    if allows_all_eval(list, trusted_types) {
        return true;
    }
    list.iter().any(|e| {
        let Some(rest) = e.strip_prefix("'eval-").and_then(|r| r.strip_suffix('\'')) else { return false };
        let Some((alg, value)) = rest.split_once('-') else { return false };
        use ring::digest;
        let alg = match alg.to_ascii_lowercase().as_str() {
            "sha256" => &digest::SHA256,
            "sha384" => &digest::SHA384,
            "sha512" => &digest::SHA512,
            _ => return false,
        };
        let actual = rabbithole_net::transport::base64_encode(digest::digest(alg, source.as_bytes()).as_ref());
        let value = value.replace('-', "+").replace('_', "/");
        actual.trim_end_matches('=') == value.trim_end_matches('=')
    })
}

/// HostEnsureCanCompileStrings (installed on every realm): with a policy
/// whose script-src lacks `'unsafe-eval'`, report a violation (blocked
/// URI "eval", a sample with `'report-sample'`) and refuse enforced ones
/// with an EvalError. Without such a policy, one cached flag test.
pub(crate) fn ensure_can_compile_strings(realm: &mut Realm, kind: &str, source: &str) -> rabbithole_js::JsResult<()> {
    if !csp_flags().eval {
        return Ok(());
    }
    let wasm = kind == "wasm";
    let mut blocked = false;
    let trusted_types = trusted_types_required();
    for p in policies() {
        let Some(list) = eval_list(&p) else { continue };
        // WebAssembly compilation: 'wasm-unsafe-eval' suffices.
        if wasm && (allows_all_eval(list, false) || list.iter().any(|e| e.eq_ignore_ascii_case("'wasm-unsafe-eval'"))) {
            continue;
        }
        if !wasm && allows_eval(list, source, trusted_types) {
            continue;
        }
        let name = if p.directive("script-src").is_some() { "script-src" } else { "default-src" };
        let violation = Violation { effective_directive: "script-src".into(), violated_directive: name.into(), original_policy: p.serialized.clone(), report_only: p.report_only };
        let sample: String = if list.iter().any(|e| e.eq_ignore_ascii_case("'report-sample'")) { source.chars().take(40).collect() } else { String::new() };
        let url = with_env(|env| env.document_url());
        report_with_uri(realm, &violation, &url, if wasm { "wasm-eval" } else { "eval" }, &sample, None);
        blocked |= !p.report_only;
    }
    if blocked && wasm {
        return Err(realm.new_error("EvalError", "Refused to compile WebAssembly: 'wasm-unsafe-eval' is not an allowed source of script in the Content Security Policy."));
    }
    if blocked {
        return Err(realm.new_error("EvalError", "Refused to evaluate a string as JavaScript because 'unsafe-eval' is not an allowed source of script in the Content Security Policy."));
    }
    Ok(())
}

/// A cheap test before building the CSP list: no worker policies, no
/// header policies and no `<meta>` policy in `<head>` means no policy.
fn may_have_policies() -> bool {
    if crate::host::try_state().is_some_and(|s| s.try_borrow().is_ok_and(|s| s.worker_csp.is_some())) {
        return true;
    }
    if with_env(|env| !env.csp_headers().is_empty()) {
        return true;
    }
    with_doc(0, |doc| {
        let head = doc.child_elements(Document::ROOT).next().and_then(|html| doc.child_elements(html).find(|&c| doc.is_element(c, "head")));
        head.is_some_and(|head| doc.child_elements(head).any(|n| doc.is_element(n, "meta") && doc.attr(n, "http-equiv").is_some_and(|v| v.trim().eq_ignore_ascii_case("content-security-policy"))))
    })
}

/// Trusted Types: the string a sink taking `(TrustedHTML or DOMString)`
/// (or TrustedScript / TrustedScriptURL, by `type_name`) gets: "get
/// Trusted Type compliant string" once the CSP list requires Trusted
/// Types, else plain string conversion.
pub(crate) fn trusted_string(realm: &mut Realm, type_name: &str, value: Value, sink: &str) -> rabbithole_js::JsResult<String> {
    if trusted_types_required() {
        let global = Value::Object(realm.global());
        let f = realm.get_str(global.clone(), "__rhTrustedStringSink")?;
        if f.is_object() {
            let v = realm.call(f, global, &[Value::str(type_name), value, Value::str(sink)])?;
            return realm.to_rust_string(v);
        }
    }
    realm.to_rust_string(value)
}

/// `__rhNative.ttRequired()`.
pub(crate) fn tt_required_native(_realm: &mut Realm, _this: Value, _args: &[Value]) -> rabbithole_js::JsResult<Value> {
    Ok(Value::Bool(trusted_types_required()))
}

/// `__rhNative.cspList()`: the realm's CSP list as
/// `[{ policy, reportOnly, directives: { name: [values] } }]`.
pub(crate) fn csp_list_native(realm: &mut Realm, _this: Value, _args: &[Value]) -> rabbithole_js::JsResult<Value> {
    let mut out = Vec::new();
    for p in policies() {
        let o = realm.new_object();
        realm.set_str(Value::Object(o), "policy", Value::str(&p.serialized))?;
        realm.set_str(Value::Object(o), "reportOnly", Value::Bool(p.report_only))?;
        let directives = realm.new_object();
        for (name, values) in &p.directives {
            let list: Vec<Value> = values.iter().map(|v| Value::str(v)).collect();
            let list = realm.new_array_value(list);
            realm.set_str(Value::Object(directives), name, list)?;
        }
        realm.set_str(Value::Object(o), "directives", Value::Object(directives))?;
        out.push(Value::Object(o));
    }
    Ok(realm.new_array_value(out))
}

/// `__rhNative.cspReport(directive, blockedURI, sample, reportOnly,
/// policy)`: report a violation found by script (Trusted Types) with a
/// `securitypolicyviolation` event at the document (or worker global).
pub(crate) fn csp_report_native(realm: &mut Realm, _this: Value, args: &[Value]) -> rabbithole_js::JsResult<Value> {
    let directive = crate::host::arg_str(realm, args, 0)?;
    let blocked = crate::host::arg_str(realm, args, 1)?;
    let sample = crate::host::arg_str(realm, args, 2)?;
    let report_only = realm.to_boolean(&crate::host::arg(args, 3));
    let policy = crate::host::arg_str(realm, args, 4)?;
    let violation = Violation { effective_directive: directive.clone(), violated_directive: directive, original_policy: policy, report_only };
    let url = with_env(|env| env.document_url());
    report_with_uri(realm, &violation, &url, &blocked, &sample, None);
    Ok(Value::Undefined)
}
