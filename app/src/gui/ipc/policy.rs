//! The browser's per-site policy for what a renderer process may ask for.
//! Pure functions over the process's site keys: no I/O,
//! no process state. `host` applies them to every request it receives, because
//! a compromised renderer controls every field it sends. See
//! docs/multiprocess.md ("Strict site policy").
//!
//! A production renderer is permanently bound to at most one site.
//!
//! - network: only `http:`/`https:` requests of bounded size. A request whose
//!   initiator is a site of the process runs as requested; a foreign initiator
//!   runs without credentials (no cookies sent or stored, no cached credentialed
//!   response); no initiator becomes the process's primary site, except for
//!   navigations to a site of the process;
//! - cookies (`document.cookie`) and storage: only for URLs and origins of the
//!   process's sites;
//! - `file:` reads: only in a `file://` process;
//! - `document_changed`: the origin must be opaque or of the process's sites.
//!
//! Only unbound unit test fixtures use `restrict == false`, which applies
//! the size bounds and the scheme checks but no site checks.

use rabbithole_engine::net::{self, site_key, CacheMode, CredentialsMode, Request, Url};

use super::sites;

/// Largest request body a renderer may send (one channel message carries it).
pub const MAX_BODY: usize = 32 * 1024 * 1024;
/// Largest URL, as text.
pub const MAX_URL: usize = 64 * 1024;
/// Most request headers, and the largest header name, value and total.
pub const MAX_HEADERS: usize = 128;
pub const MAX_HEADER_NAME: usize = 256;
pub const MAX_HEADER_VALUE: usize = 64 * 1024;
pub const MAX_HEADER_BYTES: usize = 256 * 1024;
/// Largest request method and body content type.
pub const MAX_METHOD: usize = 32;
pub const MAX_CONTENT_TYPE: usize = 1024;
/// Largest `localStorage` key and value a renderer may write (the 5 MiB quota
/// is enforced on top of this).
pub const MAX_STORAGE_KEY: usize = 1024 * 1024;
pub const MAX_STORAGE_VALUE: usize = 6 * 1024 * 1024;
/// Largest origin, IndexedDB database name and cookie value.
pub const MAX_ORIGIN: usize = 4096;
pub const MAX_IDB_NAME: usize = 64 * 1024;
pub const MAX_COOKIE: usize = 16 * 1024;
/// Most subprotocols of a WebSocket handshake, and the largest one.
pub const MAX_PROTOCOLS: usize = 32;
pub const MAX_PROTOCOL: usize = 256;
/// Largest `file:` response the browser sends (one channel message).
pub const MAX_FILE: u64 = 32 * 1024 * 1024;
/// Largest WebSocket data message a renderer may send.
pub const MAX_WS_MESSAGE: usize = 1024 * 1024;

/// What the policy knows about the renderer process.
#[derive(Clone, Debug)]
pub struct Scope {
    /// Site keys hosted by the process (never opaque ones).
    pub keys: Vec<String>,
    /// Navigation-only site of a credentialless iframe. Never in `keys`.
    frame_site: Option<String>,
    /// False only for a test fixture with no site policy.
    pub restrict: bool,
}

impl Scope {
    pub fn new(keys: Vec<String>, restrict: bool) -> Scope {
        Scope { keys, restrict, frame_site: None }
    }

    pub fn opaque_frame(site: String) -> Self {
        Self { keys: Vec::new(), restrict: true, frame_site: Some(site) }
    }

    pub fn is_opaque_frame(&self) -> bool {
        self.frame_site.is_some()
    }

    fn frame_client(&self) -> Option<net::Initiator> {
        let site = self.frame_site.as_ref()?;
        Some(net::Initiator::Opaque(Url::parse_absolute(&format!("{site}/"))))
    }

    /// The browser-issued document may follow same-site redirects. This
    /// does not grant the process any of that site's origins.
    pub fn allows_navigation(&self, url: &Url) -> bool {
        match &self.frame_site {
            Some(site) => url.is_http() && site_key(url) == *site,
            None => self.hosts(url),
        }
    }

    /// Does the process host the site of `url`?
    pub fn hosts(&self, url: &Url) -> bool {
        let key = site_key(url);
        !sites::is_opaque(&key) && self.keys.iter().any(|k| *k == key)
    }

    /// Is this the process of the pages the browser makes?
    pub fn is_internal(&self) -> bool {
        self.hosts_key(sites::INTERNAL)
    }

    fn hosts_key(&self, key: &str) -> bool {
        self.keys.iter().any(|k| k == key)
    }

    /// The URL a request without initiator is attributed to: the first web
    /// site of the process.
    pub fn primary_url(&self) -> Option<Url> {
        let key = self.keys.iter().find(|k| k.starts_with("https://") || k.starts_with("http://"))?;
        Url::parse_absolute(&format!("{key}/"))
    }
}

/// Why a request was refused (for the log: no user data in it).
#[derive(Debug, PartialEq, Eq)]
pub struct Refusal(pub &'static str);

/// A request the policy lets through, possibly changed.
#[derive(Debug)]
pub struct NetPlan {
    pub request: Request,
    /// False: run without cookies or cached credentialed responses.
    pub credentials: bool,
}

fn url_ok(url: &Url) -> bool {
    // A cheap upper bound first: no field can be longer than the whole.
    let parts = url.scheme.len() + url.username.len() + url.password.len() + url.host.len() + url.path.len() + url.query.as_ref().map_or(0, |q| q.len()) + url.fragment.as_ref().map_or(0, |f| f.len());
    parts <= MAX_URL
}

/// Bounds of the parts of a request that are not URLs.
fn shape_ok(req: &Request) -> Result<(), Refusal> {
    if req.method.is_empty() || req.method.len() > MAX_METHOD || !req.method.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err(Refusal("bad method"));
    }
    if !url_ok(&req.url) || req.referer.as_ref().is_some_and(|u| !url_ok(u)) || req.client().creator().is_some_and(|u| !url_ok(u)) {
        return Err(Refusal("URL too long"));
    }
    if req.headers.len() > MAX_HEADERS {
        return Err(Refusal("too many headers"));
    }
    let mut total = 0usize;
    for (name, value) in &req.headers {
        let value = value.as_bytes();
        if name.len() > MAX_HEADER_NAME || value.len() > MAX_HEADER_VALUE {
            return Err(Refusal("header too large"));
        }
        total += name.len() + value.len();
    }
    if total > MAX_HEADER_BYTES {
        return Err(Refusal("headers too large"));
    }
    if let Some(form) = &req.form_action {
        let (policies, _, url) = form.parts();
        if !url_ok(&url) || policies.iter().map(|(text, own, _)| text.len() + own.path.len()).sum::<usize>() > MAX_HEADER_BYTES {
            return Err(Refusal("policies too large"));
        }
    }
    if let Some(body) = &req.body {
        if body.data.len() > MAX_BODY {
            return Err(Refusal("body too large"));
        }
        if body.content_type.len() > MAX_CONTENT_TYPE {
            return Err(Refusal("content type too long"));
        }
    }
    Ok(())
}

/// Is `url` a document of a web site (not `about:`, `data:`, `blob:`...)?
fn is_web(url: &Url) -> bool {
    matches!(url.scheme.as_str(), "http" | "https" | "file")
}

/// What the initiator of a request (or a WebSocket) says about it.
enum Party {
    /// A site of the process.
    Own,
    /// Another site: no credentials.
    Foreign,
    /// None, or a document without a site (`about:blank` inherits its parent's).
    Unknown,
}

fn classify(client: &net::Initiator, scope: &Scope) -> Party {
    // Only the browser starts a load on the user's behalf: a renderer's claim
    // to be it counts as nothing.
    match client.creator() {
        Some(i) if is_web(i) => {
            if scope.hosts(i) {
                Party::Own
            } else {
                Party::Foreign
            }
        }
        _ => Party::Unknown,
    }
}

/// The initiating document's scheme still matters to mixed content.
/// Apply this to the issued order and again at the transport boundary.
pub(crate) fn opaque_frame_request(req: &mut Request) {
    let creator = req.client().creator().cloned();
    req.set_client(net::Initiator::Opaque(creator));
    req.credentials = CredentialsMode::Omit;
    req.cache = CacheMode::NoStore;
}

/// Apply the policy to a `NetStart` request.
pub fn plan_net(mut req: Request, scope: &Scope) -> Result<NetPlan, Refusal> {
    if !matches!(req.url.scheme.as_str(), "http" | "https") || !req.url.has_host || req.url.host.is_empty() {
        return Err(Refusal("scheme not allowed"));
    }
    shape_ok(&req)?;
    if !scope.restrict {
        return Ok(NetPlan { request: req, credentials: true });
    }
    if let Some(client) = scope.frame_client() {
        // Only a browser-issued iframe load can be a navigation here.
        // Keep its creator for mixed content. Attribute all other traffic,
        // even requests without a tab, to the renderer's fixed site.
        if !req.dest.is_navigation() {
            req.referer = None;
            req.set_client(client);
        }
        opaque_frame_request(&mut req);
        return Ok(NetPlan { request: req, credentials: false });
    }
    // A navigation to a site of the process: the initiator only matters for
    // SameSite decisions, which the browser makes itself.
    if req.dest.is_navigation() && scope.hosts(&req.url) {
        return Ok(NetPlan { request: req, credentials: true });
    }
    let credentials = match classify(req.client(), scope) {
        Party::Own => true,
        Party::Foreign => false,
        Party::Unknown => match scope.primary_url() {
            // Attributed to the process's own site, for credentials; it stays
            // cross-site for SameSite and `Origin`.
            Some(primary) => {
                req.set_client(net::Initiator::Opaque(Some(primary)));
                true
            }
            None => false,
        },
    };
    if !credentials {
        no_credentials(&mut req);
    }
    Ok(NetPlan { request: req, credentials })
}

/// Make the request credentialless: a script request omits credentials (so
/// CORS evaluates it as such), and nothing may come from or go to the cache
/// of credentialed responses.
fn no_credentials(req: &mut Request) {
    if req.mode.is_some() {
        req.credentials = CredentialsMode::Omit;
    }
    req.cache = CacheMode::NoStore;
}

/// Apply the policy to a WebSocket handshake: the initiator to use and
/// whether cookies are allowed.
pub fn plan_websocket(url: &Url, protocols: &[String], client: &net::Initiator, scope: &Scope) -> Result<(net::Initiator, bool), Refusal> {
    if !matches!(url.scheme.as_str(), "ws" | "wss") || !url.has_host || url.host.is_empty() || !url_ok(url) {
        return Err(Refusal("scheme not allowed"));
    }
    if protocols.len() > MAX_PROTOCOLS || protocols.iter().any(|p| p.len() > MAX_PROTOCOL) || client.creator().is_some_and(|i| !url_ok(i)) {
        return Err(Refusal("handshake too large"));
    }
    if !scope.restrict {
        return Ok((client.clone(), true));
    }
    if let Some(client) = scope.frame_client() {
        return Ok((client, false));
    }
    Ok(match classify(client, scope) {
        Party::Own => (client.clone(), true),
        Party::Foreign => return Err(Refusal("foreign WebSocket initiator")),
        Party::Unknown => match scope.primary_url() {
            Some(primary) => (net::Initiator::Opaque(Some(primary)), true),
            None => return Err(Refusal("no WebSocket site")),
        },
    })
}

/// May the process read or write `document.cookie` of a document at `url`?
pub fn allow_cookie_url(url: &Url, scope: &Scope) -> bool {
    matches!(url.scheme.as_str(), "http" | "https" | "file") && url_ok(url) && (!scope.restrict || scope.hosts(url))
}

/// May the process set this cookie string?
pub fn cookie_value_ok(value: &str) -> bool {
    value.len() <= MAX_COOKIE
}

/// The site key of a serialized origin (`https://a.test:8443`); None for
/// `"null"` and anything that is not a web origin.
pub fn origin_site(origin: &str) -> Option<String> {
    if origin.len() > MAX_ORIGIN {
        return None;
    }
    let url = Url::parse_absolute(origin).filter(|u| u.has_host || u.scheme == "file")?;
    let key = site_key(&url);
    (!sites::is_opaque(&key)).then_some(key)
}

/// Is this the one text of an origin, as [`Url::origin`] writes it? It is the
/// key of what belongs to the origin. (All local files share one.)
fn is_origin(origin: &str) -> bool {
    origin == sites::FILE || origin.len() <= MAX_ORIGIN && Url::parse_absolute(origin).is_some_and(|url| url.origin() == origin)
}

/// May the process use storage of `origin`?
pub fn allow_storage_origin(origin: &str, scope: &Scope) -> bool {
    if origin.len() > MAX_ORIGIN || origin == "null" {
        return false;
    }
    if !scope.restrict {
        return true;
    }
    is_origin(origin) && origin_site(origin).is_some_and(|key| scope.hosts_key(&key))
}

/// May a window of this process report a document with this origin?
pub fn allow_document_origin(origin: &str, scope: &Scope) -> bool {
    if origin == "null" || !scope.restrict {
        return true;
    }
    is_origin(origin) && origin_site(origin).is_some_and(|key| scope.hosts_key(&key))
}

/// May the process show a blank document of `origin` that a document in the
/// process of `creator` made? One with an origin belongs to its site. An
/// opaque origin names none: it belongs where it was made.
pub fn hosts_blank(origin: &str, creator: Option<&str>, scope: &Scope) -> bool {
    if !scope.restrict {
        return true;
    }
    match origin_site(origin) {
        Some(site) => scope.hosts_key(&site),
        None => origin == "null" && creator.is_some_and(|key| scope.hosts_key(key)),
    }
}

/// May the process read `file:` URLs?
pub fn allow_file(scope: &Scope) -> bool {
    !scope.restrict || scope.hosts_key("file://")
}

#[cfg(test)]
mod tests {
    use super::*;
    use rabbithole_engine::net::{Body, Destination, RequestMode};

    fn u(s: &str) -> Url {
        Url::parse_absolute(s).unwrap()
    }

    fn scope(keys: &[&str]) -> Scope {
        Scope::new(keys.iter().map(|k| k.to_string()).collect(), true)
    }

    fn req(url: &str, dest: Destination, initiator: Option<&str>) -> Request {
        let mut r = Request::get(u(url)).with_dest(dest);
        if let Some(initiator) = initiator { r.set_client(net::Initiator::of(&u(initiator))); }
        r
    }

    #[test]
    fn opaque_frames_have_only_a_navigation_site() {
        let own = "https://a.test";
        let s = Scope::opaque_frame(own.into());
        assert!(s.allows_navigation(&u("https://cdn.a.test/next")));
        assert!(!s.allows_navigation(&u("https://b.test/next")));
        assert!(!s.hosts(&u(own)));
        assert!(!allow_cookie_url(&u(own), &s));
        assert!(!allow_storage_origin(own, &s));
        assert!(!allow_document_origin(own, &s));
        assert!(allow_document_origin("null", &s));
        assert!(!allow_file(&s));
        for (dest, initiator) in [
            (Destination::IFrame, Some("https://parent.test")),
            (Destination::Script, None),
            (Destination::Empty, Some(own)),
            (Destination::Image, Some("http://b.test")),
        ] {
            let mut r = req("https://a.test/page", dest, initiator);
            if dest == Destination::Empty {
                r = r.with_mode(RequestMode::Cors, CredentialsMode::Include);
            }
            let plan = plan_net(r, &s).unwrap();
            assert!(!plan.credentials);
            assert_eq!(plan.request.credentials, CredentialsMode::Omit);
            assert_eq!(plan.request.cache, CacheMode::NoStore);
            assert_eq!(plan.request.client().origin().as_deref(), Some("null"));
            let creator = if dest.is_navigation() { "https://parent.test" } else { own };
            assert_eq!(plan.request.client().creator().unwrap().origin(), creator);
        }
    }

    #[test]
    fn a_blank_document_belongs_to_its_site_or_where_it_was_made() {
        let (a, internal) = (scope(&["https://a.test"]), scope(&[sites::INTERNAL]));
        assert!(hosts_blank("https://www.a.test", None, &a));
        assert!(!hosts_blank("https://b.test", Some("https://a.test"), &a));
        assert!(hosts_blank("null", Some("https://a.test"), &a));
        for creator in [None, Some("https://b.test"), Some(sites::INTERNAL), Some(sites::OPAQUE)] {
            assert!(!hosts_blank("null", creator, &a), "{creator:?}");
        }
        assert!(!hosts_blank("null", Some("https://a.test"), &internal));
        assert!(!hosts_blank("https://a.test", Some("https://a.test"), &internal));
        assert!(!hosts_blank("not an origin", Some("https://a.test"), &a));
        assert!(hosts_blank("null", None, &Scope::new(Vec::new(), false)));
    }

    #[test]
    fn own_initiator_runs_as_requested() {
        let s = scope(&["https://a.test"]);
        let plan = plan_net(req("https://cdn.other.test/x.png", Destination::Image, Some("https://www.a.test/")), &s).unwrap();
        assert!(plan.credentials);
        assert_eq!(plan.request.cache, CacheMode::Default);
        assert_eq!(plan.request.client().creator().unwrap().host, "www.a.test");
        // The referer stands in for a missing initiator.
        let mut r = req("https://a.test/x", Destination::Empty, None);
        r = r.with_referer(u("https://a.test/page"));
        assert!(plan_net(r, &s).unwrap().credentials);
    }

    #[test]
    fn foreign_initiator_loses_credentials_and_cache() {
        let s = scope(&["https://a.test"]);
        let mut r = req("https://a.test/api", Destination::Empty, Some("https://b.test/"));
        r = r.with_mode(RequestMode::Cors, CredentialsMode::Include);
        let plan = plan_net(r, &s).unwrap();
        assert!(!plan.credentials);
        assert_eq!(plan.request.credentials, CredentialsMode::Omit, "CORS then evaluates a credentialless request");
        assert_eq!(plan.request.cache, CacheMode::NoStore);
        assert_eq!(plan.request.client().creator().unwrap().host, "b.test", "the initiator is kept for CORS and Sec-Fetch-Site");
        // The same for a legacy request that names the foreign site as referer.
        let mut r = req("https://a.test/x.png", Destination::Image, None);
        r = r.with_referer(u("https://b.test/"));
        assert!(!plan_net(r, &s).unwrap().credentials);
    }

    #[test]
    fn missing_initiator_becomes_the_primary_site() {
        let s = scope(&["https://a.test", "https://c.test"]);
        let plan = plan_net(req("https://other.test/x.js", Destination::Script, None), &s).unwrap();
        assert!(plan.credentials);
        // Attributed for credentials only: still cross-site, `Origin: null`.
        assert_eq!(*plan.request.client(), net::Initiator::Opaque(Some(u("https://a.test/"))));
        // Navigations to a site of the process keep their absent initiator.
        let plan = plan_net(req("https://c.test/p", Destination::Document, None), &s).unwrap();
        assert!(*plan.request.client() == net::Initiator::default() && plan.credentials);
        // A navigation elsewhere is attributed like any other request.
        let plan = plan_net(req("https://other.test/p", Destination::IFrame, None), &s).unwrap();
        assert_eq!(plan.request.client().creator().unwrap().host, "a.test");
        // Without a web site (internal or file process) nothing carries credentials.
        for key in ["internal:", "file://"] {
            let plan = plan_net(req("https://other.test/x", Destination::Image, None), &scope(&[key])).unwrap();
            assert!(!plan.credentials, "{key}");
            assert!(plan.request.client().creator().is_none());
        }
        assert!(!plan_net(req("https://other.test/x", Destination::Image, None), &scope(&[])).unwrap().credentials);
    }

    #[test]
    fn about_blank_initiators_count_as_unknown() {
        let s = scope(&["https://a.test"]);
        let plan = plan_net(req("https://x.test/i.png", Destination::Image, Some("about:blank")), &s).unwrap();
        assert!(plan.credentials);
        assert_eq!(plan.request.client().creator().unwrap().host, "a.test");
        let plan = plan_net(req("https://x.test/i.png", Destination::Image, Some("data:text/html,x")), &scope(&[])).unwrap();
        assert!(!plan.credentials);
    }

    #[test]
    fn navigations_to_own_sites_ignore_the_initiator() {
        // A cross-site link click: the target's process sends the target's cookies.
        let s = scope(&["https://b.test"]);
        let plan = plan_net(req("https://b.test/landing", Destination::Document, Some("https://a.test/")), &s).unwrap();
        assert!(plan.credentials);
        assert_eq!(plan.request.client().creator().unwrap().host, "a.test");
        // Subresources of that page still need an own initiator.
        assert!(!plan_net(req("https://b.test/x.css", Destination::Style, Some("https://a.test/")), &s).unwrap().credentials);
    }

    #[test]
    fn only_http_and_https_reach_the_network() {
        let s = scope(&["https://a.test"]);
        for url in ["file:///etc/passwd", "about:home", "data:text/plain,x", "rabbithole://settings", "ws://a.test/", "ftp://a.test/", "blob:https://a.test/id"] {
            let r = Request::get(Url::parse_absolute(url).unwrap());
            assert_eq!(plan_net(r, &s).unwrap_err(), Refusal("scheme not allowed"), "{url}");
        }
        // Not even in the unrestricted model, and not for a file process.
        let r = Request::get(u("file:///etc/passwd"));
        assert!(plan_net(r, &Scope::new(vec!["file://".into()], false)).is_err());
    }

    #[test]
    fn sizes_are_bounded() {
        let s = scope(&["https://a.test"]);
        let base = || req("https://a.test/", Destination::Empty, Some("https://a.test/"));
        let mut r = base();
        r.body = Some(Body { content_type: "text/plain".into(), data: vec![0; MAX_BODY + 1] });
        assert_eq!(plan_net(r, &s).unwrap_err(), Refusal("body too large"));
        let mut r = base();
        r.body = Some(Body { content_type: "x".repeat(MAX_CONTENT_TYPE + 1), data: Vec::new() });
        assert!(plan_net(r, &s).is_err());
        let mut r = base();
        for i in 0..=MAX_HEADERS {
            r = r.with_header(&format!("x-{i}"), "v");
        }
        assert_eq!(plan_net(r, &s).unwrap_err(), Refusal("too many headers"));
        assert!(plan_net(base().with_header(&"n".repeat(MAX_HEADER_NAME + 1), "v"), &s).is_err());
        assert!(plan_net(base().with_header("x", &"v".repeat(MAX_HEADER_VALUE + 1)), &s).is_err());
        let mut r = base();
        for i in 0..8 {
            r = r.with_header(&format!("x-{i}"), &"v".repeat(MAX_HEADER_VALUE));
        }
        assert_eq!(plan_net(r, &s).unwrap_err(), Refusal("headers too large"));
        let mut r = base();
        r.url = u(&format!("https://a.test/{}", "p".repeat(MAX_URL)));
        assert_eq!(plan_net(r, &s).unwrap_err(), Refusal("URL too long"));
        let mut r = base();
        r.method = "GET\r\nX: y".into();
        assert_eq!(plan_net(r, &s).unwrap_err(), Refusal("bad method"));
        let mut r = base();
        r.method = String::new();
        assert!(plan_net(r, &s).is_err());
        assert!(plan_net(base(), &s).is_ok());
    }

    #[test]
    fn the_per_tab_model_has_no_site_checks_but_keeps_the_bounds() {
        let s = Scope::new(vec!["https://a.test".into()], false);
        let plan = plan_net(req("https://x.test/", Destination::Image, Some("https://b.test/")), &s).unwrap();
        assert!(plan.credentials);
        let mut r = req("https://x.test/", Destination::Empty, None);
        r.body = Some(Body { content_type: String::new(), data: vec![0; MAX_BODY + 1] });
        assert!(plan_net(r, &s).is_err());
        assert!(allow_cookie_url(&u("https://other.test/"), &s));
        assert!(allow_storage_origin("https://other.test", &s));
        assert!(!allow_storage_origin("null", &s));
        assert!(allow_document_origin("https://other.test", &s));
        assert!(allow_file(&s));
    }

    #[test]
    fn websockets_follow_the_initiator_rule() {
        let s = scope(&["https://a.test"]);
        let ws = u("wss://a.test/socket");
        let (init, cookies) = plan_websocket(&ws, &[], &net::Initiator::of(&u("https://a.test/")), &s).unwrap();
        assert!(cookies && init.creator().unwrap().host == "a.test");
        assert!(plan_websocket(&ws, &[], &net::Initiator::of(&u("https://b.test/")), &s).is_err());
        let (init, cookies) = plan_websocket(&ws, &[], &net::Initiator::default(), &s).unwrap();
        assert!(cookies && init == net::Initiator::Opaque(Some(u("https://a.test/"))));
        assert!(plan_websocket(&ws, &[], &net::Initiator::default(), &scope(&["file://"])).is_err());
        // Schemes and sizes.
        assert!(plan_websocket(&u("https://a.test/"), &[], &net::Initiator::default(), &s).is_err());
        assert!(plan_websocket(&u("file:///x"), &[], &net::Initiator::default(), &s).is_err());
        let many: Vec<String> = (0..=MAX_PROTOCOLS).map(|i| format!("p{i}")).collect();
        assert!(plan_websocket(&ws, &many, &net::Initiator::default(), &s).is_err());
        assert!(plan_websocket(&ws, &["x".repeat(MAX_PROTOCOL + 1)], &net::Initiator::default(), &s).is_err());
    }

    #[test]
    fn cookies_need_a_site_of_the_process() {
        let s = scope(&["https://a.test"]);
        assert!(allow_cookie_url(&u("https://www.a.test/x"), &s));
        assert!(!allow_cookie_url(&u("https://b.test/"), &s));
        assert!(!allow_cookie_url(&u("http://a.test/"), &s), "another scheme is another site");
        assert!(!allow_cookie_url(&u("data:text/html,x"), &s));
        assert!(!allow_cookie_url(&u("about:blank"), &s));
        assert!(allow_cookie_url(&u("file:///tmp/x.html"), &scope(&["file://"])));
        assert!(!allow_cookie_url(&u("file:///tmp/x.html"), &s));
        assert!(!allow_cookie_url(&u("https://a.test/"), &scope(&[])));
        assert!(cookie_value_ok("a=b") && !cookie_value_ok(&"x".repeat(MAX_COOKIE + 1)));
    }

    #[test]
    fn storage_needs_a_site_of_the_process() {
        // `file:` documents share one named area, for processes serving files.
        assert!(allow_storage_origin("file://", &scope(&["file://"])));
        assert!(!allow_storage_origin("file://", &scope(&["https://a.test"])));
        let s = scope(&["https://a.test", "https://c.test"]);
        assert!(allow_storage_origin("https://a.test", &s));
        assert!(allow_storage_origin("https://www.a.test:8443", &s));
        assert!(allow_storage_origin("https://c.test", &s));
        assert!(!allow_storage_origin("https://b.test", &s));
        assert!(!allow_storage_origin("http://a.test", &s));
        assert!(!allow_storage_origin("null", &s));
        assert!(!allow_storage_origin("", &s));
        assert!(!allow_storage_origin("not an origin", &s));
        assert!(!allow_storage_origin(&format!("https://{}.test", "a".repeat(MAX_ORIGIN)), &s));
        assert_eq!(origin_site("https://x.example.test:1/"), Some("https://example.test".into()));
        assert_eq!(origin_site("null"), None);
        assert_eq!(origin_site("data:text/html,x"), None);
    }

    #[test]
    fn document_changes_need_an_opaque_or_own_origin() {
        let s = scope(&["https://a.test"]);
        assert!(allow_document_origin("null", &s));
        assert!(allow_document_origin("https://a.test", &s));
        assert!(allow_document_origin("https://sub.a.test", &s));
        assert!(!allow_document_origin("https://b.test", &s));
        assert!(!allow_document_origin("garbage", &s));
        for other in ["https://a.test/", "https://a.test/x", "https://A.test", "https://a.test:443", "https://u@a.test", " https://a.test", "https://a.test#"] {
            assert!(!allow_document_origin(other, &s), "{other:?}");
            assert!(!allow_storage_origin(other, &s), "{other:?}");
        }
    }

    #[test]
    fn an_origin_has_one_text() {
        for (site, origins) in [
            ("https://a.test", vec!["https://a.test", "https://www.a.test:8443"]), ("http://127.0.0.1", vec!["http://127.0.0.1:3000"]),
            ("http://[::1]", vec!["http://[::1]:3000", "http://[::1]"]), ("https://xn--bcher-kva.test", vec!["https://www.xn--bcher-kva.test"]),
            ("http://localhost", vec!["http://localhost:8000"]), ("file://", vec!["file://"]),
        ] {
            for origin in origins {
                assert!(allow_storage_origin(origin, &scope(&[site])) && allow_document_origin(origin, &scope(&[site])), "{origin}");
            }
        }
        for (site, origin) in [
            ("https://a.test", "https://a.test\n"), ("https://a.test", "https://a\t.test"), ("https://a.test", "HTTPS://a.test"), ("https://a.test", "https:a.test"),
            ("https://a.test", "https://a.test?"), ("https://xn--bcher-kva.test", "https://b\u{fc}cher.test"), ("http://[::1]", "http://[0::1]"),
            ("http://127.0.0.1", "http://127.1"), ("file://", "file:///"), ("file://", "file:///d/a.html"), ("file://", "file://\n"),
        ] {
            assert!(!allow_storage_origin(origin, &scope(&[site])) && !allow_document_origin(origin, &scope(&[site])), "{origin:?}");
        }
    }

    #[test]
    fn files_only_in_a_file_process() {
        assert!(allow_file(&scope(&["file://"])));
        assert!(allow_file(&scope(&["https://a.test", "file://"])));
        assert!(!allow_file(&scope(&["https://a.test"])));
        assert!(!allow_file(&scope(&["internal:"])));
        assert!(!allow_file(&scope(&[])));
    }

    #[test]
    fn site_key_helper_matches_the_process_keys() {
        // The keys of `sites::key_for_url` and the policy agree.
        let s = scope(&[&sites::key_for_url(&u("https://www.example.test/a"))]);
        assert!(s.hosts(&u("https://example.test:444/b")));
        assert!(!s.hosts(&u("about:blank")));
        assert!(!scope(&["opaque:"]).hosts(&u("data:text/html,x")));
    }
}
