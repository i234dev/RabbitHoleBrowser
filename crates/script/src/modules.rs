//! Module scripts: the module loader (specifier resolution, fetching,
//! per-host caching), import maps, JSON / CSS modules and
//! `import.meta.resolve`.
//!
//! The loader runs synchronously inside an entry point: it resolves a
//! specifier against the referrer (through the import map for bare
//! specifiers), fetches with [`HostEnv::fetch`](crate::HostEnv::fetch) and
//! compiles. Failures are logged with the specifier and URL.
//!
//! The page's thread does not wait for the network where it can be helped:
//! what a module script or an `import()` needs is requested in the background,
//! each module's imports as soon as it is here ([`graph_coming`]), and the
//! loader runs when nothing of the graph is on its way any more.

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
    /// Top-level `imports`.
    pub imports: SpecifierMap,
    /// `scopes`: (scope prefix, its specifier map).
    pub scopes: Vec<(String, SpecifierMap)>,
}

/// (Specifier key, address). `None`: an entry whose address is not a string,
/// which makes resolution fail.
pub type SpecifierMap = Vec<(String, Option<String>)>;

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
    /// Module scripts of the document waiting for their graph, compiled
    /// (`None`: they do not compile, which running them reports).
    entries: HashMap<NodeId, Option<ModuleId>>,
    /// `import()`s waiting for their graph.
    imports: Vec<WaitingImport>,
}

/// An `import()` whose module graph is on its way.
struct WaitingImport {
    /// Its module, as in [`ModuleState::cache`].
    key: String,
    /// Loads and evaluates it.
    job: rabbithole_js::Root,
}

impl ModuleState {
    /// The `import()`s still waiting, for a document that goes away.
    pub(crate) fn take_imports(&mut self) -> impl Sized + use<> {
        std::mem::take(&mut self.imports)
    }

    /// How long (ms) until there may be something to do for the modules on
    /// their way, by what was last seen of the network's results. What
    /// arrives during a turn of the event loop waits for the next one.
    pub(crate) fn due_in(&self, look: &rabbithole_net::wake::Look) -> Option<f64> {
        if self.prefetch.more || self.prefetch.taken {
            return Some(0.0);
        }
        (!self.prefetch.in_flight.is_empty() && look.stale()).then_some(0.0)
    }

    /// Whether modules are on their way, or an `import()` waits for some.
    pub(crate) fn waiting(&self) -> bool {
        !self.prefetch.in_flight.is_empty() || !self.imports.is_empty()
    }
}

type FetchResult = Result<rabbithole_net::Response, String>;

struct PendingImport {
    url: Url,
    kind: ModuleKind,
    /// Asked for by an `import()`, or by a module of its graph.
    dynamic: bool,
    rx: std::sync::mpsc::Receiver<FetchResult>,
    guard: Option<crate::csp::RedirectGuard>,
}

/// Keep redirect violations until the loader reaches this import in source order.
struct ImportResponse {
    result: FetchResult,
    targets: Vec<Url>,
    /// A module that came from another URL than the one asked for, compiled so
    /// that its imports could be requested. The loader takes it after its own
    /// checks of the response.
    compiled: Option<ModuleId>,
}

impl ImportResponse {
    fn new(result: FetchResult, guard: Option<crate::csp::RedirectGuard>) -> Self {
        Self { result, targets: guard.map(|g| g.take()).unwrap_or_default(), compiled: None }
    }
}

#[derive(Default)]
struct Prefetch {
    /// Requests still on the network, by key in the module map.
    in_flight: HashMap<String, PendingImport>,
    /// Responses that arrived before the loader asked for them.
    arrived: HashMap<String, ImportResponse>,
    /// JavaScript modules compiled on arrival (not yet handed to the engine).
    compiled: HashMap<String, ModuleId>,
    /// Modules whose requests were already prefetched, with the keys of what
    /// they ask for.
    expanded: HashMap<ModuleId, Vec<String>>,
    /// Responses are here that there was no time to compile.
    more: bool,
    /// Something arrived since scripts and `import()`s that wait were looked
    /// at by the event loop.
    taken: bool,
}

/// An import map with its keys resolved against the document base URL
/// and each specifier map sorted longest key first (HTML "sort and
/// normalize a specifier map").
#[derive(Debug, Default)]
pub(crate) struct NormalizedMap {
    imports: SpecifierMap,
    scopes: Vec<(String, SpecifierMap)>,
}

impl NormalizedMap {
    pub(crate) fn new(map: &ImportMap, doc_base: &Url) -> NormalizedMap {
        let entries = |m: &SpecifierMap| {
            let mut e: SpecifierMap = m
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
        let mut scopes: Vec<(String, SpecifierMap)> =
            map.scopes.iter().map(|(s, e)| (parse_url_like(s, doc_base).map(|u| u.to_string()).unwrap_or_else(|| s.clone()), entries(e))).collect();
        scopes.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
        NormalizedMap { imports: entries(&map.imports), scopes }
    }
}

/// Install the module loader and the `import.meta` hook on a realm.
pub(crate) fn install(realm: &mut Realm) {
    realm.set_module_loader(Box::new(load_module));
    realm.set_import_waiter(import_waits);
    realm.set_import_meta_hook(Box::new(decorate_import_meta));
    realm.set_compile_strings_hook(crate::csp::ensure_can_compile_strings);
}

// ------------------------------------------------------------- import maps

/// Parse import map JSON (`{"imports": {...}, "scopes": {...}}`) with the
/// realm's `JSON.parse`.
pub(crate) fn parse_import_map(realm: &mut Realm, json: &str) -> JsResult<ImportMap> {
    let global = Value::Object(realm.global());
    let json_obj = realm.get_str(global, "JSON")?;
    let _json_root = realm.root(json_obj.clone());
    let parse = realm.get_str(json_obj.clone(), "parse")?;
    let parsed = realm.call(parse, json_obj, &[Value::str(json)])?;
    let _parsed_root = realm.root(parsed.clone());
    let mut map = ImportMap::default();
    if !parsed.is_object() {
        return Err(realm.throw_type_error("Import map must be a JSON object"));
    }
    let imports = realm.get_str(parsed.clone(), "imports")?;
    map.imports = specifier_map(realm, &imports)?;
    let scopes = realm.get_str(parsed, "scopes")?;
    let _scopes_root = realm.root(scopes.clone());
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

fn specifier_map(realm: &mut Realm, v: &Value) -> JsResult<SpecifierMap> {
    let V::Object(o) = v.v() else { return Ok(Vec::new()) };
    let _map_root = realm.root_object(o);
    let mut out = Vec::new();
    for key in string_keys(realm, o) {
        let address = match realm.get_str(v.clone(), &key)?.v() {
            V::String(address) => Some(address.to_rust_string()),
            _ => None,
        };
        out.push((key, address));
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

/// HTML "resolve an imports match": `normalized` (`as_url` if it is one)
/// through one specifier map, the longest key first. The first entry that
/// matches decides, also when it leads nowhere.
fn resolve_imports_match(normalized: &str, as_url: Option<&Url>, entries: &SpecifierMap, base: &Url) -> Option<Result<Url, String>> {
    // (Of a `data:` or `blob:` URL, only the whole can be mapped.)
    let prefixes = as_url.is_none_or(Url::is_special);
    let (key, address) = entries.iter().find(|(key, _)| key == normalized || (prefixes && key.ends_with('/') && normalized.starts_with(key.as_str())))?;
    Some(resolve_entry(normalized, key, address.as_deref(), base))
}

fn resolve_entry(normalized: &str, key: &str, address: Option<&str>, base: &Url) -> Result<Url, String> {
    let address = address.ok_or_else(|| format!("The import map has no address for \"{key}\""))?;
    let url = parse_url_like(address, base).ok_or_else(|| format!("Import map address \"{address}\" for \"{key}\" is not a valid URL"))?;
    let prefix = url.to_string();
    if key.ends_with('/') && !prefix.ends_with('/') {
        return Err(format!("Import map address \"{address}\" for prefix \"{key}\" must end with \"/\""));
    }
    if key == normalized {
        return Ok(url);
    }
    // (`..` does not lead out of what the prefix stands for.)
    url.join(&normalized[key.len()..]).filter(|resolved| resolved.to_string().starts_with(&prefix))
        .ok_or_else(|| format!("Failed to resolve \"{normalized}\" through import map prefix \"{key}\""))
}

/// HTML "resolve a module specifier": import map scopes (for the
/// referrer), top-level imports, then URL-like specifiers.
pub(crate) fn resolve_specifier(map: &NormalizedMap, specifier: &str, referrer: &Url, doc_base: &Url) -> Result<Url, String> {
    let as_url = parse_url_like(specifier, referrer);
    let normalized = as_url.as_ref().map(|u| u.to_string()).unwrap_or_else(|| specifier.to_string());
    let referrer_str = referrer.to_string();
    for (prefix, entries) in &map.scopes {
        if *prefix == referrer_str || (prefix.ends_with('/') && referrer_str.starts_with(prefix.as_str())) {
            if let Some(r) = resolve_imports_match(&normalized, as_url.as_ref(), entries, doc_base) {
                return r;
            }
        }
    }
    if let Some(r) = resolve_imports_match(&normalized, as_url.as_ref(), &map.imports, doc_base) {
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
    let map_key = module_key(&url, ty);
    // Content Security Policy before the request, by the module's type:
    // JSON and text modules are connect-src requests, CSS modules
    // style-src-elem ones.
    let directive = kind.directive();
    // Imports carry the nonce of the script that imports them.
    let nonce = crate::csp::nonce_for(realm, referrer);
    let graph_check = |realm: &mut Realm, u: &rabbithole_net::Url, from: Option<&rabbithole_net::Url>| match crate::csp::worker_graph_blocks(realm, u, from) {
        Some(blocked) => blocked,
        None => crate::csp::blocks_module(realm, directive, u, nonce.as_deref(), from),
    };
    // A static import that a policy refuses is a failure to load the module
    // graph, not an exception.
    let graph_check = |realm: &mut Realm, u: &rabbithole_net::Url, from: Option<&rabbithole_net::Url>| {
        let blocked = graph_check(realm, u, from);
        if blocked {
            state().borrow_mut().modules.fetch_failed = true;
        }
        blocked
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
            prefetch_requests(realm, id, realm.is_dynamic_module_load());
            return Ok(id);
        }
    }
    let ImportResponse { result: resp, targets, compiled } = if url.scheme == "blob" {
        ImportResponse::new(crate::fetch::blob_url_response(&key).ok_or_else(|| format!("no blob for {key}")), None)
    } else if let Some(r) = wait_prefetched(realm, &map_key) {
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
        ModuleKind::JavaScript => match compiled.map_or_else(|| realm.compile_module(&text, &key), Ok) {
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
        prefetch_requests(realm, id, realm.is_dynamic_module_load());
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
        prefetch_requests(realm, id, realm.is_dynamic_module_load());
    }
}

/// A module's key in the module map: its URL and module type.
fn module_key(url: &Url, ty: Option<&str>) -> String {
    match ty {
        None => url.to_string(),
        Some(ty) => format!("{ty}\u{0}{url}"),
    }
}

/// Start background requests for every not-yet-known dependency of `id`.
fn prefetch_requests(realm: &mut Realm, id: ModuleId, dynamic: bool) {
    if state().borrow().modules.prefetch.expanded.contains_key(&id) {
        return;
    }
    // (Before the requests: a module can be among what it asks for.)
    state().borrow_mut().modules.prefetch.expanded.insert(id, Vec::new());
    let referrer = realm.module_url(id).to_string();
    let requests = realm.module_requests(id).to_vec();
    if requests.is_empty() {
        return;
    }
    let nonce = crate::csp::nonce_for(realm, &referrer);
    let keys = requests.iter().filter_map(|request| prefetch_request(realm, &referrer, request, nonce.as_deref(), dynamic)).collect();
    state().borrow_mut().modules.prefetch.expanded.insert(id, keys);
}

/// Start a background request for what `referrer` imports with `request`,
/// unless it is known. Returns its key in the module map; `None` for what the
/// loader refuses or gets without the network.
fn prefetch_request(realm: &mut Realm, referrer: &str, request: &str, nonce: Option<&str>, dynamic: bool) -> Option<String> {
    let (specifier, ty) = rabbithole_js::modules::split_module_request(request);
    let kind = ModuleKind::from_attribute(ty)?;
    let url = resolve_from(referrer, specifier).ok()?;
    let local = url.scheme == "blob" && kind == ModuleKind::JavaScript;
    if !(url.is_http() || local) || crate::csp::would_block_module(realm, kind.directive(), &url, nonce) {
        return None;
    }
    let key = module_key(&url, ty);
    {
        let st = state();
        let st = st.borrow();
        let m = &st.modules;
        if m.prefetch.in_flight.contains_key(&key) || m.prefetch.arrived.contains_key(&key) || m.here(&key).is_some() {
            return Some(key);
        }
    }
    // What it imports carries the nonce in its turn.
    if let Some(n) = nonce {
        crate::csp::note_nonce(realm as *const Realm, realm.current_realm, &url.to_string(), n);
    }
    if local {
        let source = utf8_decode(&crate::fetch::blob_url_response(&url.to_string()).filter(|r| kind.accepts_response(&url, r))?.body);
        let id = realm.compile_module(&source, &key).ok()?;
        state().borrow_mut().modules.prefetch.compiled.insert(key.clone(), id);
        prefetch_requests(realm, id, dynamic);
        return Some(key);
    }
    let (request, guard) = import_request(realm, referrer, &url, kind, nonce);
    if let Some(rx) = with_env(|env| if dynamic { env.fetch_background(request) } else { env.fetch_background_as_creator(request) }) {
        state().borrow_mut().modules.prefetch.in_flight.insert(key.clone(), PendingImport { url, kind, dynamic, rx, guard });
    }
    Some(key)
}

impl ModuleState {
    /// The compiled module of `key`, evaluated or not.
    fn here(&self, key: &str) -> Option<ModuleId> {
        self.cache.get(key).or_else(|| self.prefetch.compiled.get(key)).copied()
            .or_else(|| self.prefetch.arrived.get(key).and_then(|r| r.compiled))
    }

    /// Whether the module of a key or something it imports is on its way.
    fn coming(&self, keys: &[String]) -> bool {
        let mut seen = HashSet::new();
        let mut keys: Vec<&String> = keys.iter().collect();
        while let Some(key) = keys.pop() {
            if self.prefetch.in_flight.contains_key(key) {
                return true;
            }
            if let Some(imports) = self.here(key).filter(|id| seen.insert(*id)).and_then(|id| self.prefetch.expanded.get(&id)) {
                keys.extend(imports);
            }
        }
        false
    }
}

/// Whether something module `id` imports, directly or not, is still on its
/// way. Starts the requests for what is not. When it returns false, the loader
/// finds the graph without waiting, or fails.
pub(crate) fn graph_coming(realm: &mut Realm, id: ModuleId) -> bool {
    if !state().borrow().modules.scanned {
        collect_import_maps(realm);
    }
    let dynamic = realm.is_dynamic_module_load();
    prefetch_requests(realm, id, dynamic);
    pump_prefetches_for(realm, Some(PUMP_SLICE));
    let st = state();
    let st = st.borrow();
    let m = &st.modules;
    !m.prefetch.in_flight.is_empty() && m.prefetch.expanded.get(&id).is_some_and(|keys| m.coming(keys))
}

/// The realm's [`rabbithole_js::ImportWaiter`]: `import()` waits for its graph
/// without holding the thread.
fn import_waits(realm: &mut Realm, referrer: &str, request: &str, job: Value) -> bool {
    if !state().borrow().modules.scanned {
        collect_import_maps(realm);
    }
    let nonce = crate::csp::nonce_for(realm, referrer);
    let Some(key) = prefetch_request(realm, referrer, request, nonce.as_deref(), true) else { return false };
    // (A module of the map may not have been asked for its imports yet.)
    let here = state().borrow().modules.here(&key);
    if let Some(id) = here {
        prefetch_requests(realm, id, true);
    }
    if !state().borrow().modules.coming(std::slice::from_ref(&key)) {
        return false;
    }
    let job = realm.root(job);
    state().borrow_mut().modules.imports.push(WaitingImport { key, job });
    true
}

/// Take in the modules that arrived and go on with the `import()`s that have
/// all of theirs. Returns whether any did.
pub(crate) fn run_ready_imports(realm: &mut Realm) -> bool {
    {
        let st = state();
        let st = st.borrow();
        if st.modules.due_in(&st.looks.modules).is_none() {
            return false;
        }
    }
    pump_prefetches_for(realm, Some(PUMP_SLICE));
    let ready: Vec<WaitingImport> = {
        let st = state();
        let mut st = st.borrow_mut();
        let (waiting, ready) = std::mem::take(&mut st.modules.imports).into_iter().partition(|i| st.modules.coming(std::slice::from_ref(&i.key)));
        st.modules.imports = waiting;
        st.modules.prefetch.taken = false;
        ready
    };
    let any = !ready.is_empty();
    for import in ready {
        realm.begin_task();
        realm.enqueue_callback(import.job.value(), Value::Undefined, Vec::new());
        realm.run_jobs();
    }
    any
}

/// How long the modules that arrived are compiled at a time while nothing
/// waits for them on this thread.
const PUMP_SLICE: std::time::Duration = std::time::Duration::from_millis(8);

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
    let PendingImport { rx, guard, .. } = state().borrow_mut().modules.prefetch.in_flight.remove(key)?;
    state().borrow_mut().modules.prefetch.taken = true;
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
    pump_prefetches_for(realm, None);
}

/// [`pump_prefetches`] until `slice` has passed; the rest stays for later.
fn pump_prefetches_for(realm: &mut Realm, slice: Option<std::time::Duration>) {
    let start = std::time::Instant::now();
    let signal = with_env(|env| env.network_signal());
    {
        let st = state();
        let mut st = st.borrow_mut();
        st.modules.prefetch.more = false;
        st.looks.modules.take(signal.as_ref());
    }
    let keys: Vec<String> = state().borrow().modules.prefetch.in_flight.keys().cloned().collect();
    for key in keys {
        if slice.is_some_and(|d| start.elapsed() >= d) {
            state().borrow_mut().modules.prefetch.more = true;
            return;
        }
        let (mut r, url, kind, dynamic) = {
            let st = state();
            let mut st = st.borrow_mut();
            let in_flight = &mut st.modules.prefetch.in_flight;
            let Some(pending) = in_flight.get(&key) else { continue };
            let result = match pending.rx.try_recv() {
                Ok(r) => r,
                Err(std::sync::mpsc::TryRecvError::Empty) => continue,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => Err("module request dropped".to_string()),
            };
            let Some(PendingImport { url, kind, dynamic, guard, .. }) = in_flight.remove(&key) else { continue };
            st.modules.prefetch.taken = true;
            (ImportResponse::new(result, guard), url, kind, dynamic)
        };
        // Compile what may be used, to request its imports. Where a redirect
        // led is checked here without a report and again by the loader, which
        // also reports: until then the response is kept with its module.
        let direct = matches!(&r.result, Ok(resp) if url.without_fragment() == resp.url.without_fragment());
        let source = match &r.result {
            Ok(resp) if r.targets.is_empty() && kind == ModuleKind::JavaScript && kind.accepts_response(&url, resp) => {
                let nonce = crate::csp::nonce_for(realm, &key);
                (direct || !crate::csp::would_block_module(realm, kind.directive(), &resp.url, nonce.as_deref())).then(|| utf8_decode(&resp.body))
            }
            _ => None,
        };
        let compiled = source.and_then(|source| realm.compile_module(&source, &key).ok());
        {
            let st = state();
            let mut st = st.borrow_mut();
            match compiled.filter(|_| direct) {
                Some(id) => {
                    st.modules.prefetch.compiled.insert(key, id);
                }
                None => {
                    r.compiled = compiled;
                    st.modules.prefetch.arrived.insert(key, r);
                }
            }
        }
        if let Some(id) = compiled {
            prefetch_requests(realm, id, dynamic);
        }
    }
}

/// `new CSSStyleSheet()` with `replaceSync(text)` applied.
fn css_module_sheet(realm: &mut Realm, text: &str) -> JsResult<Value> {
    let global = Value::Object(realm.global());
    let ctor = realm.get_str(global, "CSSStyleSheet")?;
    let sheet = realm.construct(ctor.clone(), &[], ctor)?;
    let _sheet_root = realm.root(sheet.clone());
    let replace = realm.get_str(sheet.clone(), "replaceSync")?;
    realm.call(replace, sheet.clone(), &[Value::str(text)])?;
    Ok(sheet)
}

fn parse_json(realm: &mut Realm, text: &str) -> JsResult<Value> {
    let global = Value::Object(realm.global());
    let json = realm.get_str(global, "JSON")?;
    let _json_root = realm.root(json.clone());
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
pub(crate) fn compile_entry(realm: &mut Realm, source: &str, url: &str, external: bool) -> JsResult<ModuleId> {
    if !external {
        return realm.compile_module(source, url);
    }
    let cached = state().borrow().modules.cache.get(url).copied();
    match cached {
        Some(id) => Ok(id),
        None => {
            let id = realm.compile_module(source, url)?;
            state().borrow_mut().modules.cache.insert(url.to_string(), id);
            Ok(id)
        }
    }
}

/// Link and evaluate an entry ([`compile_entry`]). `fetch_failed` is about
/// its own graph, not about what `import()` asks for while it runs.
pub(crate) fn evaluate_compiled(realm: &mut Realm, id: ModuleId) -> JsResult<Value> {
    during_module_script(|| {
        realm.link_module(id)?;
        let result = realm.run_linked_module(id);
        state().borrow_mut().modules.fetch_failed = false;
        result
    })
}

/// Compile an entry, link and evaluate it.
pub(crate) fn evaluate_entry(realm: &mut Realm, source: &str, url: &str, external: bool) -> JsResult<Value> {
    let id = compile_entry(realm, source, url, external)?;
    evaluate_compiled(realm, id)
}

/// Whether a module that the document's script element `node` needs is still on
/// its way. The first call compiles the script and starts the requests.
pub(crate) fn script_graph_coming(realm: &mut Realm, node: NodeId, source: &str, url: &str, external: bool) -> bool {
    let known = state().borrow().modules.entries.get(&node).copied();
    let entry = known.unwrap_or_else(|| {
        collect_import_maps(realm);
        let entry = compile_entry(realm, source, url, external).ok();
        state().borrow_mut().modules.entries.insert(node, entry);
        entry
    });
    entry.is_some_and(|id| graph_coming(realm, id))
}

pub(crate) struct ModuleRun {
    pub result: Result<(), String>,
    /// The module or one it imports could not be fetched: nothing ran.
    pub not_fetched: bool,
}

/// Run a top-level module script: compile with its URL, link (fetching
/// dependencies), evaluate and drain jobs. Errors are logged. `node`: its
/// element, which [`script_graph_coming`] may have been asked about.
pub(crate) fn run_module_script(realm: &mut Realm, node: Option<NodeId>, source: &str, url: &str, external: bool) -> ModuleRun {
    collect_import_maps(realm);
    state().borrow_mut().modules.fetch_failed = false;
    let entry = node.and_then(|n| state().borrow_mut().modules.entries.remove(&n)).flatten();
    // (An inline script is named after the document, whose URL a script may
    // have changed meanwhile.)
    let r = match entry.filter(|id| realm.module_url(*id) == url) {
        Some(id) => evaluate_compiled(realm, id),
        None => evaluate_entry(realm, source, url, external),
    };
    // (The jobs may fetch modules of their own.)
    let not_fetched = std::mem::take(&mut state().borrow_mut().modules.fetch_failed);
    let _error_root = r.as_ref().err().map(|e| realm.root(e.clone()));
    realm.run_jobs();
    let result = match r {
        Ok(_) => Ok(()),
        Err(e) => {
            let msg = realm.error_to_string(&e);
            // A graph that failed to fetch is not an exception to report.
            if not_fetched {
                host::log("error", &format!("Uncaught {msg} ({url})"));
            } else {
                host::report_error(realm, &e, url);
            }
            Err(msg)
        }
    };
    ModuleRun { result, not_fetched }
}

/// Run a worker's entry module. `Ok(false)` is a load failure: the module
/// graph could not be fetched or compiled (the worker's creator gets a
/// plain `error` event); `Ok(true)` ran it, reporting an exception thrown
/// by evaluation as usual.
pub(crate) fn run_worker_module(realm: &mut Realm, source: &str, url: &str) -> bool {
    collect_import_maps(realm);
    state().borrow_mut().modules.fetch_failed = false;
    let r = evaluate_entry(realm, source, url, true);
    let fetch_failed = std::mem::take(&mut state().borrow_mut().modules.fetch_failed);
    let _error_root = r.as_ref().err().map(|e| realm.root(e.clone()));
    realm.run_jobs();
    let Err(e) = r else { return true };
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
            from: None,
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
            prefetch_requests(realm, id, false);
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
            // Where an allowed redirect led is expanded too.
            if matches!(case, "direct" | "allowed") {
                assert_eq!(leaves.len(), 1, "{case}");
                let (leaf, send_leaf) = leaves.pop().unwrap();
                assert_eq!(leaf.url.path, "/dir/leaf.js");
                send_leaf.send(Ok(response(&leaf.url, "console.log('leaf');"))).unwrap();
            } else {
                assert!(leaves.is_empty(), "{case}");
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
