//! Module scripts: the module loader (specifier resolution, fetching,
//! per-host caching), import maps, JSON / CSS modules and
//! `import.meta.resolve`.
//!
//! The loader runs synchronously inside an entry point: it resolves a
//! specifier against the referrer (through the import map for bare
//! specifiers), fetches with [`HostEnv::fetch`](crate::HostEnv::fetch) and
//! compiles. Failures are logged with the specifier and URL.

use crate::env::with_env;
use rabbithole_js::V;
use crate::host::{self, state};
use rabbithole_dom::{Document, NodeId};
use rabbithole_js::{JsResult, ModuleId, ObjectId, PropertyKey, Realm, Value, HIDDEN};
use rabbithole_net::Url;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// A parsed import map. Keys and addresses are kept as written and
/// resolved against the document base URL when used.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ImportMap {
    /// Top-level `imports`: (specifier key, address).
    pub imports: Vec<(String, String)>,
    /// `scopes`: (scope prefix, its specifier map).
    pub scopes: Vec<(String, Vec<(String, String)>)>,
}

impl ImportMap {
    /// Merge `other` into `self`; existing entries win (as in the HTML
    /// "merge existing and new import maps" algorithm).
    pub fn merge(&mut self, other: ImportMap) {
        for (k, v) in other.imports {
            if !self.imports.iter().any(|(e, _)| *e == k) {
                self.imports.push((k, v));
            }
        }
        for (scope, entries) in other.scopes {
            match self.scopes.iter_mut().find(|(s, _)| *s == scope) {
                Some((_, existing)) => {
                    for (k, v) in entries {
                        if !existing.iter().any(|(e, _)| *e == k) {
                            existing.push((k, v));
                        }
                    }
                }
                None => self.scopes.push((scope, entries)),
            }
        }
    }
}

/// Per-host module state (kept in [`crate::host::HostState`]).
#[derive(Default)]
pub struct ModuleState {
    /// Fetched modules by URL.
    pub cache: HashMap<String, ModuleId>,
    pub import_map: ImportMap,
    /// `<script type="importmap">` elements already merged.
    pub import_map_nodes: HashSet<NodeId>,
    /// Whether the document has been scanned for import maps at least once.
    pub scanned: bool,
    /// Modules fetched with `crossorigin=use-credentials`: what they import
    /// is requested with credentials too.
    pub include_credentials: HashSet<String>,
    /// A module of the graph being loaded could not be fetched (an error
    /// event at the script element, not a reported exception).
    pub fetch_failed: bool,
    /// `import_map` normalised against a base URL (the map and base it was
    /// computed from, to notice changes): resolving a specifier must not
    /// re-parse every key of a large map.
    normalized: Option<(ImportMap, String, Rc<NormalizedMap>)>,
    /// Module graph prefetching: dependencies are requested in parallel as
    /// soon as their importer is compiled, while the engine still loads
    /// (and evaluates) them depth-first in source order.
    prefetch: Prefetch,
}

type FetchResult = Result<rabbithole_net::Response, String>;

struct PendingImport {
    rx: std::sync::mpsc::Receiver<FetchResult>,
    guard: Option<crate::csp::RedirectGuard>,
}

/// Keep redirect violations until the loader reaches this import in source order.
struct ImportResponse {
    result: FetchResult,
    targets: Vec<Url>,
}

impl ImportResponse {
    fn new(result: FetchResult, guard: Option<crate::csp::RedirectGuard>) -> Self {
        Self { result, targets: guard.map(|g| g.take()).unwrap_or_default() }
    }
}

#[derive(Default)]
struct Prefetch {
    /// Requests still on the network, by URL.
    in_flight: HashMap<String, PendingImport>,
    /// Responses that arrived before the loader asked for them.
    arrived: HashMap<String, ImportResponse>,
    /// JavaScript modules compiled on arrival (not yet handed to the engine).
    compiled: HashMap<String, ModuleId>,
    /// Modules whose requests were already prefetched.
    expanded: HashSet<ModuleId>,
}

/// An import map with its keys resolved against the document base URL
/// and each specifier map sorted longest key first (HTML "sort and
/// normalize a specifier map").
#[derive(Debug, Default)]
pub(crate) struct NormalizedMap {
    imports: Vec<(String, String)>,
    scopes: Vec<(String, Vec<(String, String)>)>,
}

impl NormalizedMap {
    pub(crate) fn new(map: &ImportMap, doc_base: &Url) -> NormalizedMap {
        let entries = |m: &[(String, String)]| {
            let mut e: Vec<(String, String)> = m
                .iter()
                .map(|(k, v)| {
                    // Keys that are URL-like are normalised to absolute URLs.
                    let key = parse_url_like(k, doc_base).map(|u| u.to_string()).unwrap_or_else(|| k.clone());
                    (key, v.clone())
                })
                .collect();
            e.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
            e
        };
        let mut scopes: Vec<(String, Vec<(String, String)>)> =
            map.scopes.iter().map(|(s, e)| (parse_url_like(s, doc_base).map(|u| u.to_string()).unwrap_or_else(|| s.clone()), entries(e))).collect();
        scopes.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
        NormalizedMap { imports: entries(&map.imports), scopes }
    }
}

/// Install the module loader and the `import.meta` hook on a realm.
pub(crate) fn install(realm: &mut Realm) {
    realm.set_module_loader(Box::new(load_module));
    realm.set_import_meta_hook(Box::new(decorate_import_meta));
    realm.set_compile_strings_hook(crate::csp::ensure_can_compile_strings);
}

// ------------------------------------------------------------- import maps

/// Parse import map JSON (`{"imports": {...}, "scopes": {...}}`) with the
/// realm's `JSON.parse`. Invalid entries (non-string addresses) are skipped.
pub(crate) fn parse_import_map(realm: &mut Realm, json: &str) -> JsResult<ImportMap> {
    let global = Value::Object(realm.global());
    let json_obj = realm.get_str(global, "JSON")?;
    let parse = realm.get_str(json_obj.clone(), "parse")?;
    let parsed = realm.call(parse, json_obj, &[Value::str(json)])?;
    let mut map = ImportMap::default();
    if !parsed.is_object() {
        return Err(realm.throw_type_error("Import map must be a JSON object"));
    }
    let imports = realm.get_str(parsed.clone(), "imports")?;
    map.imports = specifier_map(realm, &imports)?;
    let scopes = realm.get_str(parsed, "scopes")?;
    if let V::Object(s) = scopes.v() {
        for key in string_keys(realm, s) {
            let entries = realm.get_str(scopes.clone(), &key)?;
            let entries = specifier_map(realm, &entries)?;
            map.scopes.push((key, entries));
        }
    }
    Ok(map)
}

fn string_keys(realm: &Realm, obj: ObjectId) -> Vec<String> {
    realm.obj(obj).props.keys().into_iter().filter_map(|k| k.as_str().map(|s| s.to_rust_string())).collect()
}

fn specifier_map(realm: &mut Realm, v: &Value) -> JsResult<Vec<(String, String)>> {
    let V::Object(o) = v.v() else { return Ok(Vec::new()) };
    let mut out = Vec::new();
    for key in string_keys(realm, o) {
        if let V::String(addr) = (realm.get_str(v.clone(), &key)?).v() {
            out.push((key, addr.to_rust_string()));
        }
    }
    Ok(out)
}

/// Merge every `<script type="importmap">` of the document not seen yet.
pub(crate) fn collect_import_maps(realm: &mut Realm) {
    let found: Vec<(NodeId, String)> = with_env(|env| {
        let doc: &Document = env.doc();
        doc.descendants(Document::ROOT)
            .filter(|&n| doc.is_element(n, "script") && doc.attr(n, "type").map(|t| t.trim().eq_ignore_ascii_case("importmap")).unwrap_or(false))
            .map(|n| (n, doc.text_content(n)))
            .collect()
    });
    state().borrow_mut().modules.scanned = true;
    for (node, text) in found {
        if !state().borrow_mut().modules.import_map_nodes.insert(node) {
            continue;
        }
        match parse_import_map(realm, &text) {
            Ok(map) => state().borrow_mut().modules.import_map.merge(map),
            Err(e) => {
                let msg = realm.error_to_string(&e);
                host::log("error", &format!("Invalid import map: {msg}"));
            }
        }
    }
}

// -------------------------------------------------------------- resolution

/// Parse `spec` as a URL-like specifier: a relative reference starting
/// with `/`, `./` or `../` (resolved against `base`) or an absolute URL.
fn parse_url_like(spec: &str, base: &Url) -> Option<Url> {
    if spec.starts_with('/') || spec.starts_with("./") || spec.starts_with("../") {
        return base.join(spec);
    }
    let colon = spec.find(':')?;
    let scheme = &spec[..colon];
    let valid = !scheme.is_empty() && scheme.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    if valid {
        Url::parse_absolute(spec)
    } else {
        None
    }
}

/// Resolve `normalized` through one specifier map (exact keys, then the
/// longest matching prefix key ending in `/`).
fn resolve_imports_match(normalized: &str, is_url: bool, entries: &[(String, String)], base: &Url) -> Option<Result<Url, String>> {
    for (key, addr) in entries {
        let key = key.as_str();
        if key == normalized {
            return Some(parse_url_like(addr, base).ok_or_else(|| format!("Import map address \"{addr}\" for \"{key}\" is not a valid URL")));
        }
        if key.ends_with('/') && normalized.starts_with(key) && (!is_url || key.contains(':')) {
            if !addr.ends_with('/') {
                return Some(Err(format!("Import map address \"{addr}\" for prefix \"{key}\" must end with \"/\"")));
            }
            let after = &normalized[key.len()..];
            let resolved = parse_url_like(addr, base).and_then(|a| a.join(after));
            return Some(resolved.ok_or_else(|| format!("Failed to resolve \"{normalized}\" through import map prefix \"{key}\"")));
        }
    }
    None
}

/// HTML "resolve a module specifier": import map scopes (for the
/// referrer), top-level imports, then URL-like specifiers.
pub(crate) fn resolve_specifier(map: &NormalizedMap, specifier: &str, referrer: &Url, doc_base: &Url) -> Result<Url, String> {
    let as_url = parse_url_like(specifier, referrer);
    let normalized = as_url.as_ref().map(|u| u.to_string()).unwrap_or_else(|| specifier.to_string());
    let referrer_str = referrer.to_string();
    for (prefix, entries) in &map.scopes {
        if *prefix == referrer_str || (prefix.ends_with('/') && referrer_str.starts_with(prefix.as_str())) {
            if let Some(r) = resolve_imports_match(&normalized, as_url.is_some(), entries, doc_base) {
                return r;
            }
        }
    }
    if let Some(r) = resolve_imports_match(&normalized, as_url.is_some(), &map.imports, doc_base) {
        return r;
    }
    as_url.ok_or_else(|| format!("Failed to resolve module specifier \"{specifier}\". Relative references must start with either \"/\", \"./\", or \"../\"."))
}

/// The base for resolving imports from `referrer` (a module or script URL;
/// inline scripts use the document URL, which maps to the base URL).
fn referrer_base(referrer: &str) -> Url {
    let (doc_url, base) = with_env(|env| (env.document_url(), env.base_url()));
    // The engine names inline scripts `<document URL>#inline`.
    let referrer = referrer.strip_suffix("#inline").unwrap_or(referrer);
    match Url::parse_absolute(referrer) {
        Some(u) if u.without_fragment().to_string() != doc_url.without_fragment().to_string() && (u.is_http() || !u.host.is_empty() || u.scheme == "file") => u,
        _ => base,
    }
}

fn resolve_from(referrer: &str, specifier: &str) -> Result<Url, String> {
    let base = referrer_base(referrer);
    let doc_base = with_env(|env| env.base_url());
    let map = {
        let st = state();
        let mut st = st.borrow_mut();
        let m = &mut st.modules;
        let base_key = doc_base.to_string();
        match &m.normalized {
            Some((src, b, n)) if *b == base_key && *src == m.import_map => n.clone(),
            _ => {
                let n = Rc::new(NormalizedMap::new(&m.import_map, &doc_base));
                m.normalized = Some((m.import_map.clone(), base_key, n.clone()));
                n
            }
        }
    };
    resolve_specifier(&map, specifier, &base, &doc_base)
}

// ------------------------------------------------------------------ loader

/// The module type a module request asks for (its `type` import
/// attribute; HTML "module type").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ModuleKind {
    JavaScript,
    Json,
    Css,
    Text,
}

impl ModuleKind {
    fn from_attribute(ty: Option<&str>) -> Option<ModuleKind> {
        match ty {
            None => Some(ModuleKind::JavaScript),
            Some("json") => Some(ModuleKind::Json),
            Some("css") => Some(ModuleKind::Css),
            Some("text") => Some(ModuleKind::Text),
            Some(_) => None,
        }
    }

    fn directive(self) -> &'static str {
        match self {
            Self::JavaScript => "script-src-elem",
            Self::Json | Self::Text => "connect-src",
            Self::Css => "style-src-elem",
        }
    }

    fn accepts_response(self, url: &Url, response: &rabbithole_net::Response) -> bool {
        response.status < 400 && self.accepts(url, &response.content_type)
    }

    /// Whether a response with this MIME type essence may be used for the
    /// module type (HTML "fetch a single module script", step 13).
    fn accepts(self, url: &Url, content_type: &str) -> bool {
        match self {
            // Local files and other URLs without a declared type are
            // treated as JavaScript.
            ModuleKind::JavaScript => crate::node::is_js_mime(content_type) || (content_type.is_empty() && !url.is_http()),
            ModuleKind::Json => is_json_mime(content_type),
            ModuleKind::Css => content_type == "text/css",
            ModuleKind::Text => true,
        }
    }
}

/// MIME Sniffing "JSON MIME type": a subtype ending in `+json`, or
/// `application/json` / `text/json`.
fn is_json_mime(essence: &str) -> bool {
    let token = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b));
    let Some((ty, sub)) = essence.split_once('/') else { return false };
    if !token(ty) || !token(sub) {
        return false;
    }
    essence == "application/json" || essence == "text/json" || sub.ends_with("+json")
}

/// The source text of a fetched module script with JavaScript module type,
/// or `None` when its MIME type does not allow running it.
pub fn module_script_text(resp: &rabbithole_net::Response) -> Option<String> {
    ModuleKind::JavaScript.accepts(&resp.url, &resp.content_type).then(|| utf8_decode(&resp.body))
}

/// Module scripts are always UTF-8 ("UTF-8 decode": a UTF-8 BOM is
/// removed, other byte order marks are not honoured).
fn utf8_decode(body: &[u8]) -> String {
    String::from_utf8_lossy(body.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(body)).into_owned()
}

/// The realm's module loader: resolve, fetch (synchronously), compile and
/// cache by URL.
fn load_module(realm: &mut Realm, referrer: &str, request: &str) -> Result<ModuleId, Value> {
    if !state().borrow().modules.scanned {
        collect_import_maps(realm);
    }
    let (specifier, ty) = rabbithole_js::modules::split_module_request(request);
    let Some(kind) = ModuleKind::from_attribute(ty) else {
        let msg = format!("\"{}\" is not a valid module type.", ty.unwrap_or_default());
        return Err(realm.throw_type_error(&msg));
    };
    let url = match resolve_from(referrer, specifier) {
        Ok(u) => u,
        Err(msg) => {
            // A dynamic import() rejects its promise: the page sees (or
            // catches) the error, as with an unhandled rejection.
            if !realm.is_dynamic_module_load() {
                host::log("error", &format!("Failed to load module \"{specifier}\" imported from {referrer}: TypeError: {msg}"));
            }
            return Err(realm.throw_type_error(&msg));
        }
    };
    let key = url.to_string();
    // The module map is keyed by (URL, module type).
    let map_key = match kind {
        ModuleKind::JavaScript => key.clone(),
        _ => format!("{}\u{0}{key}", ty.unwrap_or_default()),
    };
    // Content Security Policy before the request, by the module's type:
    // JSON and text modules are connect-src requests, CSS modules
    // style-src-elem ones.
    let directive = kind.directive();
    // Imports carry the nonce of the script that imports them.
    let nonce = crate::csp::nonce_for(realm, referrer);
    let graph_check = |realm: &mut Realm, u: &rabbithole_net::Url, from: Option<&rabbithole_net::Url>| match crate::csp::worker_graph_blocks(realm, u, from) {
        Some(blocked) => {
            // A static import the creator's policy refuses is a failure to
            // load the worker's module graph, not an exception it threw.
            if blocked {
                state().borrow_mut().modules.fetch_failed = true;
            }
            blocked
        }
        None => crate::csp::blocks_module(realm, directive, u, nonce.as_deref(), from),
    };
    if graph_check(realm, &url, None) {
        let msg = format!("Refused to load the module '{key}' because it violates the Content Security Policy");
        if !realm.is_dynamic_module_load() {
            host::log("error", &msg);
        }
        return Err(realm.throw_type_error(&msg));
    }
    // A cached entry may have been authorized by a different script nonce.
    // Check this import's policy before returning its record.
    if let Some(id) = state().borrow().modules.cache.get(&map_key) {
        return Ok(*id);
    }
    if let Some(n) = &nonce {
        crate::csp::note_nonce(realm as *const Realm, realm.current_realm, &key, n);
    }
    // Fetching and compiling a dependency is not script execution: the
    // time it takes (network, size of the graph) moves the running
    // script's deadline instead of eating its budget.
    let started = std::time::Instant::now();
    // blob: URLs (URL.createObjectURL) are served from the page's store.
    prefetch_requests_of(realm, referrer);
    if kind == ModuleKind::JavaScript {
        if let Some(id) = take_compiled(&key) {
            state().borrow_mut().modules.cache.insert(map_key, id);
            prefetch_requests(realm, id);
            return Ok(id);
        }
    }
    let ImportResponse { result: resp, targets } = if url.scheme == "blob" {
        ImportResponse::new(crate::fetch::blob_url_response(&key).ok_or_else(|| format!("no blob for {key}")), None)
    } else if let Some(r) = if kind == ModuleKind::JavaScript { wait_prefetched(realm, &key) } else { None } {
        r
    } else {
        let (request, guard) = import_request(realm, referrer, &url, kind, nonce.as_deref());
        // What `import()` asks for is the realm's own request.
        let dynamic = realm.is_dynamic_module_load();
        ImportResponse::new(with_env(|env| if dynamic { env.fetch(request) } else { env.fetch_as_creator(request) }), guard)
    };
    // Content Security Policy after a redirect: the redirect targets in
    // violation are reported, else the final URL is checked (with the
    // directive of the module's type).
    let mut redirect_blocked = false;
    for target in &targets {
        redirect_blocked |= graph_check(realm, target, Some(&url));
    }
    if redirect_blocked {
        let msg = format!("Refused to load the module '{key}' because it violates the Content Security Policy");
        if !realm.is_dynamic_module_load() {
            host::log("error", &msg);
        }
        return Err(realm.throw_type_error(&msg));
    }
    if let (Ok(r), true) = (&resp, targets.is_empty()) {
        let redirected = r.url.without_fragment() != url.without_fragment();
        if redirected && graph_check(realm, &r.url, Some(&url)) {
            let msg = format!("Refused to load the module '{key}' because it violates the Content Security Policy");
            if !realm.is_dynamic_module_load() {
                host::log("error", &msg);
            }
            return Err(realm.throw_type_error(&msg));
        }
    }
    let text = match resp {
        Ok(r) if kind.accepts_response(&url, &r) => utf8_decode(&r.body),
        other => {
            let reason = match other {
                Ok(r) if r.status < 400 => format!("unexpected MIME type \"{}\"", r.content_type),
                Ok(r) => format!("HTTP {}", r.status),
                Err(e) => e,
            };
            state().borrow_mut().modules.fetch_failed = true;
            let msg = if realm.is_dynamic_module_load() { format!("Failed to fetch dynamically imported module: {key}") } else { format!("Failed to load module script: {key}") };
            if !realm.is_dynamic_module_load() {
                host::log("error", &format!("Failed to load module \"{specifier}\" ({key}) imported from {referrer}: {reason}"));
            }
            return Err(realm.throw_type_error(&msg));
        }
    };
    let id = match kind {
        ModuleKind::JavaScript => match realm.compile_module(&text, &key) {
            Ok(id) => {
                if let Some(d) = realm.deadline {
                    realm.set_deadline(Some(d + started.elapsed()));
                }
                id
            }
            Err(e) => {
                let msg = realm.error_to_string(&e);
                host::log("error", &format!("Failed to compile module \"{specifier}\" ({key}): {msg}"));
                return Err(e);
            }
        },
        ModuleKind::Json => {
            let value = parse_json(realm, &text).inspect_err(|e| {
                let msg = realm.error_to_string(e);
                host::log("error", &format!("Failed to parse JSON module \"{specifier}\" ({key}): {msg}"));
            })?;
            realm.create_synthetic_module(&key, vec![("default".into(), value)])
        }
        ModuleKind::Css => {
            // A constructed CSSStyleSheet with the module's text.
            let sheet = css_module_sheet(realm, &text).inspect_err(|e| {
                let msg = realm.error_to_string(e);
                host::log("error", &format!("Failed to create CSS module \"{specifier}\" ({key}): {msg}"));
            })?;
            realm.create_synthetic_module(&key, vec![("default".into(), sheet)])
        }
        ModuleKind::Text => realm.create_synthetic_module(&key, vec![("default".into(), Value::str(&text))]),
    };
    state().borrow_mut().modules.cache.insert(map_key, id);
    if kind == ModuleKind::JavaScript {
        prefetch_requests(realm, id);
    }
    Ok(id)
}

/// `N.workletLoad(url)`: fetch a worklet's module script graph (HTML
/// "fetch a worklet script graph"): every module of the graph is a
/// script-src-elem request of the document (checked before the request and
/// after a redirect), and is compiled but not evaluated. Returns the
/// top-level module's source, or null when a request is blocked or fails.
pub(crate) fn worklet_load_native(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    const MAX_MODULES: usize = 64;
    // (A blocked import is reported without the position of the addModule call.)
    let _no_source = crate::csp::no_source_scope();
    let href = host::arg_str(realm, args, 0)?;
    // Worklet module requests: CORS, with credentials for the same origin.
    let destination = if host::arg_str(realm, args, 1)? == "audio" { rabbithole_net::Destination::AudioWorklet } else { rabbithole_net::Destination::PaintWorklet };
    let Some(top) = Url::parse_absolute(&href) else { return Ok(Value::Null) };
    let referer = crate::window::referrer_source(with_env(|env| env.document_url()));
    let mut queue = vec![top];
    let mut seen = HashSet::new();
    let mut top_source = None;
    while let Some(url) = queue.pop() {
        if !seen.insert(url.without_fragment().to_string()) {
            continue;
        }
        if seen.len() > MAX_MODULES {
            return Ok(Value::Null);
        }
        let local = url.scheme == "blob";
        if crate::csp::blocks(realm, "script-src-elem", &url, None, None) {
            return Ok(Value::Null);
        }
        let key = url.to_string();
        let mut guard = None;
        let resp = if local {
            crate::fetch::blob_url_response(&key).ok_or_else(|| format!("no blob for {key}"))
        } else {
            let mut request = module_request(&url, referer.clone(), ModuleKind::JavaScript).with_dest(destination);
            if let Some((check, g)) = crate::csp::redirect_check(crate::csp::RedirectKind::Url("script-src-elem")) {
                request.redirect_check = Some(check);
                guard = Some(g);
            }
            with_env(|env| env.fetch(request))
        };
        // Redirects refused (or reported) by a policy, else the final URL.
        let targets = guard.map(|g| g.take()).unwrap_or_default();
        let mut blocked = false;
        for target in &targets {
            blocked |= crate::csp::blocks(realm, "script-src-elem", target, Some(&url), None);
        }
        let Ok(resp) = resp else { return Ok(Value::Null) };
        if blocked || (targets.is_empty() && !local && resp.url.without_fragment() != url.without_fragment() && crate::csp::blocks(realm, "script-src-elem", &resp.url, Some(&url), None)) {
            return Ok(Value::Null);
        }
        if resp.status >= 400 || !ModuleKind::JavaScript.accepts(&url, &resp.content_type) {
            return Ok(Value::Null);
        }
        let text = utf8_decode(&resp.body);
        let base = if local { key.clone() } else { resp.url.to_string() };
        let Ok(id) = realm.compile_module(&text, &base) else { return Ok(Value::Null) };
        for request in realm.module_requests(id).to_vec() {
            let (specifier, _) = rabbithole_js::modules::split_module_request(&request);
            match resolve_from(&base, specifier) {
                Ok(u) => queue.push(u),
                Err(_) => return Ok(Value::Null),
            }
        }
        top_source.get_or_insert(text);
    }
    Ok(top_source.map_or(Value::Null, |s| Value::str(&s)))
}

/// `N.workletFunction(params, source, url)`: a worklet module's code (already
/// allowed as a script-src request) as a function of `params`, compiled
/// without the string-compilation check of `new Function`.
pub(crate) fn worklet_function_native(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let params = host::arg_str(realm, args, 0)?;
    let source = host::arg_str(realm, args, 1)?;
    let url = host::arg_str(realm, args, 2)?;
    realm.eval(&format!("(function({params}) {{\n{source}\n}})"), &url)
}

/// A module script request with the document's referrer policy: a CORS
/// request, as module scripts always are.
fn module_request(url: &Url, referer: Url, kind: ModuleKind) -> rabbithole_net::Request {
    let policy = crate::window::request_referrer_policy();
    // The request's destination follows the module type: JSON and text
    // modules are not scripts (their responses are not refused for an
    // image, audio or video MIME type), CSS modules are style requests.
    let (dest, name) = match kind {
        ModuleKind::JavaScript => (rabbithole_net::Destination::Script, None),
        ModuleKind::Css => (rabbithole_net::Destination::Style, None),
        ModuleKind::Json => (rabbithole_net::Destination::Empty, Some("json")),
        ModuleKind::Text => (rabbithole_net::Destination::Empty, Some("text")),
    };
    let mut request = rabbithole_net::Request::get(url.clone()).with_dest(dest).with_referer(referer).with_referrer_policy(policy);
    request.metadata_dest = name;
    // (The environment that sends it says whose request it is.)
    request.cors_from(false);
    request
}

/// Both import paths use the importing script's referrer policy and
/// check each redirect target before the network layer follows it.
fn import_request(realm: &Realm, referrer: &str, url: &Url, kind: ModuleKind, nonce: Option<&str>) -> (rabbithole_net::Request, Option<crate::csp::RedirectGuard>) {
    let referer = crate::window::referrer_source(with_env(|env| env.document_url()));
    let mut request = module_request(url, referer, kind);
    if let Some(p) = state().borrow().script_referrer_policies.get(referrer).copied() {
        request.referrer_policy = p;
    }
    {
        let state = state();
        let mut st = state.borrow_mut();
        if st.modules.include_credentials.contains(referrer) {
            st.modules.include_credentials.insert(url.to_string());
            if url.is_http() {
                request.credentials = rabbithole_net::CredentialsMode::Include;
            }
        }
    }
    let guard = crate::csp::module_redirect_check(realm, kind.directive(), nonce).map(|(check, guard)| {
        request.redirect_check = Some(check);
        guard
    });
    (request, guard)
}

/// Start background requests for the dependencies of the module at
/// `referrer`. Inline modules have no cache key, so look them up among the
/// newest records.
fn prefetch_requests_of(realm: &mut Realm, referrer: &str) {
    let cached = state().borrow().modules.cache.get(referrer).copied();
    let id = cached.or_else(|| {
        let n = realm.modules.len() as u32;
        (n.saturating_sub(256)..n).rev().map(ModuleId).find(|id| realm.module_url(*id) == referrer)
    });
    if let Some(id) = id {
        prefetch_requests(realm, id);
    }
}

/// Start background requests for every not-yet-known dependency of `id`.
fn prefetch_requests(realm: &mut Realm, id: ModuleId) {
    if !state().borrow_mut().modules.prefetch.expanded.insert(id) {
        return;
    }
    let referrer = realm.module_url(id).to_string();
    let specs = realm.module_requests(id).to_vec();
    if specs.is_empty() {
        return;
    }
    let nonce = crate::csp::nonce_for(realm, &referrer);
    for spec in specs {
        let (spec, ty) = rabbithole_js::modules::split_module_request(&spec);
        if ty.is_some() {
            continue;
        }
        let Ok(url) = resolve_from(&referrer, spec) else { continue };
        if !url.is_http() || crate::csp::would_block_module(realm, &url, nonce.as_deref()) {
            continue;
        }
        let key = url.to_string();
        {
            let st = state();
            let st = st.borrow();
            let m = &st.modules;
            if m.cache.contains_key(&key) || m.prefetch.in_flight.contains_key(&key) || m.prefetch.arrived.contains_key(&key) || m.prefetch.compiled.contains_key(&key) {
                continue;
            }
        }
        let (request, guard) = import_request(realm, &referrer, &url, ModuleKind::JavaScript, nonce.as_deref());
        let dynamic = realm.is_dynamic_module_load();
        if let Some(rx) = with_env(|env| if dynamic { env.fetch_background(request) } else { env.fetch_background_as_creator(request) }) {
            state().borrow_mut().modules.prefetch.in_flight.insert(key, PendingImport { rx, guard });
        }
    }
}

fn take_compiled(key: &str) -> Option<ModuleId> {
    state().borrow_mut().modules.prefetch.compiled.remove(key)
}

/// A prefetched module response, waiting for it if it is still in flight.
/// While waiting, other
/// arrivals are compiled and their own dependencies requested, so the whole
/// graph downloads in parallel. Waiting is network time, not script time.
fn wait_prefetched(realm: &mut Realm, key: &str) -> Option<ImportResponse> {
    if let Some(r) = state().borrow_mut().modules.prefetch.arrived.remove(key) {
        return Some(r);
    }
    let PendingImport { rx, guard } = state().borrow_mut().modules.prefetch.in_flight.remove(key)?;
    let t = std::time::Instant::now();
    let signal = with_env(|env| env.network_signal());
    let result = loop {
        let seen = signal.as_ref().map(|s| s.arrivals());
        match rx.recv_timeout(std::time::Duration::from_millis(if signal.is_some() { 0 } else { 2 })) {
            Ok(r) => break r,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => pump_prefetches(realm),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break Err("module request dropped".to_string()),
        }
        if let (Some(signal), Some(seen)) = (&signal, seen) {
            signal.wait(seen, None);
        }
    };
    rabbithole_js::exclude_from_watchdog(t.elapsed());
    Some(ImportResponse::new(result, guard))
}

/// Collect finished prefetches: compile JavaScript ones (a failure is left
/// for the loader to reproduce and report in order) and prefetch their
/// dependencies in turn.
fn pump_prefetches(realm: &mut Realm) {
    let done: Vec<(String, ImportResponse)> = {
        let st = state();
        let mut st = st.borrow_mut();
        let p = &mut st.modules.prefetch;
        let keys: Vec<String> = p.in_flight.keys().cloned().collect();
        keys.into_iter()
            .filter_map(|k| {
                let result = match p.in_flight[&k].rx.try_recv() {
                    Ok(r) => r,
                    Err(std::sync::mpsc::TryRecvError::Empty) => return None,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => Err("module request dropped".to_string()),
                };
                let pending = p.in_flight.remove(&k)?;
                Some((k, ImportResponse::new(result, pending.guard)))
            })
            .collect()
    };
    for (key, r) in done {
        // Only direct, valid responses can be expanded immediately. Leave
        // redirects and policy reports to the normal loader before compiling
        // the module or starting any requests for its dependencies.
        let compiled = match &r.result {
            Ok(resp) if r.targets.is_empty() => Url::parse_absolute(&key)
                .filter(|url| url.without_fragment() == resp.url.without_fragment() && ModuleKind::JavaScript.accepts_response(url, resp))
                .and_then(|_| realm.compile_module(&utf8_decode(&resp.body), &key).ok()),
            _ => None,
        };
        match compiled {
            Some(id) => {
                state().borrow_mut().modules.prefetch.compiled.insert(key, id);
                prefetch_requests(realm, id);
            }
            None => {
                state().borrow_mut().modules.prefetch.arrived.insert(key, r);
            }
        }
    }
}

/// `new CSSStyleSheet()` with `replaceSync(text)` applied.
fn css_module_sheet(realm: &mut Realm, text: &str) -> JsResult<Value> {
    let global = Value::Object(realm.global());
    let ctor = realm.get_str(global, "CSSStyleSheet")?;
    let sheet = realm.construct(ctor.clone(), &[], ctor)?;
    let replace = realm.get_str(sheet.clone(), "replaceSync")?;
    realm.call(replace, sheet.clone(), &[Value::str(text)])?;
    Ok(sheet)
}

fn parse_json(realm: &mut Realm, text: &str) -> JsResult<Value> {
    let global = Value::Object(realm.global());
    let json = realm.get_str(global, "JSON")?;
    let parse = realm.get_str(json.clone(), "parse")?;
    realm.call(parse, json, &[Value::str(text)])
}

// ------------------------------------------------------------- import.meta

/// Adds `import.meta.resolve(specifier)`.
fn decorate_import_meta(realm: &mut Realm, id: ModuleId, meta: ObjectId) {
    let url = Rc::new(realm.module_url(id).to_string());
    let f = realm.new_native_function_full("resolve", 1, import_meta_resolve, Some(url), Vec::new(), false);
    realm.define_property(meta, PropertyKey::str("resolve"), Value::Object(f), HIDDEN);
}

fn import_meta_resolve(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let referrer = host::native_data::<String>(realm).map(|s| s.to_string()).unwrap_or_default();
    let spec = host::arg_str(realm, args, 0)?;
    match resolve_from(&referrer, &spec) {
        Ok(u) => Ok(Value::str(&u.to_string())),
        Err(msg) => Err(realm.throw_type_error(&msg)),
    }
}

// ---------------------------------------------------------------- entry

/// While evaluating a module, document.write with no parser insertion
/// point may not open a replacement document.
fn during_module_script<T>(run: impl FnOnce() -> T) -> T {
    let state = host::state();
    let saved = std::mem::replace(&mut state.borrow_mut().running_module_script, true);
    let result = run();
    state.borrow_mut().running_module_script = saved;
    result
}

/// External entries and their imports share one record per URL. Register
/// the entry before linking so even a back edge in a static graph sees it.
/// Inline scripts can share a base URL while having independent source.
pub(crate) fn evaluate_entry(realm: &mut Realm, source: &str, url: &str, external: bool) -> JsResult<Value> {
    during_module_script(|| {
        if !external {
            return realm.run_module(source, url);
        }
        let cached = state().borrow().modules.cache.get(url).copied();
        let id = match cached {
            Some(id) => id,
            None => {
                let id = realm.compile_module(source, url)?;
                state().borrow_mut().modules.cache.insert(url.to_string(), id);
                id
            }
        };
        realm.run_compiled_module(id)
    })
}

/// Run a top-level module script: compile with its URL, link (fetching
/// dependencies), evaluate and drain jobs. Errors are logged.
pub(crate) fn run_module_script(realm: &mut Realm, source: &str, url: &str, external: bool) -> Result<(), String> {
    collect_import_maps(realm);
    state().borrow_mut().modules.fetch_failed = false;
    let r = evaluate_entry(realm, source, url, external);
    realm.run_jobs();
    match r {
        Ok(_) => Ok(()),
        Err(e) => {
            let msg = realm.error_to_string(&e);
            // A graph that failed to fetch is not an exception to report.
            if std::mem::take(&mut state().borrow_mut().modules.fetch_failed) {
                host::log("error", &format!("Uncaught {msg} ({url})"));
            } else {
                host::report_error(realm, &e, url);
            }
            Err(msg)
        }
    }
}

/// Run a worker's entry module. `Ok(false)` is a load failure: the module
/// graph could not be fetched or compiled (the worker's creator gets a
/// plain `error` event); `Ok(true)` ran it, reporting an exception thrown
/// by evaluation as usual.
pub(crate) fn run_worker_module(realm: &mut Realm, source: &str, url: &str) -> bool {
    collect_import_maps(realm);
    state().borrow_mut().modules.fetch_failed = false;
    let r = evaluate_entry(realm, source, url, true);
    realm.run_jobs();
    let Err(e) = r else { return true };
    let fetch_failed = std::mem::take(&mut state().borrow_mut().modules.fetch_failed);
    let syntax = realm.error_to_string(&e).starts_with("SyntaxError");
    if fetch_failed || syntax {
        let msg = realm.error_to_string(&e);
        host::log("error", &format!("Uncaught {msg} ({url})"));
        return false;
    }
    host::report_error(realm, &e, url);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{setup, MockEnv};
    use crate::ScriptHost;
    use rabbithole_net::Response;

    const ENTRY: &str = "https://example.test/dir/entry.js";

    fn response(url: &Url, source: &str) -> Response {
        Response {
            url: url.clone(),
            opaque: false,
            status: 200,
            content_type: "text/javascript".into(),
            charset: None,
            headers: Vec::new(),
            body: source.as_bytes().to_vec(),
            status_text: None,
        }
    }

    /// Start real prefetches, with the mock keeping the sending ends of
    /// the channels so the test controls the order of delivery.
    fn start_prefetch(env: &mut MockEnv, host: &mut ScriptHost, source: &str) {
        env.background_requests = Some(Vec::new());
        host.enter(env, |realm| {
            let id = realm.compile_module(source, ENTRY).unwrap();
            state().borrow_mut().modules.cache.insert(ENTRY.into(), id);
            prefetch_requests(realm, id);
        });
    }

    #[test]
    fn module_prefetch_checks_out_of_order_responses_before_expanding_them() {
        let source = "import './first.js'; import './second.js'; console.log('entry');";
        for case in ["direct", "allowed", "blocked", "intermediate", "mime", "status"] {
            let (mut env, mut host) = setup(r#"<head><meta http-equiv="Content-Security-Policy" content="script-src 'self'"></head>"#);
            start_prefetch(&mut env, &mut host, source);
            let mut requests = env.background_requests.take().unwrap();
            assert_eq!(requests.len(), 2);
            let (second, send_second) = requests.pop().unwrap();
            let (first, send_first) = requests.pop().unwrap();
            assert_eq!(first.url.path, "/dir/first.js");
            assert_eq!(second.url.path, "/dir/second.js");

            let mut early = response(&second.url, "import './leaf.js'; console.log('second');");
            let forbidden = Url::parse_absolute("https://other.test/second.js").unwrap();
            let result = match case {
                "intermediate" => {
                    let check = second.redirect_check.as_ref().unwrap();
                    assert!((check.0)(&forbidden));
                    Err("redirect refused".to_string())
                }
                _ => {
                    match case {
                        "allowed" => early.url = second.url.join("./target.js").unwrap(),
                        "blocked" => early.url = forbidden,
                        "mime" => early.content_type = "text/plain".into(),
                        "status" => early.status = 404,
                        _ => {}
                    }
                    Ok(early)
                }
            };
            // Only the second response is available. The first is still pending.
            env.background_requests = Some(Vec::new());
            send_second.send(result).unwrap();
            host.enter(&mut env, pump_prefetches);
            let mut leaves = env.background_requests.take().unwrap();
            if case == "direct" {
                assert_eq!(leaves.len(), 1);
                let (leaf, send_leaf) = leaves.pop().unwrap();
                assert_eq!(leaf.url.path, "/dir/leaf.js");
                send_leaf.send(Ok(response(&leaf.url, "console.log('leaf');"))).unwrap();
            } else {
                assert!(leaves.is_empty(), "{case}");
            }
            if case == "allowed" {
                env.fetches.insert("https://example.test/dir/leaf.js".into(), (200, "text/javascript".into(), "console.log('leaf');".into()));
            }
            send_first.send(Ok(response(&first.url, "console.log('first');"))).unwrap();
            let result = host.run_external_module(&mut env, source, ENTRY);
            let logs: Vec<_> = env.logs.iter().filter(|(level, _)| level == "log").map(|(_, msg)| msg.as_str()).collect();
            match case {
                "direct" | "allowed" => {
                    result.unwrap();
                    assert_eq!(logs, ["first", "leaf", "second", "entry"], "{case}");
                }
                _ => {
                    let reason = if matches!(case, "blocked" | "intermediate") { "Content Security Policy" } else { "Failed to load module script" };
                    assert!(result.unwrap_err().contains(reason), "{case}: {:?}", env.errors());
                    assert!(logs.is_empty(), "{case}");
                    assert!(!host.state.borrow().modules.cache.contains_key(&second.url.to_string()));
                }
            }
        }
    }

    #[test]
    fn module_prefetch_checks_worker_creator_policy_while_waiting() {
        let (mut env, mut host) = setup("<body></body>");
        let policies = rabbithole_net::csp::parse_header("worker-src 'self'", &env.url, false);
        host.set_worker_graph_csp(Some(policies));
        let source = "import './first.js'; import 'https://other.test/second.js';";
        start_prefetch(&mut env, &mut host, source);
        let mut requests = env.background_requests.take().unwrap();
        assert_eq!(requests.len(), 1);
        let (request, send) = requests.pop().unwrap();
        assert_eq!(request.url.path, "/dir/first.js");
        let target = Url::parse_absolute("https://other.test/target.js").unwrap();
        let check = request.redirect_check.as_ref().unwrap();
        assert!((check.0)(&target));
        send.send(Err("redirect refused".into())).unwrap();
        let result = host.run_external_module(&mut env, source, ENTRY);
        assert!(result.unwrap_err().contains("Content Security Policy"));
        let violations = host.set_worker_graph_csp(None);
        assert_eq!(violations.len(), 1);
        // The report names what was asked for, not where the redirect led.
        assert_eq!(violations[0].1, request.url);
    }
}
