//! Resource fetching: the request pipeline (redirects, cookies,
//! referrer policy, Sec-Fetch-*, CORS for scripts) on top of the HTTP
//! cache (`cache`) and the connection layer (`client`: HTTP/2 + HTTP/1.1).

use crate::access::AccessPolicy;
use crate::local_network::{AddressSpace, Check, Peer, DENIED, NOBODY};
use crate::auth::{AuthQuestion, Challenge, Credentials, Sent, Space};
use crate::cache::{self, platform_cache_dir, CacheEntry, CacheMode, HttpCache, Lookup};
use crate::client::{BodyAbort, Client, ClientError, Priority, WireRequest};
use crate::broker::{BrokeredResponse, NetworkBroker};
use crate::cookies::{CookieBroker, CookieContext, CookieJar};
use crate::Initiator;
use crate::cors::{self, CredentialsMode, PreflightCache, RedirectMode, ReferrerPolicy, RequestMode, ResponseType};
use crate::RequestHeaderValue;
use crate::h1::Framing;
use crate::headers::{native_response_headers, native_response_value};
use crate::url::{percent_decode, percent_encode_component, site_of, Url};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Read;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, mpsc};
use crate::wake::{wake_channel, NetworkSignal, WakeSender};
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct Response {
    /// Final URL after redirects.
    pub url: Url,
    /// The answer to a no-CORS request that went through an origin other
    /// than its client's, at any hop: the standard's opaque tainting. The
    /// redirect loop decides it (in the browser, for a renderer).
    pub opaque: bool,
    pub status: u16,
    /// Lower-cased MIME type without parameters, e.g. `text/html`.
    pub content_type: String,
    /// Charset parameter from Content-Type, lower-cased.
    pub charset: Option<String>,
    pub body: Vec<u8>,
    /// All response headers (lower-cased names) of the final response.
    pub headers: Vec<(String, String)>,
    /// The HTTP/1 reason phrase ("" over HTTP/2); `None` when there is
    /// none to report (cached or non-HTTP responses).
    pub status_text: Option<String>,
    /// The address space the answer came from, as the connection told. None
    /// when no server answered, and in a renderer process, which is not told.
    pub from: Option<AddressSpace>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        let name = name.to_ascii_lowercase();
        self.headers.iter().find(|(k, _)| *k == name).map(|(_, v)| v.as_str())
    }

    /// File name suggested by `Content-Disposition`, if any.
    pub fn suggested_filename(&self) -> Option<String> {
        let cd = self.header("content-disposition")?;
        for part in cd.split(';') {
            let part = part.trim();
            if let Some(v) = part.strip_prefix("filename*=") {
                // RFC 5987: charset'lang'value
                let v = v.rsplit('\'').next().unwrap_or(v);
                return Some(crate::url::percent_decode(v));
            }
            if let Some(v) = part.strip_prefix("filename=") {
                return Some(v.trim_matches('"').to_string());
            }
        }
        None
    }
}

/// A response whose body is still being read.
pub struct StreamedResponse {
    pub url: Url,
    pub status: u16,
    pub content_type: String,
    pub charset: Option<String>,
    pub headers: Vec<(String, String)>,
    pub content_length: Option<u64>,
    pub reader: Box<dyn Read + Send>,
    /// See [`Response::status_text`].
    pub status_text: Option<String>,
    /// See [`Response::from`].
    pub from: Option<AddressSpace>,
}

impl StreamedResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        let name = name.to_ascii_lowercase();
        self.headers.iter().find(|(k, _)| *k == name).map(|(_, v)| v.as_str())
    }

    /// Read the whole body (up to `limit` bytes) into a `Response`.
    pub fn into_response(self, limit: usize) -> Result<Response, FetchError> {
        self.into_response_seen(limit, |_| {})
    }

    /// [`StreamedResponse::into_response`]; `seen` is given each piece of the
    /// body as it arrives.
    pub fn into_response_seen(mut self, limit: usize, seen: impl FnMut(&[u8])) -> Result<Response, FetchError> {
        let body = read_limited_seen(&mut self.reader, limit, seen)?;
        Ok(Response { url: self.url, opaque: false, status: self.status, content_type: self.content_type, charset: self.charset, body, headers: self.headers, status_text: self.status_text, from: self.from })
    }

    /// Stream the body to `dest`, reporting progress; returns false from
    /// `progress` to cancel (the partial file is removed).
    pub fn save_to(mut self, dest: &std::path::Path, mut progress: impl FnMut(u64, Option<u64>) -> bool) -> Result<u64, FetchError> {
        use std::io::Write;
        let mut file = std::fs::File::create(dest).map_err(|e| FetchError::Io(e.to_string()))?;
        crate::origin_mark::mark(dest, &self.url);
        let mut buf = vec![0u8; 64 * 1024];
        let mut done: u64 = 0;
        loop {
            let n = self.reader.read(&mut buf).map_err(|e| FetchError::Io(e.to_string()))?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n]).map_err(|e| FetchError::Io(e.to_string()))?;
            done += n as u64;
            if !progress(done, self.content_length) {
                drop(file);
                let _ = std::fs::remove_file(dest);
                return Err(FetchError::Other("cancelled".into()));
            }
        }
        Ok(done)
    }

    /// File name suggested by `Content-Disposition` or the URL path.
    pub fn suggested_filename(&self) -> String {
        if let Some(cd) = self.header("content-disposition") {
            for part in cd.split(';') {
                let part = part.trim();
                if let Some(v) = part.strip_prefix("filename*=") {
                    let v = v.rsplit('\'').next().unwrap_or(v);
                    let name = crate::url::percent_decode(v);
                    if !name.trim().is_empty() {
                        return sanitize_filename(&name);
                    }
                }
                if let Some(v) = part.strip_prefix("filename=") {
                    let name = v.trim_matches('"');
                    if !name.trim().is_empty() {
                        return sanitize_filename(name);
                    }
                }
            }
        }
        let last = self.url.path.rsplit('/').next().unwrap_or("");
        let name = crate::url::percent_decode(last);
        if name.trim().is_empty() {
            let ext = match self.content_type.as_str() {
                "application/pdf" => ".pdf",
                "application/zip" => ".zip",
                "image/png" => ".png",
                "image/jpeg" => ".jpg",
                _ => "",
            };
            format!("download{ext}")
        } else {
            sanitize_filename(&name)
        }
    }
}

/// Strip path separators and control characters from a file name.
pub fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| if c == '/' || c == '\\' || c == ':' || c == '*' || c == '?' || c == '"' || c == '<' || c == '>' || c == '|' || c.is_control() { '_' } else { c })
        .collect();
    let trimmed = cleaned.trim().trim_start_matches('.').to_string();
    if trimmed.is_empty() { "download".into() } else { trimmed }
}

/// HTTP request body for POST/PUT.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Body {
    pub content_type: String,
    pub data: Vec<u8>,
}

/// An entry in the ordered list encoded by multipart/form-data.
pub enum MultipartValue<'a> {
    Text(&'a str),
    File { filename: &'a str, mime: &'a str, bytes: &'a [u8] },
}

/// Normalize line breaks for HTML form submission.
pub fn form_line_endings(value: &str) -> String {
    if !value.contains(['\r', '\n']) {
        return value.to_owned();
    }
    value.replace("\r\n", "\n").replace('\r', "\n").replace('\n', "\r\n")
}

fn escape_form_parameter(value: &str) -> String {
    value.replace('\r', "%0D").replace('\n', "%0A").replace('"', "%22")
}

impl Body {
    /// `application/x-www-form-urlencoded` body from (name, value) pairs.
    pub fn form(fields: &[(String, String)]) -> Body {
        let data = fields
            .iter()
            .map(|(k, v)| format!("{}={}", form_encode(k), form_encode(v)))
            .collect::<Vec<_>>()
            .join("&");
        Body { content_type: "application/x-www-form-urlencoded".into(), data: data.into_bytes() }
    }

    /// `multipart/form-data` body; `files` are (field name, file name, mime, bytes).
    pub fn multipart(fields: &[(String, String)], files: &[(String, String, String, Vec<u8>)]) -> Body {
        let text = fields.iter().map(|(key, value)| (key.as_str(), MultipartValue::Text(value)));
        let files = files.iter().map(|(key, filename, mime, bytes)| (key.as_str(), MultipartValue::File { filename, mime, bytes }));
        Self::multipart_entries(text.chain(files))
    }

    pub fn multipart_entries<'a>(entries: impl IntoIterator<Item = (&'a str, MultipartValue<'a>)>) -> Body {
        let boundary = format!("----RabbitHoleBoundary{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
        let mut data = Vec::new();
        for (name, value) in entries {
            let name = escape_form_parameter(&form_line_endings(name));
            data.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"").as_bytes());
            match value {
                MultipartValue::Text(text) => {
                    data.extend_from_slice(b"\r\n\r\n");
                    data.extend_from_slice(form_line_endings(text).as_bytes());
                }
                MultipartValue::File { filename, mime, bytes } => {
                    let filename = escape_form_parameter(filename);
                    let mime = if mime.is_empty() || !mime.bytes().all(|c| (0x20..=0x7e).contains(&c)) { "application/octet-stream" } else { mime };
                    data.extend_from_slice(format!("; filename=\"{filename}\"\r\nContent-Type: {mime}\r\n\r\n").as_bytes());
                    data.extend_from_slice(bytes);
                }
            }
            data.extend_from_slice(b"\r\n");
        }
        data.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        Body { content_type: format!("multipart/form-data; boundary={boundary}"), data }
    }

    pub fn text(content_type: &str, text: &str) -> Body {
        Body { content_type: content_type.into(), data: text.as_bytes().to_vec() }
    }
}

/// `application/x-www-form-urlencoded` encoding of one component
/// (spaces become `+`).
pub fn form_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

/// What a request is for (Fetch `destination`): selects the browser-like
/// `Accept` and `Sec-Fetch-*` headers and the default priority.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Destination {
    /// Top-level navigation (typed URL, link, form).
    Document,
    Frame,
    IFrame,
    Image,
    Style,
    Script,
    Worker,
    SharedWorker,
    /// Worklet module scripts (`Worklet.addModule()`).
    AudioWorklet,
    PaintWorklet,
    Font,
    Audio,
    Video,
    /// `fetch()` / `XMLHttpRequest`.
    Empty,
}

impl Destination {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Document => "document",
            Self::Frame => "frame",
            Self::IFrame => "iframe",
            Self::Image => "image",
            Self::Style => "style",
            Self::Script => "script",
            Self::Worker => "worker",
            Self::SharedWorker => "sharedworker",
            Self::AudioWorklet => "audioworklet",
            Self::PaintWorklet => "paintworklet",
            Self::Font => "font",
            Self::Audio => "audio",
            Self::Video => "video",
            Self::Empty => "",
        }
    }

    pub fn is_navigation(self) -> bool {
        matches!(self, Self::Document | Self::Frame | Self::IFrame)
    }

    /// Default network priority, as in Chrome: document > CSS > (sync)
    /// scripts > fonts > fetch/XHR > images.
    pub fn priority(self) -> Priority {
        match self {
            Destination::Document | Destination::Frame | Destination::IFrame => Priority::Highest,
            Destination::Style => Priority::Highest,
            Destination::Script | Destination::Worker | Destination::SharedWorker | Destination::AudioWorklet | Destination::PaintWorklet => Priority::High,
            Destination::Font => Priority::High,
            Destination::Empty => Priority::Medium,
            Destination::Image | Destination::Audio | Destination::Video => Priority::Low,
        }
    }

    /// Sort key for scheduling within one priority class.
    fn rank(self) -> u8 {
        match self {
            Destination::Document | Destination::Frame | Destination::IFrame => 0,
            Destination::Style => 1,
            Destination::Script | Destination::Worker | Destination::SharedWorker | Destination::AudioWorklet | Destination::PaintWorklet => 2,
            Destination::Font => 3,
            Destination::Empty => 4,
            Destination::Image | Destination::Audio | Destination::Video => 5,
        }
    }
}

/// Monotonic redirect metadata, without retaining historical source URLs.
#[derive(Debug, Clone)]
pub struct NavigationRedirectContext {
    site: &'static str,
    same_site_chain: bool,
}

impl NavigationRedirectContext {
    /// The worst `Sec-Fetch-Site` value seen along the chain (`none`,
    /// `same-origin`, `same-site` or `cross-site`). For serialization.
    pub fn site(&self) -> &'static str { self.site }

    /// Whether every hop so far stayed same-site. For serialization.
    pub fn same_site_chain(&self) -> bool { self.same_site_chain }

    /// Rebuild a context received from another process. `site` is mapped
    /// onto the known values; anything else becomes `cross-site`, the most
    /// restrictive one.
    pub fn from_parts(site: &str, same_site_chain: bool) -> NavigationRedirectContext {
        let site = match site {
            "none" => "none",
            "same-origin" => "same-origin",
            "same-site" => "same-site",
            _ => "cross-site",
        };
        NavigationRedirectContext { site, same_site_chain }
    }
}

/// A check of each redirect target before it is fetched (Fetch "main
/// fetch" runs Content Security Policy's "should request be blocked" for
/// every redirect): `true` blocks the request with a network error.
#[derive(Clone)]
pub struct RedirectCheck(pub std::sync::Arc<dyn Fn(&Url) -> bool + Send + Sync>);

impl std::fmt::Debug for RedirectCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RedirectCheck")
    }
}

/// Added by the redirect loop to the response of a navigation: the `Referer`
/// its last request carried ("" for none). No server can send the name.
pub const SENT_REFERRER: &str = ":referrer";

/// The next hop of a redirect the browser may take over instead of following.
pub struct RedirectNext {
    /// The redirect status (301, 302, 303, 307 or 308).
    pub status: u16,
    /// The request the redirect asks for: method and body as the redirect
    /// rules give them (303, and 301/302 after POST, become a body-less GET;
    /// 307 and 308 keep method and body), the hop's referrer and referrer
    /// policy, and the navigation redirect state (Sec-Fetch-Site, SameSite
    /// chain). The URL keeps the fragment of the Location (or of the
    /// original request).
    pub request: Request,
}

/// Offered every redirect target of a followed redirect, after the redirect
/// check passed. Returning `true` stops the fetch before the next hop with
/// an error ("redirect handed off"): the caller takes the request over
/// (the browser moving a navigation to another process). Only set by the
/// browser for top-level navigations; it never crosses a process.
#[derive(Clone)]
pub struct RedirectHandoff(pub std::sync::Arc<dyn Fn(&RedirectNext) -> bool + Send + Sync>);

impl std::fmt::Debug for RedirectHandoff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RedirectHandoff")
    }
}

/// The error text of a fetch stopped by a [`RedirectHandoff`].
pub const REDIRECT_HANDED_OFF: &str = "redirect handed off";

/// A request: method, URL, optional body, extra headers and referer.
#[derive(Debug, Clone)]
pub struct Request {
    pub method: String,
    pub url: Url,
    pub body: Option<Body>,
    pub headers: Vec<(String, RequestHeaderValue)>,
    /// Referrer source, filtered by `referrer_policy` for the wire. Legacy
    /// callers also derive the initiator from this when `initiator` is absent.
    /// Before service-worker dispatch this contains only the allowed referrer.
    pub referer: Option<Url>,
    /// Who the request is made for; `None` while nothing has said (see
    /// [`Request::client`]).
    client: Option<Initiator>,
    /// Whether the client was named, not derived from a referrer.
    client_named: bool,
    /// Prior manual navigation hops; None preserves legacy fetch behavior.
    pub navigation_redirect: Option<NavigationRedirectContext>,
    /// The first public response redirecting a user-issued navigation.
    /// Browser-only, like HTTP login data. Never take it from a renderer.
    network_redirect: Option<Url>,
    /// Direct browser navigation only. No renderer or IPC input can
    /// install this callback, or supply an address for it.
    pub document_response: Option<fn(&crate::local_network::LocalNetwork, &Url, Option<crate::local_network::Peer>, &[(String, String)], &str)>,
    /// This loads the document of a tab, as the browser knows: it is set where
    /// the load is run, never read from a renderer or kept for a worker.
    pub main_navigation: bool,
    /// Follow redirects (default true). `false` returns 3xx responses as
    /// they are (same as `redirect = Manual`).
    pub follow_redirects: bool,
    pub dest: Destination,
    /// Canonical fallback for a classic script element. Local metadata
    /// only: never sent to an HTTP server or stored in a response.
    pub script_encoding: Option<&'static str>,
    /// Fetch-standard mode. `None` = a browser-internal load (no CORS
    /// enforcement, full response); `Some(..)` = script semantics (see
    /// `Fetcher::fetch_api`).
    pub mode: Option<RequestMode>,
    pub credentials: CredentialsMode,
    pub redirect: RedirectMode,
    pub referrer_policy: ReferrerPolicy,
    pub cache: CacheMode,
    /// Override the destination's default priority.
    pub priority: Option<Priority>,
    /// RequestInit targetAddressSpace. A constraint, never permission.
    pub target_address_space: Option<AddressSpace>,
    /// Checked for every redirect target (`None`: nothing to check).
    pub redirect_check: Option<RedirectCheck>,
    /// The rules for the redirects of a submitted form.
    pub form_action: Option<crate::csp::FormAction>,
    /// Offered every redirect target (`None`: the fetch follows them all).
    pub redirect_handoff: Option<RedirectHandoff>,
    /// Abandons the request while it waits for its response head.
    pub cancel: Option<crate::client::CancelToken>,
    /// Fetch keepalive. The document may go away before the response comes.
    pub keepalive: bool,
    /// Fetch Metadata names for a request whose destination `dest` cannot
    /// say (`track`, `embed`, `object`, `json`, `text`, `report`,
    /// `serviceworker`, ...): the `Sec-Fetch-Dest` value, and a
    /// `Sec-Fetch-Mode` value replacing the default for `dest`.
    pub metadata_dest: Option<&'static str>,
    pub metadata_mode: Option<&'static str>,
    /// A navigation started by a user gesture (`Sec-Fetch-User: ?1`). The
    /// default is a navigation the browser itself started; a document's
    /// own navigations carry whether it had transient user activation. For
    /// other requests false means: never ask the user for a password.
    pub user_activation: bool,
    /// A `navigator.sendBeacon()` request: Resource Timing reports it with
    /// the initiator type `beacon`.
    pub beacon: bool,
    /// Whether this request blocked rendering when it started (Resource Timing).
    pub render_blocking: bool,
    /// The user name and password of the address of a navigation, and the
    /// origin they are for. The browser's own: never sent to a renderer, and
    /// gone with the navigation.
    login: Option<(String, crate::Credentials)>,
}

impl Request {
    /// Take the user name and password out of the address.
    pub fn take_login(&mut self) {
        if let Some(login) = Credentials::of_url(&self.url) {
            self.login = Some((self.url.origin(), login));
        }
        self.url.username.clear();
        self.url.password.clear();
    }

    pub fn new(method: &str, url: Url) -> Request {
        Request {
            method: method.to_string(),
            url,
            body: None,
            headers: Vec::new(),
            referer: None,
            client: None,
            client_named: false,
            navigation_redirect: None,
            network_redirect: None,
            document_response: None,
            main_navigation: false,
            follow_redirects: true,
            dest: Destination::Document,
            script_encoding: None,
            mode: None,
            credentials: CredentialsMode::Include,
            redirect: RedirectMode::Follow,
            referrer_policy: ReferrerPolicy::default(),
            cache: CacheMode::Default,
            priority: None,
            target_address_space: None,
            redirect_check: None,
            form_action: None,
            redirect_handoff: None,
            cancel: None,
            keepalive: false,
            metadata_dest: None,
            metadata_mode: None,
            user_activation: true,
            beacon: false,
            render_blocking: false,
            login: None,
        }
    }
    /// Fetch Metadata names for destinations without a [`Destination`].
    pub fn with_metadata(mut self, dest: &'static str, mode: Option<&'static str>) -> Request {
        self.metadata_dest = Some(dest);
        self.metadata_mode = mode;
        self
    }
    /// Whether this navigation follows a user gesture (`Sec-Fetch-User`).
    pub fn with_user_activation(mut self, active: bool) -> Request {
        self.user_activation = active;
        self
    }
    /// Continue a manually followed GET navigation with the same privacy,
    /// Fetch Metadata and SameSite state as a normal network redirect chain.
    pub fn follow_navigation_redirect(&mut self, target: &Url) {
        let client = self.client();
        let site = self.navigation_redirect.as_ref().map(|c| c.site).unwrap_or_else(|| fetch_site(client, &self.url));
        let context = CookieContext::new(client, &self.url, true, "GET");
        let same_site_chain = self.navigation_redirect.as_ref().is_none_or(|c| c.same_site_chain) && context.same_site_chain && context.is_same_site(target);
        self.navigation_redirect = Some(NavigationRedirectContext { site: worse_site(site, fetch_site(client, target)), same_site_chain });
        if self.network_redirect.is_none() {
            self.network_redirect = Some(self.url.clone());
        }
        self.url = target.clone();
        self.login = None;
    }

    /// As above, for a redirect the browser knows the origin of: one from a
    /// local address takes nothing from what the user asked for, as in a chain
    /// the network layer follows itself.
    pub fn follow_known_redirect(&mut self, target: &Url, from: AddressSpace) {
        let before = self.network_redirect.clone();
        self.follow_navigation_redirect(target);
        if from != AddressSpace::Public { self.network_redirect = before; }
    }

    /// `from` redirects this navigation to `target`, an address for another
    /// program. That site is the one that asks now, and nothing of the request
    /// goes on: what is loaded for it later is a stranger's.
    pub fn leave_browser(&mut self, from: &Url, target: &Url) {
        let mut next = Request::get(target.clone()).with_dest(self.dest).with_user_activation(self.user_activation);
        next.set_client(Initiator::Opaque(Url::parse_absolute(&from.origin())));
        next.referrer_policy = ReferrerPolicy::NoReferrer;
        next.navigation_redirect = Some(NavigationRedirectContext { site: "cross-site", same_site_chain: false });
        *self = next;
    }

    /// Who the request is made for: opaque while nothing has said.
    pub fn client(&self) -> &Initiator {
        static UNSET: Initiator = Initiator::Opaque(None);
        self.client.as_ref().unwrap_or(&UNSET)
    }
    pub fn from_client(mut self, client: Initiator) -> Request {
        self.set_client(client);
        self
    }

    /// Say who the request is for. A referrer set later does not change it.
    pub fn set_client(&mut self, client: Initiator) {
        self.client = Some(client);
        self.client_named = true;
    }

    /// Whether [`Request::set_client`] named the client: a referrer only
    /// suggests one.
    pub fn has_named_client(&self) -> bool {
        self.client_named
    }
    pub fn get(url: Url) -> Request {
        Request::new("GET", url)
    }
    pub fn post(url: Url, body: Body) -> Request {
        let mut r = Request::new("POST", url);
        r.body = Some(body);
        r
    }
    pub fn with_dest(mut self, d: Destination) -> Request {
        self.dest = d;
        if d != Destination::Script {
            self.script_encoding = None;
        }
        self
    }
    pub fn with_render_blocking(mut self, blocking: bool) -> Request {
        self.render_blocking = blocking;
        self
    }
    pub fn with_script_encoding(mut self, label: Option<&str>) -> Request {
        self.script_encoding = if self.dest == Destination::Script { label.and_then(crate::script_encoding) } else { None };
        self
    }
    /// Set the referrer source. It also names the initiator while nothing else
    /// has: a document's own origin, set explicitly, always wins.
    pub fn with_referer(mut self, r: Url) -> Request {
        if self.client.is_none() {
            self.client = Some(Initiator::of(&r));
        }
        self.referer = Some(r);
        self.navigation_redirect = None;
        self.network_redirect = None;
        self
    }
    pub fn with_header(mut self, k: &str, v: &str) -> Request {
        self.headers.push((k.into(), v.into()));
        self
    }
    pub fn with_header_bytes(mut self, name: &str, value: Vec<u8>) -> Request {
        self.headers.push((name.into(), RequestHeaderValue::from_bytes(value)));
        self
    }

    /// Make this element's request (an image, a video) a CORS request of its
    /// client (see [`Request::set_client`]): every response, redirects
    /// included, has to allow that client's origin. `credentials`: the
    /// element's `crossorigin` is `use-credentials`. No effect on a non-HTTP
    /// URL.
    pub fn cors_from(&mut self, credentials: bool) {
        if !self.url.is_http() {
            return;
        }
        self.mode = Some(RequestMode::Cors);
        self.credentials = if credentials { CredentialsMode::Include } else { CredentialsMode::SameOrigin };
    }

    /// Script (Fetch API) semantics with this mode and credentials.
    pub fn with_mode(mut self, mode: RequestMode, credentials: CredentialsMode) -> Request {
        self.mode = Some(mode);
        self.credentials = credentials;
        self
    }
    pub fn with_redirect(mut self, r: RedirectMode) -> Request {
        self.redirect = r;
        self
    }
    /// Fail at the first redirect. Unlike [`RedirectMode::Error`], which a
    /// script's no-CORS request to another origin may not combine, this also
    /// serves the browser's own reports.
    pub fn refusing_redirects(mut self) -> Request {
        self.redirect = RedirectMode::Follow;
        self.redirect_check = Some(RedirectCheck(std::sync::Arc::new(|_| true)));
        self
    }
    pub fn with_redirect_check(mut self, check: Option<RedirectCheck>) -> Request {
        self.redirect_check = check;
        self
    }
    pub fn with_referrer_policy(mut self, p: ReferrerPolicy) -> Request {
        self.referrer_policy = p;
        self
    }
    pub fn with_cache_mode(mut self, c: CacheMode) -> Request {
        self.cache = c;
        self
    }
    pub fn with_priority(mut self, p: Priority) -> Request {
        self.priority = Some(p);
        self
    }
    /// Effective priority.
    pub fn effective_priority(&self) -> Priority {
        self.priority.unwrap_or_else(|| self.dest.priority())
    }
}

#[derive(Debug, Clone)]
pub enum FetchError {
    /// Blocked by the built-in ad/tracker blocker.
    Blocked(String),
    UnsupportedScheme(String),
    Io(String),
    Http(u16),
    Timeout,
    TooLarge,
    /// Blocked by the CORS / same-origin rules (a network error to
    /// scripts).
    Cors(String),
    /// The site's robots.txt disallows the URL for our bot user agent.
    Robots(String),
    Other(String),
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FetchError::Blocked(h) => write!(f, "blocked ad/tracker host: {h}"),
            FetchError::UnsupportedScheme(s) => write!(f, "unsupported URL scheme: {s}"),
            FetchError::Io(e) => write!(f, "I/O error: {e}"),
            FetchError::Http(code) => write!(f, "HTTP error {code}"),
            FetchError::Timeout => write!(f, "request timed out"),
            FetchError::TooLarge => write!(f, "response body too large"),
            FetchError::Cors(e) => write!(f, "CORS error: {e}"),
            FetchError::Robots(u) => write!(f, "blocked by robots.txt: {u} is disallowed for RabbitHoleBot (pass browser headers / disable robots to override)"),
            FetchError::Other(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for FetchError {}

impl From<ClientError> for FetchError {
    fn from(e: ClientError) -> Self {
        match e {
            ClientError::Timeout => FetchError::Timeout,
            ClientError::Io(m) => FetchError::Io(m),
            ClientError::Blocked(m) => FetchError::Other(m),
            ClientError::ProxyAuth(_) => FetchError::Io(crate::transport::PROXY_ASKS.into()),
        }
    }
}

/// A response to a Fetch-API request, with its type and redirect info.
#[derive(Debug, Clone)]
pub struct ApiResponse {
    /// Filtered per `kind`: opaque responses have status 0, no headers
    /// and no body; cors responses only expose safelisted/exposed
    /// headers.
    pub response: Response,
    pub kind: ResponseType,
    /// More than one URL was involved.
    pub redirected: bool,
    pub url_list: Vec<Url>,
}

const FETCH_BODY_CHUNK_BYTES: usize = 32 * 1024;
type BodyChunk = Result<Vec<u8>, FetchError>;
enum BodyReply {
    Direct(WakeSender<BodyChunk>),
    Tee(TeeReply),
}

impl BodyReply {
    fn send(self, data: BodyChunk) -> Result<(), ()> {
        match self {
            Self::Direct(sender) => sender.send(data).map_err(|_| ()),
            Self::Tee(mut reply) => {
                reply.0.take().unwrap().lock().unwrap().deliver(data);
                Ok(())
            }
        }
    }
}

// One outstanding producer read, possibly needed by several consumers.
// A disconnected producer must reject every pending read on every branch.
struct TeeReply(Option<Arc<Mutex<TeeState>>>);

impl Drop for TeeReply {
    fn drop(&mut self) {
        if let Some(state) = self.0.take() {
            state.lock().unwrap().deliver(Err(FetchError::Io("body stream disconnected".into())));
        }
    }
}

#[derive(Default)]
struct TeeBranch {
    available: VecDeque<Arc<Vec<u8>>>,
    waiting: VecDeque<WakeSender<BodyChunk>>,
}

#[derive(Default)]
struct TeeState {
    branches: Vec<Option<TeeBranch>>,
    pending: usize,
    end: Option<Result<(), FetchError>>,
}

impl TeeState {
    fn deliver(&mut self, data: BodyChunk) {
        self.pending -= 1;
        if self.end.is_some() { return; }
        let branches = self.branches.iter_mut().flatten();
        match data {
            Ok(bytes) if !bytes.is_empty() => {
                let bytes = Arc::new(bytes);
                let mut last = None;
                for branch in branches {
                    if let Some(reader) = branch.waiting.pop_front() {
                        if let Some(prev) = last.replace(reader) {
                            let _ = prev.send(Ok((*bytes).clone()));
                        }
                    } else {
                        branch.available.push_back(bytes.clone());
                    }
                }
                if let Some(reader) = last {
                    let _ = reader.send(Ok(Arc::unwrap_or_clone(bytes)));
                }
            }
            end => {
                for branch in branches {
                    for reader in branch.waiting.drain(..) {
                        let _ = reader.send(end.clone());
                    }
                }
                self.end = Some(end.map(|_| ()));
            }
        }
    }
}

/// A network tee can cross a service worker boundary. Either side can
/// drive the producer, including a synchronous reader on the page thread.
/// Replies never own the producer and no worker thread waits on a branch.
struct TeeReader {
    source: Option<Arc<ApiBodyStream>>,
    state: Arc<Mutex<TeeState>>,
    slot: usize,
}

impl TeeReader {
    fn new(source: ApiBodyStream) -> Self {
        let state = TeeState { branches: vec![Some(TeeBranch::default())], ..TeeState::default() };
        Self { source: Some(Arc::new(source)), state: Arc::new(Mutex::new(state)), slot: 0 }
    }

    fn fork(&self) -> Self {
        let mut state = self.state.lock().unwrap();
        let available = state.branches[self.slot].as_ref().unwrap().available.clone();
        let slot = state.branches.iter().position(Option::is_none).unwrap_or_else(|| {
            state.branches.push(None);
            state.branches.len() - 1
        });
        state.branches[slot] = Some(TeeBranch { available, waiting: VecDeque::new() });
        Self { source: self.source.clone(), state: self.state.clone(), slot }
    }

    fn read(&self, reply: WakeSender<BodyChunk>) {
        let mut state = self.state.lock().unwrap();
        let TeeState { branches, end, pending } = &mut *state;
        let branch = branches[self.slot].as_mut().unwrap();
        if let Some(bytes) = branch.available.pop_front() {
            let _ = reply.send(Ok(Arc::unwrap_or_clone(bytes)));
        } else if let Some(end) = end {
            let _ = reply.send(end.clone().map(|_| Vec::new()));
        } else {
            branch.waiting.push_back(reply);
            if branch.waiting.len() > *pending {
                *pending += 1;
                // Buffered HTTP reads can complete synchronously.
                drop(state);
                self.source.as_ref().unwrap().request(BodyReply::Tee(TeeReply(Some(self.state.clone()))));
            }
        }
    }
}

impl Drop for TeeReader {
    fn drop(&mut self) {
        let finished = {
            let mut state = self.state.lock().unwrap();
            state.branches[self.slot] = None;
            state.end.is_some()
        };
        // The producer may be holding its own lock while delivering a
        // reply. Release the branch lock before closing the input.
        if let Some(source) = self.source.take().and_then(Arc::into_inner) {
            if !finished { source.cancel(); }
        }
    }
}

/// A bounded HTTP/1 buffer lets short responses release their connections
/// even if script only uses the headers. Pending reads bypass the buffer.
#[derive(Default)]
struct BufferedBody {
    available: Vec<u8>,
    waiting: VecDeque<BodyReply>,
    end: Option<Result<(), FetchError>>,
    reader_closed: bool,
}

impl BufferedBody {
    fn enqueue(&mut self, data: &[u8]) {
        if let Some(reply) = self.waiting.pop_front() {
            let _ = reply.send(Ok(data.to_vec()));
        } else {
            self.available.extend_from_slice(data);
        }
    }

    fn read(&mut self, reply: BodyReply) {
        if !self.available.is_empty() {
            let _ = reply.send(Ok(std::mem::take(&mut self.available)));
        } else if let Some(end) = &self.end {
            let _ = reply.send(end.clone().map(|()| Vec::new()));
        } else {
            self.waiting.push_back(reply);
        }
    }

    fn finish(&mut self, end: Result<(), FetchError>) {
        for reply in self.waiting.drain(..) {
            let _ = reply.send(end.clone().map(|()| Vec::new()));
        }
        self.end = Some(end);
    }
}

#[derive(Default)]
struct BufferedBodyState {
    body: Mutex<BufferedBody>,
    space_ready: Condvar,
}

struct BufferedBodyReader {
    state: Arc<BufferedBodyState>,
    abort: Option<BodyAbort>,
}

impl BufferedBodyReader {
    fn read(&self, reply: BodyReply) {
        self.state.body.lock().unwrap().read(reply);
        self.state.space_ready.notify_one();
    }
}

impl Drop for BufferedBodyReader {
    fn drop(&mut self) {
        let reader_idle = {
            let mut body = self.state.body.lock().unwrap();
            body.reader_closed = true;
            body.end.is_none() && body.waiting.is_empty()
        };
        self.state.space_ready.notify_one();
        if reader_idle {
            // A speculative read may be blocked on a slow server.
            abort_body(self.abort.take());
        }
    }
}

fn pump_buffered_body(
    mut body: Box<dyn Read + Send>,
    state: Arc<BufferedBodyState>,
    capacity: usize,
    mut remaining: usize,
) {
    let mut chunk = vec![0; capacity];
    let end = loop {
        let want = {
            let buffer = state.body.lock().unwrap();
            let buffer = state.space_ready.wait_while(buffer, |buffer| {
                buffer.available.len() == capacity && remaining != 0 && !buffer.reader_closed
            }).unwrap();
            if buffer.reader_closed && buffer.waiting.is_empty() {
                return;
            }
            if remaining == 0 {
                // Check EOF without putting a byte past the body limit in the queue.
                1
            } else {
                (capacity - buffer.available.len()).min(remaining.saturating_add(1))
            }
        };
        match body.read(&mut chunk[..want]) {
            Ok(0) => break Ok(()),
            Ok(n) if n <= remaining => {
                remaining -= n;
                state.body.lock().unwrap().enqueue(&chunk[..n]);
            }
            Ok(_) => break Err(FetchError::TooLarge),
            Err(error) => break Err(FetchError::Io(error.to_string())),
        }
    };
    drop(body);
    state.body.lock().unwrap().finish(end);
}

fn abort_body(abort: Option<BodyAbort>) {
    if let Some(abort) = abort {
        std::thread::spawn(move || abort.cancel());
    }
}

enum ApiBodySource {
    Demand { commands: mpsc::Sender<BodyReply>, abort: Option<BodyAbort> },
    Buffered(BufferedBodyReader),
    Tee(TeeReader),
}

/// Handle to the response body. Eligible HTTP/1 bodies can read ahead up to
/// one chunk. Other bodies read on demand.
pub struct ApiBodyStream {
    source: ApiBodySource,
    /// Told of each answer to [`ApiBodyStream::read`].
    signal: Option<NetworkSignal>,
}

impl ApiBodyStream {
    pub fn read(&self) -> mpsc::Receiver<BodyChunk> {
        let (reply, result) = wake_channel(self.signal.as_ref());
        match &self.source {
            ApiBodySource::Tee(reader) => reader.read(reply),
            _ => self.request(BodyReply::Direct(reply)),
        }
        result
    }

    fn request(&self, reply: BodyReply) {
        match &self.source {
            ApiBodySource::Demand { commands, .. } => { let _ = commands.send(reply); }
            ApiBodySource::Buffered(reader) => reader.read(reply),
            ApiBodySource::Tee(_) => unreachable!("a tee always reads from the original source"),
        }
    }

    /// Split the unread body of a Fetch response. Repeated clones share
    /// the same producer and any queued bytes, even after it reaches EOF.
    pub fn tee(self) -> (Self, Self) {
        let signal = self.signal.clone();
        let first = match self.source {
            ApiBodySource::Tee(reader) => reader,
            _ => TeeReader::new(self),
        };
        let second = first.fork();
        (Self { source: ApiBodySource::Tee(first), signal: signal.clone() }, Self { source: ApiBodySource::Tee(second), signal })
    }

    /// Whether another branch may hold bytes this one has already read.
    pub fn is_split(&self) -> bool {
        matches!(self.source, ApiBodySource::Tee(_))
    }

    pub fn cancel(self) {
        match self.source {
            ApiBodySource::Demand { commands, abort } => {
                drop(commands);
                abort_body(abort);
            }
            ApiBodySource::Buffered(mut reader) => abort_body(reader.abort.take()),
            ApiBodySource::Tee(reader) => drop(reader),
        }
    }
}

/// Fetch metadata and a body that may still be arriving.
pub struct ApiStreamResponse {
    pub head: ApiResponse,
    pub body: Option<ApiBodyStream>,
    /// Cancellation and completion for a filtered response. Reads signal
    /// completion with EOF and carry no response bytes.
    pub opaque_transport: Option<ApiBodyStream>,
}

/// Shared network state: connection pools, HTTP cache, CORS preflight
/// cache. One per browser profile; `Fetcher`s clone the `Arc`.
pub struct NetContext {
    pub client: Arc<Client>,
    pub cache: Option<Arc<HttpCache>>,
    pub preflight: PreflightCache,
    orb_media: crate::orb::MediaRanges<()>,
    /// Parsed robots.txt per origin (bot profile).
    pub robots: crate::robots::RobotsCache,
    revalidating: Mutex<HashSet<String>>,
    access: Option<Arc<AccessPolicy>>,
}

impl std::fmt::Debug for NetContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "NetContext({:?})", self.cache)
    }
}

impl NetContext {
    /// A fresh context with the given cache and its own transport state.
    pub fn new(cache: Option<Arc<HttpCache>>) -> NetContext {
        let mut client = Client::new(6);
        client.transport = Arc::default();
        Self::with_client(cache, client)
    }

    fn with_client(cache: Option<Arc<HttpCache>>, client: Client) -> NetContext {
        NetContext { client: Arc::new(client), cache, preflight: PreflightCache::default(), orb_media: Default::default(), robots: Default::default(), revalidating: Mutex::new(HashSet::new()), access: None }
    }

    /// The process-wide default context: memory cache (64 MB) backed by
    /// the platform cache directory (256 MB), unless `RH_DISK_CACHE=0`
    /// (memory only) or `RH_HTTP_CACHE=0` (no cache).
    pub fn shared() -> Arc<NetContext> {
        static CTX: OnceLock<Arc<NetContext>> = OnceLock::new();
        CTX.get_or_init(|| Arc::new(NetContext::with_client(default_cache(false), Client::new(6)))).clone()
    }

    /// A context limited by `policy`: its own connections, preflight and
    /// robots caches. Unless the policy allows local addresses, the HTTP
    /// cache is separate too (in a sibling directory), because the shared
    /// one may hold responses obtained from private hosts.
    pub fn restricted(policy: impl Into<Arc<AccessPolicy>>) -> Arc<NetContext> {
        static PUBLIC: OnceLock<Option<Arc<HttpCache>>> = OnceLock::new();
        let policy = policy.into();
        let cache = if policy.allows_local() {
            NetContext::shared().cache.clone()
        } else {
            PUBLIC.get_or_init(|| default_cache(true)).clone()
        };
        let mut ctx = NetContext::with_client(cache, Client::restricted(6, policy.clone()));
        ctx.access = Some(policy);
        Arc::new(ctx)
    }

    /// Clear credentials only for the profile being edited.
    pub fn forget_proxy_logins(&self) {
        self.client.transport.proxy_logins.clear();
    }

    /// The restrictions of this context, if any.
    pub fn access(&self) -> Option<&Arc<AccessPolicy>> {
        self.access.as_ref()
    }
}

fn default_cache(public_only: bool) -> Option<Arc<HttpCache>> {
    let off = |n: &str| std::env::var(n).map(|v| v == "0" || v.eq_ignore_ascii_case("off")).unwrap_or(false);
    if off("RH_HTTP_CACHE") {
        return None;
    }
    let dir = if off("RH_DISK_CACHE") { None } else { platform_cache_dir() };
    let Some(mut dir) = dir else { return Some(Arc::new(HttpCache::memory(64 << 20))) };
    if public_only {
        let mut name = dir.file_name().unwrap_or_default().to_os_string();
        name.push("-public");
        dir.set_file_name(name);
    }
    // Cached responses may vary on the User-Agent without saying so: key the
    // disk cache to its family (the version token is dropped so releases keep
    // it).
    let ua = default_user_agent();
    let identity = ua.rsplit_once(" RabbitHole/").map_or(ua, |(base, _)| base);
    Some(Arc::new(HttpCache::with_disk_identity(64 << 20, &dir, 256 << 20, identity)))
}

#[derive(Debug, Clone)]
pub struct Fetcher {
    pub user_agent: String,
    /// Connect, slot-wait and write bound for every request, and the read
    /// bound for non-script requests (navigation, subresources).
    pub timeout: Duration,
    /// Longest silence tolerated on a script-initiated request (fetch,
    /// XMLHttpRequest, EventSource) before its headers or between body
    /// reads. There is no total cap: long polls and slow streams survive.
    pub idle_timeout: Duration,
    pub max_body: usize,
    /// Extra request headers (name, value).
    pub headers: Vec<(String, String)>,
    /// Shared cookie jar (None = cookies disabled).
    pub cookies: Option<Arc<Mutex<CookieJar>>>,
    /// Cookie store reached through a broker (another process). When set it
    /// is used instead of `cookies`.
    pub cookie_broker: Option<Arc<dyn CookieBroker>>,
    /// Network and `file:` access performed by another process (a sandboxed
    /// renderer). When set, `run`, `file:` reads and WebSocket connections
    /// go through it and this fetcher never uses its own cookies, cache,
    /// connection pool, blocker or files. See [`crate::broker`].
    pub network_broker: Option<Arc<dyn NetworkBroker>>,
    /// Hosts to be reached over HTTPS only (shared by clones). Not used with a
    /// network broker, like the four below.
    pub hsts: Arc<crate::HstsStore>,
    /// Names and passwords given to servers (shared by clones).
    pub auth: Arc<crate::AuthStore>,
    /// Asks the user for a name and password (None: the server's refusal is
    /// the answer).
    pub auth_prompt: Option<Arc<dyn crate::AuthPrompt>>,
    /// The page of the tab the requests are for, as the browser knows it
    /// (None: go by the client of each request).
    pub top_page: Option<Url>,
    /// What is loaded is a part of a page, also when a request calls itself a
    /// document (`<embed>` does).
    pub framed: bool,
    /// `Accept-Language` value.
    pub accept_language: String,
    /// Block requests to known ad/tracker domains (subresources only).
    pub block_trackers: bool,
    /// Requests refused by the blocker so far (shared by clones).
    pub blocked_requests: Arc<AtomicU64>,
    /// Apply Opaque Response Blocking to this fetcher's own responses (see
    /// [`crate::orb`]). Default: `RH_ORB=1`. The browser process of the
    /// multiprocess mode applies it itself, per stream, and keeps this off.
    pub orb: bool,
    /// Connection pools and caches (shared by clones).
    pub net: Arc<NetContext>,
    /// Present in the browser. Shared by clones of one document's loader.
    pub local_network: Option<crate::local_network::LocalNetwork>,
    /// Which identity the request headers present (see [`HeaderProfile`]).
    pub header_profile: HeaderProfile,
    /// Check robots.txt before top-level navigations (bot mode).
    pub respect_robots: bool,
    /// Optional request log (agent interface: network listing, waits).
    pub log: Option<Arc<crate::netlog::NetLog>>,
    /// Called after every HTTP request (devtools network view).
    pub observer: Option<NetObserver>,
    /// Receives a [`TimingEvent`] per HTTP request (Resource Timing).
    pub timing: Option<TimingObserver>,
    /// Which `file:` URLs may be read. The engine marks the fetchers of its
    /// documents (see [`crate::may_load_file`]).
    pub local_files: crate::LocalFiles,
    /// Told when a result is in the channel of a request made in the
    /// background, a WebSocket or an EventSource (see [`crate::wake`]).
    /// Without one the owner of those channels polls them.
    pub signal: Option<NetworkSignal>,
}

/// One finished HTTP request, for a network log.
#[derive(Debug, Clone)]
pub struct NetEvent {
    pub method: String,
    pub url: Url,
    pub dest: Destination,
    /// None when the request failed.
    pub status: Option<u16>,
    pub content_type: String,
    /// Announced body length (Content-Length), when known.
    pub size: Option<u64>,
    /// Time to the response headers.
    pub duration: Duration,
    pub error: Option<String>,
}

/// Callback receiving [`NetEvent`]s (shared by fetcher clones).
#[derive(Clone)]
pub struct NetObserver(pub Arc<dyn Fn(&NetEvent) + Send + Sync>);

impl std::fmt::Debug for NetObserver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NetObserver")
    }
}


/// One HTTP request for Resource Timing: when it started and when its
/// final response's headers arrived, with what a timing entry exposes.
#[derive(Debug, Clone)]
pub struct TimingEvent {
    /// The request's URL before redirects (the entry's name).
    pub request_url: Url,
    /// The final URL.
    pub url: Url,
    pub dest: Destination,
    /// Made by `navigator.sendBeacon()`.
    pub beacon: bool,
    /// Whether this request blocked rendering when it started (Resource Timing).
    pub render_blocking: bool,
    pub started: std::time::Instant,
    pub response_at: std::time::Instant,
    /// 0 for a network error.
    pub status: u16,
    /// `basic`, `cors`, `opaque`, `opaqueredirect`, or `error`.
    pub response_type: &'static str,
    pub redirected: bool,
    /// The URL of every response in the redirect chain, the final one last.
    pub url_list: Vec<Url>,
    /// Each response's `Timing-Allow-Origin` (parallel to `url_list`; `None`
    /// also where it is not known). A network broker (process mode) reports
    /// only the final response's headers, so after a redirect it made the
    /// check fails for every hop that is not same-origin.
    pub hop_timing_allow: Vec<Option<String>>,
    /// The request was made with CORS (a `crossorigin` element, a font, a
    /// module script).
    pub cors_request: bool,
    /// A CORS request that sent credentials.
    pub cors_credentials: bool,
    /// The final response's `Access-Control-*` header lines.
    pub cors_headers: Vec<(String, String)>,
    /// MIME type essence of the response.
    pub content_type: String,
    /// For distinguishing frame downloads from document responses.
    pub content_disposition: Option<String>,
    pub content_encoding: String,
    pub content_length: Option<u64>,
}

impl TimingEvent {
    /// Fetch's TAO check over every response of the chain, for a document
    /// with the serialized origin `origin` ("null" when opaque): whether it
    /// may see detailed timing and sizes. A navigation back from another
    /// origin needs the header like any other request.
    pub fn timing_allowed(&self, origin: &str) -> bool {
        let (mut basic, mut tainted) = (true, false);
        for (i, url) in self.url_list.iter().enumerate() {
            if i > 0 {
                let previous = self.url_list[i - 1].origin();
                tainted |= url.origin() != previous && previous != origin;
            }
            let same = origin != "null" && url.origin() == origin;
            basic &= same;
            let request_origin = if tainted { "null" } else { origin };
            let listed = self.hop_timing_allow.get(i).and_then(Option::as_deref).is_some_and(|value| {
                value.split(',').map(|v| v.trim_matches([' ', '\t'])).any(|v| v == "*" || v == request_origin)
            });
            if !(listed || basic) {
                return false;
            }
        }
        !self.url_list.is_empty()
    }

    /// Whether the response is CORS-same-origin for such a document, so
    /// that it may see its status and content type.
    pub fn cors_same_origin(&self, origin: &str) -> bool {
        if matches!(self.response_type, "opaqueredirect" | "error") {
            return false;
        }
        if origin != "null" && !self.url_list.is_empty() && self.url_list.iter().all(|url| url.origin() == origin) {
            return true;
        }
        if self.dest.is_navigation() || self.response_type == "opaque" {
            return false;
        }
        if self.response_type == "cors" {
            return true;
        }
        self.cors_request && cors::cors_check(&self.cors_headers, origin, self.cors_credentials).is_ok()
    }
}

/// Callback receiving [`TimingEvent`]s (shared by fetcher clones). It runs
/// on the fetching thread and should only queue the event.
#[derive(Clone)]
pub struct TimingObserver(pub Arc<dyn Fn(TimingEvent) + Send + Sync>);

impl std::fmt::Debug for TimingObserver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TimingObserver")
    }
}

/// The identity a [`Fetcher`] presents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HeaderProfile {
    /// Chrome-like headers (User-Agent, `sec-ch-ua*` client hints): the GUI.
    #[default]
    Browser,
    /// An honest bot identity: [`bot_user_agent`] and no client hints
    /// (MCP server, CLI, programmatic use).
    Bot,
}

/// The User-Agent sent in [`HeaderProfile::Bot`] mode.
pub fn bot_user_agent() -> String {
    let v = env!("CARGO_PKG_VERSION");
    format!("Mozilla/5.0 (compatible; RabbitHoleBot/{v}; +https://github.com/i234dev/RabbitHoleBrowser) RabbitHole/{v}")
}

/// How many hosts one document may have connected to ahead of its requests.
const PRECONNECTS_PER_DOCUMENT: usize = 6;

/// The origins one document has asked [`Fetcher::preconnect`] for. Make one
/// per document.
#[derive(Debug, Default)]
pub struct PreconnectBudget(Mutex<HashSet<String>>);

impl PreconnectBudget {
    /// `start` for `url`'s origin, unless it had one or the document had all
    /// of its own; only what was started counts.
    fn spend(&self, url: &Url, start: impl FnOnce() -> bool) -> bool {
        let mut origins = self.0.lock().unwrap();
        let origin = url.origin();
        if origins.len() >= PRECONNECTS_PER_DOCUMENT || origins.contains(&origin) {
            return false;
        }
        let started = start();
        if started {
            origins.insert(origin);
        }
        started
    }
}

impl Fetcher {
    /// `<link rel=preconnect>` and `dns-prefetch`: a document of `client`
    /// names a host it is about to ask. In the background, make the connection
    /// its first request there will use; nothing is sent on it. Returns
    /// whether one was started (with a network broker: whether the browser
    /// was asked, which decides for itself).
    pub fn preconnect(&self, url: &Url, client: &Initiator, budget: &PreconnectBudget) -> bool {
        if !matches!(url.scheme.as_str(), "http" | "https") || url.host.is_empty() {
            return false;
        }
        budget.spend(url, || match &self.network_broker {
            Some(broker) => {
                broker.preconnect(url, client);
                true
            }
            None => self.preconnect_now(url, client, Box::new(())),
        })
    }

    /// Every rule a request of `client` to `url` would meet, then the pool.
    pub(crate) fn preconnect_now(&self, url: &Url, client: &Initiator, hold: crate::client::Hold) -> bool {
        if !matches!(url.scheme.as_str(), "http" | "https") || url.host.is_empty() || url.port.is_some_and(crate::url::is_bad_port) {
            return false;
        }
        // Not allowed to connect here, or a recording is replayed or made.
        if crate::transport::check_direct_network().is_err() || crate::rec::recorder().is_some() {
            return false;
        }
        // Mixed content: what would be upgraded depends on what is asked for,
        // which is not known yet, so nothing insecure is opened.
        if client.is_secure() && !crate::cookies::is_secure_url(url) {
            return false;
        }
        // The address the request will be sent to, so that nothing is opened
        // in clear to a host that wants HTTPS.
        let secure = self.strict_socket(url, client);
        let url = secure.as_ref().unwrap_or(url);
        if self.net.access().is_some_and(|access| access.check_url(url).is_err()) {
            return false;
        }
        if self.block_trackers {
            let asked = Request::get(url.clone()).with_dest(Destination::Empty).from_client(client.clone());
            if crate::blocker::should_block(&asked) {
                return false;
            }
        }
        let check = self.local_network.as_ref().map(|n| n.request(client, false, None).quiet());
        self.net.client.preconnect_checked(url, self.timeout, hold, check)
    }

    /// The `Cookie` header for a request, from the broker if set, else the jar.
    pub fn cookie_header(&self, url: &Url, ctx: &CookieContext) -> Option<String> {
        if let Some(b) = &self.cookie_broker {
            return b.request_header(url, ctx);
        }
        self.cookies.as_ref().and_then(|jar| jar.lock().unwrap().header_for_context(url, ctx))
    }

    /// Store the `Set-Cookie` values of a response, in the broker if set, else the jar.
    pub fn store_cookies(&self, url: &Url, ctx: &CookieContext, set_cookie_values: &[String]) {
        if let Some(b) = &self.cookie_broker {
            b.store_response_cookies(url, ctx, set_cookie_values);
        } else if let Some(jar) = &self.cookies {
            jar.lock().unwrap().store_from_response(url, set_cookie_values, ctx);
        }
    }

    /// `document.cookie` getter (broker first, then the jar; empty without either).
    pub fn script_cookies(&self, url: &Url) -> String {
        if let Some(b) = &self.cookie_broker {
            return b.script_cookies(url);
        }
        match &self.cookies {
            Some(jar) => jar.lock().unwrap().script_cookies(url),
            None => String::new(),
        }
    }

    /// `document.cookie = value` setter (broker first, then the jar).
    pub fn store_script_cookie(&self, url: &Url, value: &str) {
        if let Some(b) = &self.cookie_broker {
            b.store_script_cookie(url, value);
        } else if let Some(jar) = &self.cookies {
            jar.lock().unwrap().store_from_script(url, value);
        }
    }
}

impl Default for Fetcher {
    fn default() -> Self {
        Fetcher {
            user_agent: default_user_agent().into(),
            timeout: Duration::from_secs(15),
            idle_timeout: Duration::from_secs(300),
            max_body: 32 * 1024 * 1024,
            headers: Vec::new(),
            cookies: None,
            cookie_broker: None,
            network_broker: None,
            hsts: Arc::default(),
            auth: Arc::default(),
            auth_prompt: None,
            top_page: None,
            framed: false,
            accept_language: "es-ES,es;q=0.9,en;q=0.8".into(),
            block_trackers: true,
            blocked_requests: Arc::new(AtomicU64::new(0)),
            orb: crate::orb::enabled_by_env(),
            net: NetContext::shared(),
            local_network: None,
            header_profile: HeaderProfile::Browser,
            respect_robots: false,
            log: None,
            observer: None,
            timing: None,
            local_files: crate::LocalFiles::default(),
            signal: None,
        }
    }
}

impl Fetcher {
    /// A renderer can defer a mixed-content decision to its browser only
    /// when the latter checks the resolved address and permission.
    pub fn checks_local_network(&self) -> bool {
        self.network_broker.as_ref().map_or_else(|| self.local_network.is_some(), |b| b.checks_local_network())
    }

    /// Tighten this loader's requests, including socket and worker clones.
    /// The browser still checks the origin and the actual peer independently.
    pub fn restrict_local_network(&mut self, extra: crate::local_network::Restrictions) {
        if extra == Default::default() { return; }
        if let Some(network) = &mut self.local_network { network.restrict(extra); }
        if let Some(broker) = self.network_broker.as_ref().and_then(|b| b.restricted_network(extra)) {
            self.network_broker = Some(broker);
        }
    }

    /// The two Permissions API entries are read-only to scripts.
    pub fn network_permission(&self, client: &Initiator, space: AddressSpace) -> Option<bool> {
        let Initiator::Page(page) = client else { return Some(false) };
        if page.scheme != "https" || space == AddressSpace::Public { return Some(false); }
        let origin = page.origin();
        if let Some(broker) = &self.network_broker {
            return broker.network_permission(&origin, space);
        }
        self.local_network.as_ref().map_or(Some(false), |n| n.decision(&origin, space))
    }

    /// A fetcher with its own connection pool and a memory-only cache
    /// (tests, private windows).
    pub fn isolated() -> Fetcher {
        Fetcher { net: Arc::new(NetContext::new(Some(Arc::new(HttpCache::memory(32 << 20))))), ..Fetcher::default() }
    }

    /// Replace the network context (e.g. a custom cache directory).
    pub fn with_context(mut self, net: Arc<NetContext>) -> Fetcher {
        self.net = net;
        self
    }

    /// Switch identity: [`HeaderProfile::Bot`] also sets the bot
    /// User-Agent and turns robots.txt checks on; `Browser` restores the
    /// Chrome-like User-Agent and turns them off.
    pub fn set_header_profile(&mut self, profile: HeaderProfile) {
        self.header_profile = profile;
        match profile {
            HeaderProfile::Bot => {
                self.user_agent = bot_user_agent();
                self.respect_robots = true;
            }
            HeaderProfile::Browser => {
                self.user_agent = default_user_agent().into();
                self.respect_robots = false;
            }
        }
    }

    /// Fail top-level navigations that the origin's robots.txt disallows
    /// for `RabbitHoleBot` (fetched once per origin and cached).
    fn check_robots(&self, req: &Request) -> Result<(), FetchError> {
        let top_level = req.dest == Destination::Document && req.mode.is_none_or(|m| m == RequestMode::Navigate);
        if !self.respect_robots || !top_level || !req.url.is_http() || req.url.path == "/robots.txt" {
            return Ok(());
        }
        // The request itself reports the refusal; do not remember the origin
        // as having no rules.
        if self.net.access().is_some_and(|a| a.check_url(&req.url).is_err()) {
            return Ok(());
        }
        let origin = req.url.origin();
        let robots = match self.net.robots.get(&origin) {
            Some(r) => r,
            None => {
                let mut f = self.clone();
                f.respect_robots = false;
                f.log = None;
                f.timeout = self.timeout.min(Duration::from_secs(8));
                let parsed = Url::parse_absolute(&format!("{origin}/robots.txt"))
                    .and_then(|u| f.request(&Request::get(u).with_dest(Destination::Empty).from_client(Initiator::Browser)).ok())
                    .filter(|r| r.status == 200)
                    .map(|r| crate::robots::Robots::parse(&crate::charset::decode_text(&r.body, r.charset.as_deref()), crate::robots::BOT_TOKEN))
                    .unwrap_or_default();
                self.net.robots.put(&origin, parsed.clone());
                parsed
            }
        };
        let path = match &req.url.query {
            Some(q) => format!("{}?{}", req.url.path, q),
            None => req.url.path.clone(),
        };
        if robots.allows(&path) {
            Ok(())
        } else {
            Err(FetchError::Robots(req.url.to_string()))
        }
    }

    /// Counters (protocols, connections, cache hits).
    pub fn stats(&self) -> String {
        self.net.client.stats.snapshot()
    }

    /// Speak HTTP/2 with prior knowledge to a plain-http origin
    /// (`http://host:port`). For tests against local h2c servers.
    pub fn set_h2_prior_knowledge(&self, origin: &str) {
        let u = Url::parse_absolute(origin).expect("origin URL");
        let key = format!("{}://{}:{}", u.scheme, u.host.to_ascii_lowercase(), u.port.or(u.default_port()).unwrap_or(80));
        self.net.client.h2c.lock().unwrap().insert(key);
    }

    /// Drop pooled connections (the cache is kept).
    pub fn close_connections(&self) {
        self.net.client.clear();
    }
}


/// Split a Content-Type header into (lower-cased mime, lower-cased charset).
pub fn parse_content_type(header: &str) -> (String, Option<String>) {
    let mut parts = header.split(';');
    let mime = parts.next().unwrap_or("").trim().to_ascii_lowercase();
    // The charset parameter as the MIME Sniffing parser reads it (quoted
    // strings, invalid parameters dropped, first occurrence wins).
    let charset = crate::mime::charset(header).map(|v| v.trim_matches(['\t', '\n', '\x0c', '\r', ' ']).to_ascii_lowercase());
    (mime, charset)
}

/// MIME type guessed from a file extension.
pub fn mime_for_extension(ext: &str) -> &'static str {
    match ext.to_ascii_lowercase().as_str() {
        "html" | "htm" | "xhtml" => "text/html",
        "css" => "text/css",
        "js" | "mjs" => "text/javascript",
        "json" => "application/json",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "svg" => "image/svg+xml",
        "txt" | "md" | "markdown" | "rs" | "toml" | "log" => "text/plain",
        "xml" => "application/xml",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

/// Lenient base64 decoder (standard and URL-safe alphabets, optional
/// padding, whitespace ignored). Returns None on an invalid character.
pub fn base64_decode(input: &str) -> Option<Vec<u8>> {
    const DIGITS: [u8; 256] = {
        let mut table = [0xff; 256];
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut i = 0;
        while i < alphabet.len() {
            table[alphabet[i] as usize] = i as u8;
            i += 1;
        }
        table[b'-' as usize] = 62;
        table[b'_' as usize] = 63;
        table
    };

    let mut out = Vec::with_capacity(input.len() / 4 * 3 + input.len() % 4 * 3 / 4);
    // Serialized buffers typically contain long runs of complete quartets.
    // Stop before any whitespace, padding or invalid character so the
    // tail uses the same forgiving rules, even across a quartet boundary.
    let mut bytes = input.as_bytes();
    while let [a, b, c, d, rest @ ..] = bytes {
        let (a, b, c, d) = (DIGITS[*a as usize], DIGITS[*b as usize], DIGITS[*c as usize], DIGITS[*d as usize]);
        if a | b | c | d == 0xff {
            break;
        }
        out.extend_from_slice(&[(a << 2) | (b >> 4), (b << 4) | (c >> 2), (c << 6) | d]);
        bytes = rest;
    }

    let mut acc: u32 = 0;
    let mut bits = 0u32;
    for &c in bytes {
        let v = DIGITS[c as usize];
        if v == 0xff {
            if c == b'=' { break; }
            if c.is_ascii_whitespace() { continue; }
            return None;
        }
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xFF) as u8);
        }
    }
    Some(out)
}

fn read_limited<R: Read>(reader: R, max: usize) -> Result<Vec<u8>, FetchError> {
    read_limited_seen(reader, max, |_| {})
}

fn read_limited_seen<R: Read>(mut reader: R, max: usize, mut seen: impl FnMut(&[u8])) -> Result<Vec<u8>, FetchError> {
    let mut body = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        let n = reader.read(&mut buf).map_err(|e| {
            if e.kind() == std::io::ErrorKind::TimedOut || e.kind() == std::io::ErrorKind::WouldBlock {
                FetchError::Timeout
            } else {
                FetchError::Io(e.to_string())
            }
        })?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&buf[..n]);
        if body.len() > max {
            return Err(FetchError::TooLarge);
        }
        seen(&buf[..n]);
    }
    Ok(body)
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

pub use crate::coding::decode_content;

/// Copies the body into the HTTP cache once it was read completely.
struct CacheTee {
    peer: Option<crate::local_network::Peer>,
    inner: Box<dyn Read + Send>,
    buf: Option<Vec<u8>>,
    cache: Arc<HttpCache>,
    key: String,
    status: u16,
    req_headers: Vec<(String, RequestHeaderValue)>,
    resp_headers: Vec<(String, String)>,
    times: (u64, u64),
}

impl Read for CacheTee {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        match self.inner.read(out) {
            Ok(0) => {
                if let Some(body) = self.buf.take() {
                    self.cache.store_request(&self.key, "GET", self.status, &self.req_headers, &self.resp_headers, body, self.times.0, self.times.1, self.peer);
                }
                Ok(0)
            }
            Ok(n) => {
                if let Some(b) = &mut self.buf {
                    if b.len() + n > self.cache.max_entry {
                        self.buf = None;
                    } else {
                        b.extend_from_slice(&out[..n]);
                    }
                }
                Ok(n)
            }
            Err(e) => {
                self.buf = None;
                Err(e)
            }
        }
    }
}

/// One HTTP exchange (after cache handling).
struct Hop {
    peer: Option<crate::local_network::Peer>,
    status: u16,
    /// Reason phrase (`None` for cached responses).
    reason: Option<String>,
    headers: Vec<(String, String)>,
    body: Box<dyn Read + Send>,
    content_length: Option<u64>,
    h1_framing: Option<Framing>,
    body_abort: Option<BodyAbort>,
    /// The server's own answer just now: None from the cache, else its
    /// `Strict-Transport-Security` (empty when it said nothing).
    live: Option<String>,
}

/// Outcome of the redirect loop.
struct Outcome {
    peer: Option<crate::local_network::Peer>,
    url: Url,
    status: u16,
    reason: Option<String>,
    headers: Vec<(String, String)>,
    body: Box<dyn Read + Send>,
    content_length: Option<u64>,
    h1_framing: Option<Framing>,
    kind: ResponseType,
    url_list: Vec<Url>,
    /// See [`Response::opaque`].
    opaque: bool,
    /// `Timing-Allow-Origin` of each response of `url_list` (empty when a
    /// broker made the hops).
    hop_timing_allow: Vec<Option<String>>,
    body_abort: Option<BodyAbort>,
    /// The real status and headers of an opaque response (which carries none),
    /// for Opaque Response Blocking; never handed to a page.
    raw_head: Option<(u16, Vec<(String, String)>)>,
}

#[derive(Default)]
struct RedirectHeaders {
    strip_authorization: bool,
    strip_body: bool,
}

impl RedirectHeaders {
    fn keeps(&self, name: &str) -> bool {
        !(self.strip_authorization && name.eq_ignore_ascii_case("authorization")
            || self.strip_body && ["content-encoding", "content-language", "content-location", "content-type"]
                .iter().any(|field| name.eq_ignore_ascii_case(field)))
    }
}

fn has_header<T>(h: &[(String, T)], name: &str) -> bool {
    h.iter().any(|(k, _)| k.eq_ignore_ascii_case(name))
}

/// Combine Sec-Fetch-Site values along a redirect chain (worst wins).
fn worse_site(a: &'static str, b: &'static str) -> &'static str {
    let rank = |s: &str| match s {
        "none" => 0,
        "same-origin" => 1,
        "same-site" => 2,
        _ => 3,
    };
    if rank(b) > rank(a) {
        b
    } else {
        a
    }
}

/// Whether CORS requests are checked at all: not under `RH_NO_CORS`, and then
/// an answer grants nothing to what reads pixels.
pub fn cors_enforced() -> bool {
    !cors_disabled()
}

fn cors_disabled() -> bool {
    static OFF: OnceLock<bool> = OnceLock::new();
    *OFF.get_or_init(|| std::env::var("RH_NO_CORS").map(|v| v != "0").unwrap_or(false))
}

fn debug_net() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RH_DEBUG_NET").is_some())
}

/// How often one request may put a question to the user.
const MAX_QUESTIONS: usize = 5;

/// What one hop of a request does about a server that asks who the user is.
struct SignIn<'a> {
    fetcher: &'a Fetcher,
    url: &'a Url,
    method: &'a str,
    /// Whose passwords these are; None: this request gets none.
    partition: Option<String>,
    /// The kind of request the user may be asked for (not one by CORS, nor
    /// the document of a frame).
    askable: bool,
    by_cors: bool,
    top_level: bool,
    by_user: bool,
    sent: Option<Sent>,
    /// The user name and password in the URL, until they are tried.
    own: Option<Credentials>,
    renewed: u8,
    questions: usize,
}

impl<'a> SignIn<'a> {
    fn new(fetcher: &'a Fetcher, req: &'a Request, url: &'a Url, method: &'a str, by_cors: bool, login: Option<&(String, Credentials)>) -> SignIn<'a> {
        let top_level = fetcher.is_page(req);
        let client = req.client();
        let partition = fetcher.login_partition(client, url, top_level);
        // (Another site's page must not sign the user in with a guess.)
        let own = Credentials::of_url(url).filter(|_| partition.is_some())
            .or_else(|| login.filter(|(origin, _)| top_level && *origin == url.origin()).map(|(_, login)| login.clone()));
        // What the request says itself goes before what is remembered.
        let sent = partition.as_ref().filter(|_| !fetcher.auth.is_empty())
            .and_then(|partition| fetcher.auth.ahead(partition, url, method, &crate::auth::target(url)))
            .filter(|sent| own.as_ref().is_none_or(|own| *own == sent.credentials));
        let askable = !by_cors && (top_level || !req.dest.is_navigation() && req.user_activation);
        let by_user = top_level && (*client == Initiator::Browser || req.user_activation);
        SignIn { fetcher, url, method, partition, askable, by_cors, top_level, by_user, sent, own, renewed: 0, questions: 0 }
    }

    fn header(&self) -> Option<String> {
        self.sent.as_ref().map(|sent| sent.header.clone())
    }

    /// Whether the user may be asked: for the page itself and for what belongs
    /// to its site.
    fn may_ask(&self) -> bool {
        self.askable && self.fetcher.auth_prompt.is_some() && self.partition.is_some()
    }

    /// The server refused: is there another answer to try?
    fn answer(&mut self, headers: &[(String, String)]) -> bool {
        let Some(challenge) = Challenge::best(headers, "www-authenticate") else { return false };
        let Some(partition) = self.partition.clone() else { return false };
        let (store, origin) = (&self.fetcher.auth, self.url.origin());
        let space = Space { partition, origin: origin.clone(), realm: challenge.realm.clone() };
        let (mut who, mut bad) = (None, None);
        if let Some(sent) = self.sent.take().filter(|sent| sent.realm == space.realm) {
            // An old nonce says nothing of the password.
            if challenge.is_digest() && (challenge.stale || sent.ahead) && self.renewed < 2 {
                self.renewed += 1;
                who = Some(sent.credentials);
            } else {
                store.reject(&space, &sent.credentials);
                bad = Some(sent.credentials);
            }
        }
        // The refusal of a request by CORS is its answer (Fetch, HTTP-network-
        // or-cache fetch): only an old nonce is replaced.
        if who.is_none() && self.by_cors {
            return false;
        }
        if who.is_none() {
            who = self.own.take();
        }
        if who.is_none() {
            let question = AuthQuestion {
                host: origin,
                proxy: false,
                encrypted: crate::cookies::is_secure_url(self.url),
                again: bad.is_some(),
                navigation: self.top_level,
                by_user: self.by_user,
            };
            if self.questions > MAX_QUESTIONS {
                return false;
            }
            self.questions += 1;
            let prompt = self.fetcher.auth_prompt.as_deref().filter(|_| self.may_ask() && self.questions <= MAX_QUESTIONS).map(|prompt| (prompt, &question));
            who = store.find(&space, challenge.is_digest(), bad.as_ref(), prompt);
        }
        let Some(who) = who else { return false };
        self.sent = Some(store.answer(&space, self.url, &challenge, who, self.method, &crate::auth::target(self.url)));
        true
    }
}

impl Fetcher {
    /// Run a request, reporting it to the observer.
    fn run_observed(&self, req: &Request) -> Result<Outcome, FetchError> {
        self.run_observed_with_cancel(req, false)
    }

    fn run_observed_with_cancel(&self, req: &Request, cancellable: bool) -> Result<Outcome, FetchError> {
        if self.observer.is_none() && self.timing.is_none() {
            return self.run(req, cancellable);
        }
        let start = std::time::Instant::now();
        let out = self.run(req, cancellable);
        if let Some(timing) = &self.timing {
            (timing.0)(self.timing_event(req, &out, start));
        }
        let Some(obs) = &self.observer else { return out };
        let ev = match &out {
            Ok(o) => NetEvent {
                method: req.method.to_ascii_uppercase(),
                url: o.url.clone(),
                dest: req.dest,
                status: Some(o.status),
                content_type: o.headers.iter().find(|(k, _)| k == "content-type").map(|(_, v)| v.clone()).unwrap_or_default(),
                size: o.content_length,
                duration: start.elapsed(),
                error: None,
            },
            Err(e) => NetEvent {
                method: req.method.to_ascii_uppercase(),
                url: req.url.clone(),
                dest: req.dest,
                status: None,
                content_type: String::new(),
                size: None,
                duration: start.elapsed(),
                error: Some(e.to_string()),
            },
        };
        (obs.0)(&ev);
        out
    }

    fn timing_event(&self, req: &Request, out: &Result<Outcome, FetchError>, started: std::time::Instant) -> TimingEvent {
        let header = |o: &Outcome, name: &str| o.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone());
        let mut event = TimingEvent {
            request_url: req.url.clone(),
            url: req.url.clone(),
            dest: req.dest,
            beacon: req.beacon,
            render_blocking: req.render_blocking,
            started,
            response_at: std::time::Instant::now(),
            status: 0,
            response_type: "error",
            redirected: false,
            url_list: vec![req.url.clone()],
            hop_timing_allow: vec![None],
            cors_request: false,
            cors_credentials: false,
            cors_headers: Vec::new(),
            content_type: String::new(),
            content_disposition: None,
            content_encoding: String::new(),
            content_length: None,
        };
        let cors_mode = req.mode == Some(RequestMode::Cors) || req.metadata_mode == Some("cors") || req.dest == Destination::Font
            || req.headers.iter().any(|(name, _)| name.eq_ignore_ascii_case("origin"));
        event.cors_request = cors_mode;
        // A CSS font is anonymous by default but can explicitly request
        // credentials. A legacy font fetch has no explicit request mode.
        event.cors_credentials = cors_mode && (req.dest != Destination::Font || req.mode.is_some()) && req.credentials == CredentialsMode::Include;
        if let Ok(o) = out {
            let mime = crate::mime::from_content_type_headers(o.headers.iter().filter(|(k, _)| k == "content-type").map(|(_, v)| v.as_str()));
            event.url = o.url.clone();
            event.status = o.status;
            event.response_type = match o.kind {
                ResponseType::Basic | ResponseType::Default => "basic",
                ResponseType::Cors => "cors",
                ResponseType::Opaque => "opaque",
                ResponseType::OpaqueRedirect => "opaqueredirect",
            };
            event.redirected = o.url_list.len() > 1 || o.url != req.url;
            event.url_list = if o.url_list.is_empty() { vec![o.url.clone()] } else { o.url_list.clone() };
            // An opaque response's own headers are kept aside.
            let head = o.raw_head.as_ref().map_or(o.headers.as_slice(), |(_, headers)| headers.as_slice());
            let joined = |name: &str| {
                let values: Vec<&str> = head.iter().filter(|(k, _)| k == name).map(|(_, v)| v.as_str()).collect();
                (!values.is_empty()).then(|| values.join(", "))
            };
            let hops = event.url_list.len();
            event.hop_timing_allow = if o.hop_timing_allow.len() == hops {
                o.hop_timing_allow.clone()
            } else {
                let mut unknown = vec![None; hops];
                unknown[hops - 1] = joined("timing-allow-origin");
                unknown
            };
            event.cors_headers = head.iter().filter(|(k, _)| k.starts_with("access-control-")).cloned().collect();
            event.content_type = mime.split(';').next().unwrap_or("").to_string();
            if matches!(req.dest, Destination::IFrame | Destination::Frame) {
                event.content_disposition = header(o, "content-disposition");
            }
            event.content_encoding = header(o, "content-encoding").unwrap_or_default();
            event.content_length = header(o, "content-length").and_then(|v| v.trim().parse().ok());
        }
        event
    }

    /// Fetch any supported URL: http/https (redirects followed, content
    /// codings decoded, HTTP cache), file, data (base64 or
    /// percent-encoded), about.
    pub fn fetch(&self, url: &Url) -> Result<Response, FetchError> {
        match url.scheme.as_str() {
            "http" | "https" => self.request(&Request::get(url.clone()).from_client(Initiator::Browser)),
            "file" => {
                if self.local_files == crate::LocalFiles::Refused {
                    return Err(FetchError::Other(crate::access::local_refusal(url)));
                }
                if let Some(access) = self.net.access() {
                    access.check_file_from(&Initiator::Browser).map_err(FetchError::Other)?;
                    // Before anything touches the filesystem.
                    access.check_url(url).map_err(FetchError::Other)?;
                }
                match &self.network_broker {
                    Some(broker) => broker.read_file(url),
                    None => self.fetch_file(url),
                }
            }
            "data" => fetch_data(url),
            "about" => {
                if url.is_blank_document() {
                    Ok(Response {
                        url: url.clone(),
                        opaque: false,
                        status: 200,
                        content_type: "text/html".into(),
                        charset: Some("utf-8".into()),
                        body: Vec::new(),
                        headers: Vec::new(),
                        status_text: None,
                        from: None,
                    })
                } else {
                    Err(FetchError::UnsupportedScheme(url.to_string()))
                }
            }
            other => Err(FetchError::UnsupportedScheme(other.to_string())),
        }
    }

    /// A non-http request: `file:` URLs are for the operator and for `file:`
    /// documents, never for web pages.
    fn fetch_local(&self, req: &Request) -> Result<Response, FetchError> {
        if req.url.scheme == "file" {
            // A policy goes first: its refusal names the flag it lacks.
            if let Some(access) = self.net.access() {
                access.check_file_from(req.client()).map_err(FetchError::Other)?;
            }
            let unmarked = req.client().creator().is_some_and(|u| u.scheme == "about") && self.local_files != crate::LocalFiles::Document;
            if unmarked || !crate::access::may_load_file(req.client()) {
                return Err(FetchError::Other(crate::access::local_refusal(&req.url)));
            }
        }
        self.fetch(&req.url)
    }

    /// Perform an arbitrary request (GET/POST/...): redirects (303 and
    /// 301/302 on POST become GET, as in browsers), cookies (SameSite
    /// aware), referrer policy, HTTP cache, HTTP/2 when available.
    pub fn request(&self, req: &Request) -> Result<Response, FetchError> {
        if !req.url.is_http() {
            return self.fetch_local(req);
        }
        self.check_robots(req)?;
        self.request_logged(req).map(|(response, _)| response)
    }

    /// [`Fetcher::request`] with the URLs the response came through: the
    /// request's, each redirect target, and last the response's own. A
    /// caller that decides what script may read of a response needs them.
    pub fn request_with_url_list(&self, req: &Request) -> Result<(Response, Vec<Url>), FetchError> {
        if !req.url.is_http() {
            return self.fetch_local(req).map(|response| (response, vec![req.url.clone()]));
        }
        self.check_robots(req)?;
        self.request_logged(req)
    }

    fn request_logged(&self, req: &Request) -> Result<(Response, Vec<Url>), FetchError> {
        let Some(log) = self.log.clone() else { return self.request_inner(req) };
        let id = log.begin(req);
        let r = self.request_inner(req);
        match &r {
            Ok((resp, _)) => log.finish(id, resp.status, &resp.content_type, Some(resp.body.len() as u64), Some(&resp.body)),
            Err(e) => log.fail(id, &e.to_string()),
        }
        r
    }

    fn request_inner(&self, req: &Request) -> Result<(Response, Vec<Url>), FetchError> {
        let mut out = self.run_observed(req)?;
        let url_list = std::mem::take(&mut out.url_list);
        if req.mode.is_none() && req.dest == Destination::Image && orb_blocks_image(req, &out.url, &out.headers) {
            return Err(FetchError::Other("Blocked by Opaque Response Blocking".into()));
        }
        let api = req.mode.is_some();
        let (content_type, charset) = wire_content_type(&out.headers);
        let body = if out.kind == ResponseType::Opaque || out.kind == ResponseType::OpaqueRedirect {
            Vec::new()
        } else {
            read_limited(out.body, self.max_body)?
        };
        if !api && out.status >= 400 && body.is_empty() {
            return Err(FetchError::Http(out.status));
        }
        // XHR and synchronous Fetch use this path; native navigation and
        // downloads retain their historical text interpretation.
        let headers = if api && req.mode != Some(RequestMode::Navigate) {
            out.headers
        } else {
            native_response_headers(out.headers)
        };
        Ok((Response { url: out.url, opaque: out.opaque, status: out.status, content_type, charset, body, headers, status_text: out.reason, from: out.peer.map(Peer::space) }, url_list))
    }

    /// Fetch-API request (`fetch()` / `XMLHttpRequest`): `req.mode`
    /// (default `cors`) and `req.credentials` apply; cross-origin
    /// requests need CORS approval (with a preflight for non-simple
    /// requests), `no-cors` cross-origin responses are opaque, redirect
    /// modes are honoured. Errors are network errors for scripts.
    pub fn fetch_api(&self, req: &Request) -> Result<ApiResponse, FetchError> {
        let mut req = req.clone();
        if req.mode.is_none() {
            req.mode = Some(RequestMode::Cors);
            req.credentials = CredentialsMode::SameOrigin;
        }
        if !req.url.is_http() {
            if req.url.scheme == "data" || req.url.scheme == "about" || req.url.scheme == "file" {
                let r = self.fetch_local(&req)?;
                return Ok(ApiResponse { url_list: vec![r.url.clone()], response: r, kind: ResponseType::Basic, redirected: false });
            }
            return Err(FetchError::UnsupportedScheme(req.url.scheme.clone()));
        }
        let Some(log) = self.log.clone() else { return self.fetch_api_inner(&req) };
        let id = log.begin(&req);
        let r = self.fetch_api_inner(&req);
        match &r {
            Ok(a) => log.finish(id, a.response.status, &a.response.content_type, Some(a.response.body.len() as u64), Some(&a.response.body)),
            Err(e) => log.fail(id, &e.to_string()),
        }
        r
    }

    fn fetch_api_inner(&self, req: &Request) -> Result<ApiResponse, FetchError> {
        let out = self.run_observed(req)?;
        let (content_type, charset) = wire_content_type(&out.headers);
        let opaque = matches!(out.kind, ResponseType::Opaque | ResponseType::OpaqueRedirect);
        let body = if opaque { Vec::new() } else { read_limited(out.body, self.max_body)? };
        let redirected = out.url_list.len() > 1;
        Ok(ApiResponse {
            response: Response { url: out.url, opaque: out.opaque, status: out.status, content_type, charset, body, headers: out.headers, status_text: out.reason, from: out.peer.map(Peer::space) },
            kind: out.kind,
            redirected,
            url_list: out.url_list,
        })
    }

    /// Start a request and return the response headers plus a streaming
    /// body reader (for downloads of arbitrary size). Redirects, cookies
    /// and the cache are handled like `request`.
    pub fn request_stream(&self, req: &Request) -> Result<StreamedResponse, FetchError> {
        self.request_stream_with_url_list(req).map(|(response, _)| response)
    }

    /// [`Fetcher::request_stream`] with the response's URL list
    /// (see [`Fetcher::request_with_url_list`]).
    pub fn request_stream_with_url_list(&self, req: &Request) -> Result<(StreamedResponse, Vec<Url>), FetchError> {
        self.request_stream_with_tainting(req).map(|(response, urls, _)| (response, urls))
    }

    /// Keep the browser's response tainting when returning a playable stream.
    /// A native media fetch may have a full body and HTTP status even when a
    /// cross-origin hop makes its samples and pixels opaque to script.
    pub fn request_stream_with_tainting(&self, req: &Request) -> Result<(StreamedResponse, Vec<Url>, ResponseType), FetchError> {
        if !req.url.is_http() {
            let r = self.fetch_local(req)?;
            let kind = if r.opaque { ResponseType::Opaque } else { ResponseType::Basic };
            let len = r.body.len() as u64;
            return Ok((StreamedResponse {
                url: r.url,
                status: r.status,
                content_type: r.content_type,
                charset: r.charset,
                headers: r.headers,
                content_length: Some(len),
                reader: Box::new(std::io::Cursor::new(r.body)),
                status_text: r.status_text,
                from: r.from,
            }, vec![req.url.clone()], kind));
        }
        self.check_robots(req)?;
        let id = self.log.as_ref().map(|l| l.begin(req));
        let mut out = match self.run_observed(req) {
            Ok(o) => o,
            Err(e) => {
                if let (Some(l), Some(id)) = (&self.log, id) {
                    l.fail(id, &e.to_string());
                }
                return Err(e);
            }
        };
        let (content_type, charset) = wire_content_type(&out.headers);
        if self.network_broker.is_none() && self.is_page(req) && !matches!(out.status, 204 | 205) {
            if let (Some(network), Some(record)) = (&self.local_network, req.document_response) {
                record(network, &out.url, out.peer, &out.headers, &content_type);
            }
        }
        if let (Some(l), Some(id)) = (&self.log, id) {
            l.finish(id, out.status, &content_type, out.content_length, None);
        }
        let url_list = std::mem::take(&mut out.url_list);
        let kind = if out.opaque { ResponseType::Opaque } else { out.kind };
        Ok((StreamedResponse { url: out.url, status: out.status, content_type, charset, headers: native_response_headers(out.headers), content_length: out.content_length, reader: out.body, status_text: out.reason, from: out.peer.map(Peer::space) }, url_list, kind))
    }

    /// Stream a URL to a file, reporting progress as (bytes so far, total
    /// if known). Returns the final response metadata (headers, no body).
    /// Returns Err(FetchError::Other("cancelled")) when `progress` returns false.
    pub fn download(&self, req: &Request, dest: &std::path::Path, mut progress: impl FnMut(u64, Option<u64>) -> bool) -> Result<Response, FetchError> {
        if self.network_broker.is_some() {
            return Err(FetchError::Other("downloads are performed by the browser process".into()));
        }
        if !req.url.is_http() {
            let resp = self.fetch_local(req)?;
            std::fs::write(dest, &resp.body).map_err(|e| FetchError::Io(e.to_string()))?;
            crate::origin_mark::mark(dest, &req.url);
            progress(resp.body.len() as u64, Some(resp.body.len() as u64));
            return Ok(Response { body: Vec::new(), ..resp });
        }
        let mut req = req.clone();
        req.cache = CacheMode::NoStore;
        let stream = self.request_stream(&req)?;
        if stream.status >= 400 {
            return Err(FetchError::Http(stream.status));
        }
        let meta = Response {
            url: stream.url.clone(),
            opaque: false,
            status: stream.status,
            content_type: stream.content_type.clone(),
            charset: stream.charset.clone(),
            body: Vec::new(),
            headers: stream.headers.clone(),
            status_text: stream.status_text.clone(),
            from: stream.from,
        };
        stream.save_to(dest, &mut progress)?;
        Ok(meta)
    }

    /// Build the request headers in Chrome's order. `origin_header` is the
    /// `Origin` value to send, if any.
    #[allow(clippy::too_many_arguments)]
    fn build_headers(&self, req: &Request, redirect: &RedirectHeaders, site: Option<&'static str>, origin_header: Option<String>, referer: Option<String>, body: Option<&Body>, cookie: Option<String>, credentialed: bool) -> Vec<(String, RequestHeaderValue)> {
        let mut h: Vec<(String, RequestHeaderValue)> = Vec::with_capacity(20);
        let mode = req.metadata_mode.or_else(|| req.mode.map(|m| m.as_str())).unwrap_or(default_mode(req.dest));
        if self.header_profile == HeaderProfile::Browser {
            let brand = crate::ua_hints::default_sec_ch_ua();
            h.push(("sec-ch-ua".into(), brand.into()));
            h.push(("sec-ch-ua-mobile".into(), mobile_hint().into()));
            h.push(("sec-ch-ua-platform".into(), platform_name().into()));
        }
        if req.dest.is_navigation() {
            h.push(("Upgrade-Insecure-Requests".into(), "1".into()));
        }
        if let Some(o) = origin_header {
            h.push(("Origin".into(), o.into()));
        }
        if let Some(body) = body {
            let content_type = req.headers.iter().find(|(name, value)| {
                name.eq_ignore_ascii_case("content-type") && crate::headers::valid_wire_header(name, value.as_bytes())
            })
                .map(|(_, value)| value.clone()).or_else(|| (!body.content_type.is_empty()).then(|| body.content_type.clone().into()));
            if let Some(content_type) = content_type {
                h.push(("Content-Type".into(), content_type));
            }
        }
        h.push(("User-Agent".into(), self.user_agent.clone().into()));
        h.push(("Accept".into(), default_accept(req.dest).into()));
        // Fetch Metadata goes only to potentially trustworthy URLs.
        if let Some(site) = site {
            h.push(("Sec-Fetch-Site".into(), site.into()));
            h.push(("Sec-Fetch-Mode".into(), mode.into()));
            if req.dest.is_navigation() && mode == "navigate" && req.user_activation {
                h.push(("Sec-Fetch-User".into(), "?1".into()));
            }
            h.push(("Sec-Fetch-Dest".into(), req.metadata_dest.unwrap_or_else(|| dest_name(req.dest)).into()));
            // Storage Access headers: a cross-site subresource or frame that
            // carries credentials says it has no storage access grant (the
            // Storage Access API is not implemented, so it never has one).
            if site == "cross-site" && credentialed && req.dest != Destination::Document {
                h.push(("Sec-Fetch-Storage-Access".into(), "none".into()));
            }
        }
        if let Some(r) = referer {
            h.push(("Referer".into(), r.into()));
        }
        h.push(("Accept-Encoding".into(), "gzip, deflate, br, zstd".into()));
        h.push(("Accept-Language".into(), self.accept_language.clone().into()));
        if let Some(c) = cookie {
            h.push(("Cookie".into(), c.into()));
        }
        // Fetcher-level then request-level headers override defaults.
        let defaults = self.headers.iter().map(|(name, value)| (name, value.as_bytes()));
        let supplied = req.headers.iter().map(|(name, value)| (name, value.as_bytes()));
        for (k, v) in defaults.chain(supplied) {
            if !redirect.keeps(k) {
                continue;
            }
            if req.mode.is_some() && cors::is_forbidden_request_header(k) {
                continue;
            }
            if !crate::headers::valid_wire_header(k, v) {
                continue;
            }
            let value = RequestHeaderValue::from_bytes(v.to_vec());
            match h.iter_mut().find(|(hk, _)| hk.eq_ignore_ascii_case(k)) {
                Some(slot) => slot.1 = value,
                None => h.push((k.clone(), value)),
            }
        }
        h
    }

    /// One exchange with the HTTP cache in front of the network.
    #[allow(clippy::too_many_arguments)]
    fn hop(&self, method: &str, url: &Url, headers: &[(String, RequestHeaderValue)], body: Option<&Body>, priority: Priority, incremental: bool, mode: CacheMode, allow_swr: bool, cancellable: bool, fetch_cache_headers: bool, long_idle: bool, cancel: Option<&crate::client::CancelToken>, asker: Option<&Request>, signed_in: bool, check: Option<&Check>) -> Result<Hop, FetchError> {
        let key = url.without_fragment().to_string();
        // Test tool (`RH_NET_REPLAY`): serve from a recording, never the network.
        // `RH_NET_REPLAY_DELAY` makes it answer like a slow one.
        if let Some(store) = crate::rec::replayer() {
            return match store.find(method, &key) {
                Some(r) => {
                    let len = r.body.len() as u64;
                    let body: Box<dyn Read + Send> = match crate::rec::network() {
                        Some(net) => net.exchange(&url.origin(), url.scheme == "https", &r.headers, r.body),
                        None => Box::new(std::io::Cursor::new(r.body)),
                    };
                    Ok(Hop { peer: None, status: r.status, reason: Some(r.reason), headers: r.headers, body, content_length: Some(len), h1_framing: None, body_abort: None, live: None })
                }
                None => Err(FetchError::Io(format!("replay: no recorded response for {method} {key}"))),
            };
        }
        let conditional = ["if-none-match", "if-modified-since", "if-match", "if-unmodified-since", "if-range"].iter().any(|name| has_header(headers, name));
        let mode = if fetch_cache_headers && mode == CacheMode::Default && conditional { CacheMode::NoStore } else { mode };
        let cache = self.net.cache.clone().filter(|_| method == "GET" && !conditional && !has_header(headers, "range") && mode != CacheMode::NoStore && crate::rec::recorder().is_none());
        let mut send_headers = headers.to_vec();
        let mut stale: Option<Arc<CacheEntry>> = None;
        if let Some(c) = &cache {
            // No lock on the cache while the user is deciding. Recheck
            // stale entries too, before sending any stored validator.
            let mut found = c.lookup_request(&key, headers, mode);
            if let (Some(check), Lookup::Fresh(e) | Lookup::StaleWhileRevalidate(e) | Lookup::Revalidate(e, _)) = (check, &found) {
                if !e.peer.is_some_and(|peer| peer.still_describes(url)) {
                    found = Lookup::Miss;
                } else if e.peer.is_some_and(|peer| crate::transport::asks_for_nobody(url, peer, check)) {
                    return Err(FetchError::Other(NOBODY.into()));
                } else if !check.permits_peer(e.peer) {
                    return Err(FetchError::Other(DENIED.into()));
                }
            }
            match found {
                Lookup::Fresh(e) => {
                    self.net.client.stats.cache_hits.fetch_add(1, Ordering::Relaxed);
                    if debug_net() {
                        eprintln!("[net] cache hit {key}");
                    }
                    return Ok(hop_from_entry(&e));
                }
                Lookup::StaleWhileRevalidate(e) if allow_swr => {
                    self.net.client.stats.cache_hits.fetch_add(1, Ordering::Relaxed);
                    self.revalidate_in_background(url, headers, priority, signed_in, check.cloned().map(Check::quiet));
                    return Ok(hop_from_entry(&e));
                }
                Lookup::StaleWhileRevalidate(e) => {
                    send_headers.extend(wire_validators(e.validators()));
                    stale = Some(e);
                }
                Lookup::Revalidate(e, validators) => {
                    send_headers.extend(wire_validators(validators));
                    stale = Some(e);
                }
                Lookup::Miss => {
                    if mode == CacheMode::OnlyIfCached {
                        return Err(FetchError::Other("only-if-cached: not in cache".into()));
                    }
                    self.net.client.stats.cache_misses.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        if fetch_cache_headers {
            match mode {
                CacheMode::NoCache if !has_header(&send_headers, "cache-control") => {
                    send_headers.push(("cache-control".into(), "max-age=0".into()));
                }
                CacheMode::NoStore | CacheMode::Reload => {
                    for name in ["pragma", "cache-control"] {
                        if !has_header(&send_headers, name) {
                            send_headers.push((name.into(), "no-cache".into()));
                        }
                    }
                }
                _ => {}
            }
        }
        let t_req = cache::now_secs();
        let wire = WireRequest { method, url, headers: &send_headers, body: body.map(|b| b.data.as_slice()), priority, incremental, read_timeout: long_idle.then_some(self.idle_timeout.max(self.timeout)), cancel };
        let t0 = std::time::Instant::now();
        let resp = self.send_through_proxy(&wire, cancellable, asker, check)?;
        let t_resp = cache::now_secs();
        let live = Some(resp.headers.iter().find(|(k, _)| k == "strict-transport-security").map(|(_, v)| v.clone()).unwrap_or_default());
        if debug_net() {
            eprintln!("[net] {} {} {} -> {} in {:?}", resp.protocol, method, url, resp.status, t0.elapsed());
        }
        if let (Some(c), Some(entry), 304) = (&cache, &stale, resp.status) {
            // A 304 must never relabel a stored local body as public, or
            // supply public headers for a local document after rebinding.
            if let Some(check) = check {
                if !check.clone().quiet().permits_peer(entry.peer) || entry.peer.map(Peer::space) != resp.peer.map(Peer::space) {
                    c.invalidate(&key);
                    return Err(FetchError::Other(DENIED.into()));
                }
            }
            self.net.client.stats.cache_revalidated.fetch_add(1, Ordering::Relaxed);
            let mut b = resp.body;
            let _ = std::io::copy(&mut b, &mut std::io::sink());
            let fresh = c.freshen_request(entry, &resp.headers, t_req, t_resp);
            // The stored response never keeps Set-Cookie, but the 304
            // itself may set cookies: they apply like any response's.
            let mut hop = hop_from_entry(&fresh);
            hop.headers.retain(|(k, _)| k != "set-cookie");
            hop.headers.extend(resp.headers.iter().filter(|(k, _)| k == "set-cookie").cloned());
            hop.live = live;
            return Ok(hop);
        }
        // Unsafe methods invalidate stored responses for the URL.
        if !matches!(method, "GET" | "HEAD" | "OPTIONS" | "TRACE") && resp.status < 400 {
            if let Some(c) = &self.net.cache {
                c.invalidate(&key);
                for h in ["location", "content-location"] {
                    if let Some(u) = resp.headers.iter().find(|(k, _)| k == h).and_then(|(_, v)| url.join(native_response_value(v).trim())) {
                        if u.origin() == url.origin() {
                            c.invalidate(&u.without_fragment().to_string());
                        }
                    }
                }
            }
        }
        let encoded = !crate::coding::content_codings(&resp.headers).is_empty();
        let content_length = if encoded { None } else { resp.headers.iter().find(|(k, _)| k == "content-length").and_then(|(_, v)| v.trim_matches([' ', '\t']).parse::<u64>().ok()) };
        let h1_framing = resp.h1_framing.filter(|_| !encoded);
        let decoded = if method == "HEAD" { resp.body } else { decode_content(&resp.headers, resp.body).map_err(|e| FetchError::Io(e.to_string()))? };
        let body: Box<dyn Read + Send> = match &cache {
            // What the user's password opened is not kept: the cache answers
            // other sites too, and would write the password down for `Vary`.
            Some(c) if !signed_in && cache::storable_request(method, resp.status, headers, &resp.headers) => Box::new(CacheTee {
                peer: resp.peer,
                inner: decoded,
                buf: Some(Vec::new()),
                cache: c.clone(),
                key,
                status: resp.status,
                req_headers: headers.to_vec(),
                resp_headers: resp.headers.clone(),
                times: (t_req, t_resp),
            }),
            _ => decoded,
        };
        // Test tool (`RH_NET_RECORD`): store the decoded body once it was read.
        let body: Box<dyn Read + Send> = match crate::rec::recorder() {
            Some(store) => Box::new(crate::rec::RecordTee::new(body, store, method, &url.without_fragment().to_string(), resp.status, &resp.reason, &resp.headers)),
            None => body,
        };
        Ok(Hop { peer: resp.peer, status: resp.status, reason: Some(resp.reason), headers: resp.headers, body, content_length, h1_framing, body_abort: resp.body_abort, live })
    }

    fn revalidate_in_background(&self, url: &Url, headers: &[(String, RequestHeaderValue)], priority: Priority, signed_in: bool, check: Option<Check>) {
        let key = url.without_fragment().to_string();
        if !self.net.revalidating.lock().unwrap().insert(key.clone()) {
            return;
        }
        let me = self.clone();
        let url = url.clone();
        let headers = headers.to_vec();
        std::thread::spawn(move || {
            if let Ok(mut h) = me.hop("GET", &url, &headers, None, priority.min(Priority::Low), false, CacheMode::Default, false, false, false, false, None, None, signed_in, check.as_ref()) {
                let _ = std::io::copy(&mut h.body, &mut std::io::sink());
            }
            me.net.revalidating.lock().unwrap().remove(&key);
        });
    }

    /// Whether `req` loads the page of a tab.
    fn is_page(&self, req: &Request) -> bool {
        !self.framed && req.dest == Destination::Document && req.mode.is_none_or(|m| m == RequestMode::Navigate)
    }

    /// Whether a request of `client` to `url` stays within the site of the
    /// page the user is on. What the browser remembers of a host is neither
    /// used nor changed by others: it could tell them who the user is.
    fn same_party(&self, client: &Initiator, url: &Url) -> bool {
        let site = crate::url::site_of(&url.host);
        let same = |page: &Url| crate::url::site_of(&page.host) == site;
        match (&self.top_page, client.creator()) {
            (Some(top), from) => same(top) && from.is_none_or(same),
            (None, Some(from)) => same(from),
            (None, None) => *client == Initiator::Browser,
        }
    }

    /// The secure address for `url` when its host asked for no other (RFC 6797).
    fn strict_transport(&self, req: &Request, url: &Url) -> Option<Url> {
        if let Some(secure) = crate::hsts::upgrade_by_domain(url) {
            return Some(secure);
        }
        let secure = self.hsts.upgrade(url)?;
        (self.is_page(req) || self.same_party(req.client(), url)).then_some(secure)
    }

    /// The same for a WebSocket, or a connection made ahead of requests.
    pub(crate) fn strict_socket(&self, url: &Url, client: &Initiator) -> Option<Url> {
        crate::hsts::upgrade_by_domain(url).or_else(|| self.hsts.upgrade(url).filter(|_| self.same_party(client, url)))
    }

    /// The site (with its scheme) whose passwords a request may use and ask
    /// for: its own, when the page of the tab and the client are of that site
    /// too, by the rule that cookies have. None: another site is involved, or
    /// a document of an opaque origin.
    pub(crate) fn login_partition(&self, client: &Initiator, url: &Url, top_level: bool) -> Option<String> {
        let own = crate::url::site_key(url);
        let same = |page: &Url| crate::url::site_key(page) == own;
        let within = top_level || self.top_page.as_ref().is_none_or(same) && client.client_url().as_ref().is_none_or(same);
        within.then_some(own)
    }

    /// Send a request; when a proxy is in the way and asks who we are, answer
    /// it. The user is asked for a navigation (`asker`) only.
    fn send_through_proxy(&self, wire: &WireRequest, cancellable: bool, asker: Option<&Request>, check: Option<&Check>) -> Result<crate::client::WireResponse, FetchError> {
        let mut bad: Option<Credentials> = None;
        for attempt in 0..=MAX_QUESTIONS {
            let result = self.net.client.send_inner(wire, self.timeout, cancellable, check);
            // (Only a proxy may ask this. Its question about a plain request
            // looks like an answer of the server.)
            let headers = match &result {
                Err(ClientError::ProxyAuth(headers)) => headers,
                Ok(response) if response.status == 407 && wire.url.scheme == "http" => &response.headers,
                _ => return Ok(result?),
            };
            let Some(proxy) = crate::transport::proxy_for(&wire.url.scheme, &wire.url.host) else { return Ok(result?) };
            let (Some(challenge), Some(place)) = (Challenge::best(headers, "proxy-authenticate"), proxy.url()) else { return Ok(result?) };
            let space = Space { partition: String::new(), origin: place.origin(), realm: challenge.realm.clone() };
            let logins = &self.net.client.transport.proxy_logins;
            let used = logins.ahead("", &place, "", "").filter(|sent| sent.realm == space.realm).map(|sent| sent.credentials);
            // (The first time it may be known only since this was sent.)
            let renew = attempt == 0 || challenge.stale;
            // (Given for Digest, it does not go readable to whoever asks for
            // Basic: that is another question to the user.)
            let usable = logins.find(&space, challenge.is_digest(), None, None).is_some();
            let who = match (used, proxy.auth.as_deref().and_then(Credentials::of_basic)) {
                (Some(_), _) if !usable => None,
                (Some(used), _) if renew => Some(used),
                // From a plain request this may be the server's own 407: a part
                // of a page, which asks nobody, does not undo the login.
                (Some(_), _) if asker.is_none() && result.is_ok() => return Ok(result?),
                (Some(used), _) => {
                    logins.reject(&space, &used);
                    bad = Some(used);
                    None
                }
                // The environment's, for a proxy that wants Digest.
                (None, Some(given)) if bad.is_none() && challenge.is_digest() => Some(given),
                (None, given) => {
                    bad = bad.or(given);
                    None
                }
            };
            let question = AuthQuestion {
                host: format!("{}:{}", proxy.host, proxy.port),
                proxy: true,
                encrypted: crate::cookies::is_loopback_host(&proxy.host),
                again: bad.is_some(),
                navigation: true,
                by_user: asker.is_some_and(|req| *req.client() == Initiator::Browser || req.user_activation),
            };
            let prompt = self.auth_prompt.as_deref().filter(|_| asker.is_some() && attempt < MAX_QUESTIONS).map(|prompt| (prompt, &question));
            let gave_up = || wire.cancel.is_some_and(crate::client::CancelToken::is_cancelled);
            if gave_up() { return Err(FetchError::Other("request cancelled".into())); }
            let Some(who) = who.or_else(|| logins.find(&space, challenge.is_digest(), bad.as_ref(), prompt)) else { return Ok(result?) };
            if gave_up() { return Err(FetchError::Other("request cancelled".into())); }
            drop(result);
            // (The target is another one each time: only the store counts.)
            logins.answer(&space, &place, &challenge, who, "", "");
        }
        Err(FetchError::Io(crate::transport::PROXY_ASKS.into()))
    }

    /// CORS preflight for a non-simple cross-origin request.
    fn preflight(
        &self,
        req: &Request,
        method: &str,
        url: &Url,
        origin: &str,
        unsafe_headers: &[String],
        referer: Option<&str>,
        check: Option<&Check>,
    ) -> Result<(), FetchError> {
        let include_creds = req.credentials == CredentialsMode::Include;
        if let Some(p) = self.net.preflight.get(origin, url, include_creds) {
            if p.allows(method, unsafe_headers, include_creds).is_ok() {
                return Ok(());
            }
        }
        let mut h: Vec<(String, RequestHeaderValue)> = vec![
            ("Accept".into(), "*/*".into()),
            ("Access-Control-Request-Method".into(), method.into()),
        ];
        if !unsafe_headers.is_empty() {
            h.push(("Access-Control-Request-Headers".into(), unsafe_headers.join(",").into()));
        }
        h.push(("Origin".into(), origin.into()));
        h.push(("User-Agent".into(), self.user_agent.clone().into()));
        if sends_fetch_metadata(url) {
            h.push(("Sec-Fetch-Mode".into(), "cors".into()));
            h.push(("Sec-Fetch-Site".into(), worse_site(req.navigation_redirect.as_ref().map(|context| context.site).unwrap_or("none"), fetch_site(req.client(), url)).into()));
            h.push(("Sec-Fetch-Dest".into(), "empty".into()));
        }
        // Preflight shares the current hop's already-filtered referrer. Never
        // reconstruct it from the original request after an earlier redirect.
        if let Some(r) = referer {
            h.push(("Referer".into(), r.into()));
        }
        h.push(("Accept-Encoding".into(), "gzip, deflate, br, zstd".into()));
        h.push(("Accept-Language".into(), self.accept_language.clone().into()));
        let cancel = req.cancel.as_ref();
        let mut hop = self.hop("OPTIONS", url, &h, None, Priority::Highest, false, CacheMode::NoStore, false, cancel.is_some(), false, false, cancel, None, false, check)?;
        // The caller still awaits the actual request's head during preflight.
        let _drain = cancel.zip(hop.body_abort.take()).map(|(token, abort)| token.on_cancel(move || abort.cancel()));
        let _ = std::io::copy(&mut hop.body, &mut std::io::sink());
        if cancel.is_some_and(crate::client::CancelToken::is_cancelled) { return Err(FetchError::Other("request cancelled".into())); }
        let r = cors::check_preflight(hop.status, &hop.headers, origin, include_creds, method, unsafe_headers).map_err(FetchError::Cors)?;
        self.net.preflight.put(origin, url, include_creds, r);
        Ok(())
    }

    /// Only the cancellable Fetch API transport drains an opaque body. Never
    /// hand a reader of its bytes to a synchronous caller such as request_stream.
    fn run(&self, req: &Request, cancellable: bool) -> Result<Outcome, FetchError> {
        let mut out = self.run_for_orb(req, cancellable)?;
        if out.kind == ResponseType::OpaqueRedirect || (out.kind == ResponseType::Opaque && !(cancellable && out.body_abort.is_some())) {
            out.body = Box::new(std::io::empty());
        }
        Ok(out)
    }

    /// The redirect loop with cookies, referrer policy, Sec-Fetch-* and
    /// (for `req.mode = Some(..)`) the Fetch standard's CORS rules. Preserve
    /// the actual opaque body until ORB can inspect it, here or in the broker.
    fn run_for_orb(&self, req: &Request, cancellable: bool) -> Result<Outcome, FetchError> {
        let mut out = self.run_hops(req, cancellable)?;
        if matches!(out.kind, ResponseType::Opaque | ResponseType::OpaqueRedirect) {
            out.content_length = None;
        }
        if self.orb && self.network_broker.is_none() {
            let (status, headers) = match &out.raw_head {
                Some((s, h)) => (*s, h.as_slice()),
                None => (out.status, out.headers.as_slice()),
            };
            let meta = crate::orb::Meta { mode: req.mode, dest: req.dest, client: req.client(), url_list: &out.url_list, status, headers };
            match self.net.orb_media.gate((), req, &meta, out.body) {
                Ok(passed) => out.body = passed.body,
                Err(crate::orb::GateError::Blocked(why)) => return Err(FetchError::Other(format!("blocked by ORB: {why}"))),
                Err(crate::orb::GateError::Read(e)) => return Err(FetchError::Io(e.to_string())),
            }
        }
        Ok(out)
    }

    /// `run` without Opaque Response Blocking.
    fn run_hops(&self, req: &Request, cancellable: bool) -> Result<Outcome, FetchError> {
        if let Some(broker) = &self.network_broker {
            let r = broker.run(req, cancellable, req.redirect_check.as_ref())?;
            return Ok(Outcome {
                peer: r.peer,
                url: r.url,
                status: r.status,
                reason: r.reason,
                headers: r.headers,
                body: r.body,
                content_length: r.content_length,
                h1_framing: None,
                kind: r.kind,
                url_list: r.url_list,
                opaque: r.opaque,
                hop_timing_allow: Vec::new(),
                body_abort: if cancellable { r.abort.map(BodyAbort::new) } else { None },
                raw_head: r.raw_head,
            });
        }
        if self.block_trackers && crate::blocker::should_block(req) {
            self.blocked_requests.fetch_add(1, Ordering::Relaxed);
            return Err(FetchError::Blocked(req.url.host.clone()));
        }
        // Redirect bodies may have to be abandoned while the caller still
        // awaits the final head, even for a buffered request.
        let cancellable = cancellable || req.cancel.is_some();
        let api = req.mode.is_some_and(|m| m != RequestMode::Navigate) && !cors_disabled();
        let mode = req.mode.unwrap_or(RequestMode::Navigate);
        let client = req.client();
        let client_origin: Option<Url> = client.client_url();
        let origin_str = client.origin();
        let priority = req.effective_priority();
        let incremental = req.dest == Destination::Image || req.dest.is_navigation();
        let mut method = if api { req.method.clone() } else { req.method.to_ascii_uppercase() };
        let mut url = req.url.without_fragment();
        let mut login = req.login.clone();
        let mut body = req.body.clone();
        let mut policy = req.referrer_policy;
        // Referrer state is destructive across redirects. Keep it separate
        // from the original initiator used for Origin, Fetch Metadata and cookies.
        let mut referrer_source = req.referer.clone();
        let mut url_list = vec![url.clone()];
        let mut hop_timing_allow = Vec::new();
        let mut tainting = ResponseType::Basic;
        let mut tainted_origin = matches!(client, Initiator::Opaque(_));
        let mut site = fetch_site(client, &url);
        if let Some(context) = &req.navigation_redirect { site = worse_site(context.site, site); }
        let top_level = req.dest == Destination::Document && req.mode.is_none_or(|m| m == RequestMode::Navigate);
        let mut cookie_ctx = CookieContext::new(client, &url, top_level, &method);
        if let Some(context) = &req.navigation_redirect { cookie_ctx.same_site_chain &= context.same_site_chain; }
        let mut author_headers: Vec<_> = req.headers.iter().filter(|(name, value)| {
            crate::headers::valid_wire_header(name, value.as_bytes())
                && !(req.mode.is_some() && cors::is_forbidden_request_header(name))
        }).cloned().collect();
        let mut redirect_headers = RedirectHeaders::default();
        let secure_client = client.is_secure();
        let page = self.is_page(req);
        let (main, passed_on) = (page && req.main_navigation, page && req.mode == Some(RequestMode::Navigate));
        let mut network = self.local_network.as_ref().map(|n| match req.cancel.as_ref() {
            cancel if main => n.main_navigation(cancel),
            cancel if passed_on => n.passed_on(client, &url, req.network_redirect.is_some(), cancel),
            cancel => n.request(client, page, cancel),
        });
        let mut network_redirect = req.network_redirect.clone();
        if let (Some(check), Some(from)) = (&mut network, &network_redirect) {
            check.redirected(from, None);
        }
        // At most 20 redirects are followed: the 21st response is returned or fails.
        for _hop in 0..=20 {
            if url.port.is_some_and(crate::url::is_bad_port) {
                return Err(FetchError::Other("Restricted network port".into()));
            }
            let mixed = secure_client && req.dest != Destination::Document && !crate::cookies::is_secure_url(&url);
            let target = req.target_address_space.filter(|s| *s != AddressSpace::Public);
            let exception = if mixed {
                network.as_ref().and_then(|c| c.mixed_target(&url, target))
            } else {
                None
            };
            let check = network.clone().map(|c| c.expecting(target.or(exception)));
            if mixed && exception.is_none() {
                mixed_content(&mut url, req.dest)?;
                if let Some(last) = url_list.last_mut() {
                    *last = url.clone();
                }
            }
            let referer = referrer_source.as_ref().and_then(|r| cors::referrer_for(r, &url, policy));
            referrer_source = referer.as_deref().and_then(Url::parse_absolute);
            // Fetch puts this after mixed content and the referrer: neither
            // gains from what the browser remembers of the host.
            if let Some(secure) = self.strict_transport(req, &url) {
                site = worse_site(site, fetch_site(client, &secure));
                cookie_ctx.same_site_chain &= cookie_ctx.is_same_site(&secure);
                // (The same host: what was meant for it still is.)
                if let Some((origin, _)) = login.as_mut().filter(|(origin, _)| *origin == url.origin()) { *origin = secure.origin(); }
                url = secure;
                if let Some(last) = url_list.last_mut() {
                    *last = url.clone();
                }
                // Another site for the browser, as if the server had sent the
                // navigation there.
                if let Some(handoff) = &req.redirect_handoff {
                    let mut request = req.clone();
                    request.method = method.clone();
                    request.url = url.clone();
                    request.url.fragment = req.url.fragment.clone();
                    request.login = login.clone();
                    request.body = body.clone();
                    request.headers = author_headers.clone();
                    request.referer = referrer_source.clone();
                    request.referrer_policy = policy;
                    request.network_redirect = network_redirect.clone();
                    request.navigation_redirect = Some(NavigationRedirectContext { site, same_site_chain: cookie_ctx.same_site_chain });
                    request.redirect_check = None;
                    request.redirect_handoff = None;
                    // The next owner supplies its own cancellation.
                    request.cancel = None;
                    if (handoff.0)(&RedirectNext { status: 307, request }) {
                        return Err(FetchError::Other(REDIRECT_HANDED_OFF.into()));
                    }
                }
            }
            // Every hop, before the cache, cookies or the network.
            if let Some(access) = self.net.access() {
                access.check_url(&url).map_err(FetchError::Other)?;
            }
            let same_origin = origin_str.as_ref().map(|o| *o == url.origin()).unwrap_or(true);
            if api {
                if tainting == ResponseType::Basic && same_origin && !tainted_origin {
                    // basic
                } else {
                    match mode {
                        RequestMode::SameOrigin => return Err(FetchError::Cors(format!("{url} is cross-origin and the request mode is same-origin"))),
                        RequestMode::NoCors => {
                            if req.redirect != RedirectMode::Follow {
                                return Err(FetchError::Cors("no-cors requests must follow redirects".into()));
                            }
                            if !cors::is_simple_method(&method) {
                                return Err(FetchError::Cors(format!("method {method} is not allowed in no-cors mode")));
                            }
                            tainting = ResponseType::Opaque;
                        }
                        _ => tainting = ResponseType::Cors,
                    }
                }
            }
            let include_creds = match (api, req.credentials) {
                // Loads that are not fetch() calls send credentials unless
                // the request says `omit`, or `same-origin` and this hop is not.
                (false, CredentialsMode::SameOrigin) => same_origin,
                (false, CredentialsMode::Omit) => false,
                (false, CredentialsMode::Include) => true,
                (true, CredentialsMode::Include) => true,
                (true, CredentialsMode::SameOrigin) => tainting == ResponseType::Basic,
                (true, CredentialsMode::Omit) => false,
            };
            let origin_value = if tainted_origin { "null".to_string() } else { origin_str.clone().unwrap_or_else(|| "null".into()) };
            if tainting == ResponseType::Cors {
                let mut probe = author_headers.clone();
                if let Some(b) = body.as_ref().filter(|b| !b.content_type.is_empty()) {
                    probe.push(("content-type".into(), b.content_type.clone().into()));
                }
                let unsafe_headers = cors::unsafe_header_names(probe.iter().map(|(name, value)| (name.as_str(), value.as_bytes())));
                if !cors::is_simple_method(&method) || !unsafe_headers.is_empty() {
                    self.preflight(req, &method, &url, &origin_value, &unsafe_headers, referer.as_deref(), check.as_ref())?;
                }
            }
            // Origin header: CORS requests, and unsafe methods.
            let origin_header = if client_origin.is_none() {
                None
            } else if tainting == ResponseType::Cors {
                Some(origin_value.clone())
            } else if !matches!(method.as_str(), "GET" | "HEAD") && (api || req.dest.is_navigation() || req.dest == Destination::Empty) {
                Some(if tainted_origin { "null".into() } else { cors::origin_for_unsafe_request(client_origin.as_ref().unwrap(), &url, policy) })
            } else if !api && req.dest == Destination::Font && !same_origin {
                // Fonts are CORS requests in browsers.
                Some(origin_value.clone())
            } else {
                None
            };
            let metadata_site = sends_fetch_metadata(&url).then_some(site);
            // A navigation tells its document what this hop sent.
            let sent_referrer = (req.mode.is_none() && req.dest.is_navigation()).then(|| referer.clone().unwrap_or_default());
            // Who the request says it is belongs to the page when it set the
            // header itself; else to the browser.
            let own_header = |headers: &[(String, RequestHeaderValue)]| has_header(headers, "authorization");
            let mut sign_in = (include_creds && !own_header(&author_headers) && !has_header(&self.headers, "authorization"))
                .then(|| SignIn::new(self, req, &url, &method, tainting == ResponseType::Cors, login.as_ref()));
            let mut cache_mode = req.cache;
            let mut hop = loop {
                let cookie = if include_creds {
                    self.cookie_header(&url, &cookie_ctx)
                } else {
                    None
                };
                let mut headers = self.build_headers(req, &redirect_headers, metadata_site, origin_header.clone(), referer.clone(), body.as_ref(), cookie, include_creds);
                if let Some(header) = sign_in.as_ref().and_then(SignIn::header) {
                    headers.push(("Authorization".into(), header.into()));
                }
                let asker = self.is_page(req).then_some(req);
                let signed_in = sign_in.as_ref().is_some_and(|s| s.sent.is_some());
                let mut hop = self.hop(&method, &url, &headers, body.as_ref(), priority, incremental, cache_mode, true, cancellable, req.mode.is_some(), req.mode.is_some_and(|m| m != RequestMode::Navigate), req.cancel.as_ref(), asker, signed_in, check.as_ref())?;
                if let Some(policy) = hop.live.as_deref().filter(|policy| !policy.is_empty()) {
                    if self.is_page(req) || self.same_party(client, &url) {
                        self.hsts.note(&url, policy);
                    }
                }
                if include_creds && (self.cookie_broker.is_some() || self.cookies.is_some()) {
                    let set: Vec<String> = hop.headers.iter().filter(|(k, _)| k == "set-cookie").map(|(_, v)| native_response_value(v).into_owned()).collect();
                    if !set.is_empty() {
                        self.store_cookies(&url, &cookie_ctx, &set);
                    }
                }
                if hop.status != 401 {
                    break hop;
                }
                let Some(sign_in) = sign_in.as_mut() else { break hop };
                // The caller still awaits the final head while a refusal is
                // read. Who gave the request up is asked nothing, and their
                // password goes nowhere.
                let reading = |hop: &Hop| req.cancel.as_ref().zip(hop.body_abort.clone()).map(|(token, abort)| token.on_cancel(move || abort.cancel()));
                let wanted = || match &req.cancel {
                    Some(token) if token.is_cancelled() => Err(FetchError::Other("request cancelled".into())),
                    _ => Ok(()),
                };
                // The page of the server is kept while the user thinks: it is
                // what they get when they say no.
                if sign_in.may_ask() {
                    let mut start = Vec::new();
                    let guard = reading(&hop);
                    let _ = hop.body.by_ref().take(1 << 20).read_to_end(&mut start);
                    drop(guard);
                    hop.body = Box::new(std::io::Cursor::new(start).chain(hop.body));
                }
                wanted()?;
                let again = sign_in.answer(&hop.headers);
                wanted()?;
                if !again {
                    break hop;
                }
                let guard = reading(&hop);
                let _ = read_limited(&mut hop.body, 256 * 1024);
                drop(guard);
                wanted()?;
                // A refusal the cache holds must not answer again.
                if cache_mode == CacheMode::Default && (hop.live.is_none() || cache::storable_request(&method, hop.status, &headers, &hop.headers)) {
                    cache_mode = CacheMode::Reload;
                }
            };
            if !resource_policy_allows(req, &hop.headers, &url) {
                return Err(FetchError::Other(format!("{url} blocked by its Cross-Origin-Resource-Policy")));
            }
            if tainting == ResponseType::Cors {
                cors::cors_check(&hop.headers, &origin_value, req.credentials == CredentialsMode::Include).map_err(FetchError::Cors)?;
            }
            if self.timing.is_some() {
                let values: Vec<&str> = hop.headers.iter().filter(|(k, _)| k == "timing-allow-origin").map(|(_, v)| v.as_str()).collect();
                hop_timing_allow.push((!values.is_empty()).then(|| values.join(", ")));
            }
            let is_redirect = matches!(hop.status, 301 | 302 | 303 | 307 | 308);
            let location = hop.headers.iter().find(|(k, _)| k == "location").map(|(_, v)| native_response_value(v).trim().to_string());
            // A redirect status without a Location is still an opaque redirect in manual mode.
            if is_redirect && location.is_none() && api && (!req.follow_redirects || req.redirect == RedirectMode::Manual) {
                return Ok(Outcome { peer: hop.peer, url, status: 0, reason: Some(String::new()), headers: Vec::new(), body: hop.body, content_length: hop.content_length, h1_framing: hop.h1_framing, kind: ResponseType::OpaqueRedirect, url_list, opaque: false, hop_timing_allow, body_abort: hop.body_abort, raw_head: None });
            }
            if let (true, Some(loc)) = (is_redirect, location) {
                let redirect_mode = if !req.follow_redirects { RedirectMode::Manual } else { req.redirect };
                match redirect_mode {
                    RedirectMode::Error => return Err(FetchError::Other(format!("redirect to {loc} with redirect mode 'error'"))),
                    RedirectMode::Manual => {
                        // A service worker forwarding a navigation needs the redirect target, which an opaque redirect hides.
                        let kind = if api && req.mode != Some(RequestMode::Navigate) { ResponseType::OpaqueRedirect } else { ResponseType::Basic };
                        let (status, headers) = if kind == ResponseType::OpaqueRedirect { (0, Vec::new()) } else { (hop.status, hop.headers) };
                        let reason = if kind == ResponseType::OpaqueRedirect { Some(String::new()) } else { hop.reason };
                        return Ok(Outcome { peer: hop.peer, url, status, reason, headers, body: hop.body, content_length: hop.content_length, h1_framing: hop.h1_framing, kind, url_list, opaque: false, hop_timing_allow, body_abort: hop.body_abort, raw_head: None });
                    }
                    RedirectMode::Follow => {}
                }
                if let Some(next) = url.join(&loc) {
                    if next.is_http() {
                        let cross_origin = next.origin() != url.origin();
                        if api && (!next.username.is_empty() || !next.password.is_empty())
                            && (tainting == ResponseType::Cors || mode == RequestMode::Cors && cross_origin)
                        {
                            return Err(FetchError::Cors("Redirect URL contains credentials".into()));
                        }
                        // The caller still awaits the final head during this drain.
                        let drain = req.cancel.as_ref().zip(hop.body_abort.take()).map(|(token, abort)| token.on_cancel(move || abort.cancel()));
                        let _ = read_limited(&mut hop.body, 256 * 1024);
                        drop(drain);
                        if req.cancel.as_ref().is_some_and(crate::client::CancelToken::is_cancelled) {
                            return Err(FetchError::Other("request cancelled".into()));
                        }
                        if hop.status == 303 && method != "GET" && method != "HEAD" || ((hop.status == 301 || hop.status == 302) && method == "POST") {
                            method = "GET".into();
                            body = None;
                            redirect_headers.strip_body = true;
                        }
                        redirect_headers.strip_authorization |= cross_origin;
                        if redirect_headers.strip_authorization || redirect_headers.strip_body {
                            author_headers.retain(|(name, _)| redirect_headers.keeps(name));
                        }
                        if let Some(p) = ReferrerPolicy::from_headers(&hop.headers) {
                            policy = p;
                        }
                        let mut next_full = next;
                        login = None;
                        if top_level {
                            // The process is chosen by where it really goes,
                            // and never sees a password.
                            if let Some(secure) = self.strict_transport(req, &next_full) { next_full = secure; }
                            login = Credentials::of_url(&next_full).filter(|_| self.is_page(req)).map(|login| (next_full.origin(), login));
                            next_full.username.clear();
                            next_full.password.clear();
                        }
                        let next = next_full.without_fragment();
                        if req.redirect_check.as_ref().is_some_and(|check| (check.0)(&next)) {
                            return Err(FetchError::Other(format!("redirect to {next} blocked by Content Security Policy")));
                        }
                        if let Some(refused) = req.form_action.as_ref().and_then(|form| form.refuses(&next)) {
                            return Err(FetchError::Other(refused.to_string()));
                        }
                        // Fetch §4.4 (HTTP-redirect fetch): any request
                        // redirected away from a cross-origin URL has a
                        // tainted origin (`Origin: null` from then on).
                        if cross_origin && !same_origin {
                            tainted_origin = true;
                        }
                        site = worse_site(site, fetch_site(client, &next));
                        cookie_ctx.same_site_chain = cookie_ctx.same_site_chain && cookie_ctx.is_same_site(&next);
                        cookie_ctx.safe_method = matches!(method.as_str(), "GET" | "HEAD");
                        if network.as_mut().is_some_and(|c| c.redirected(&url, hop.peer)) {
                            network_redirect = Some(url.clone());
                        }
                        if let Some(handoff) = &req.redirect_handoff {
                            let mut request = req.clone();
                            request.method = method.clone();
                            request.url = next_full;
                            request.login = login.clone();
                            if request.url.fragment.is_none() {
                                request.url.fragment = req.url.fragment.clone();
                            }
                            request.body = body.clone();
                            request.headers = author_headers.clone();
                            request.referer = referrer_source.clone();
                            request.referrer_policy = policy;
                            request.network_redirect = network_redirect.clone();
                            request.navigation_redirect = Some(NavigationRedirectContext { site, same_site_chain: cookie_ctx.same_site_chain });
                            request.redirect_check = None;
                            request.redirect_handoff = None;
                            // The next owner supplies its own cancellation.
                            request.cancel = None;
                            if (handoff.0)(&RedirectNext { status: hop.status, request }) {
                                return Err(FetchError::Other(REDIRECT_HANDED_OFF.into()));
                            }
                        }
                        url = next;
                        url_list.push(url.clone());
                        continue;
                    }
                    // An address for another program: whoever watches the
                    // redirects of a navigation may take it from here.
                    if let Some(handoff) = req.redirect_handoff.as_ref().filter(|_| req.dest.is_navigation() && next.leaves_browser()) {
                        if let Some(refused) = req.form_action.as_ref().and_then(|form| form.refuses(&next)) {
                            return Err(FetchError::Other(refused.to_string()));
                        }
                        let mut request = req.clone();
                        request.leave_browser(&url, &next);
                        if (handoff.0)(&RedirectNext { status: hop.status, request }) {
                            return Err(FetchError::Other(REDIRECT_HANDED_OFF.into()));
                        }
                    }
                }
                if api {
                    return Err(FetchError::Other("Invalid HTTP redirect URL".into()));
                }
            }
            // Fetch §4.1 (main fetch): script-like destinations refuse
            // audio/*, image/*, video/* and text/csv responses.
            if matches!(req.dest, Destination::Script | Destination::Worker | Destination::SharedWorker | Destination::AudioWorklet | Destination::PaintWorklet) && script_mime_blocked(&hop.headers) {
                return Err(FetchError::Other(format!("{url}: MIME type not allowed for scripts")));
            }
            if let Some(network) = self.local_network.as_ref().filter(|_| req.dest == Destination::Script && (200..300).contains(&hop.status) && url_list.len() == 1) {
                if req.headers.iter().any(|(name, value)| name.eq_ignore_ascii_case("service-worker") && value.as_bytes() == b"script") {
                    network.worker_script(client, &url, hop.peer);
                }
            }
            // (A redirect followed by hand is no document.)
            if let Some(network) = self.local_network.as_ref().filter(|_| req.dest.is_navigation() && !main && !passed_on && !is_redirect) {
                network.frame_delivered(&url, hop.peer);
            }
            let raw_head = (tainting == ResponseType::Opaque).then(|| (hop.status, hop.headers.clone()));
            let (status, headers, body, kind) = match tainting {
                ResponseType::Opaque => (0, Vec::new(), hop.body, ResponseType::Opaque),
                ResponseType::Cors => (hop.status, cors::filter_cors_headers(&hop.headers, req.credentials == CredentialsMode::Include), hop.body, ResponseType::Cors),
                _ if api => (hop.status, cors::filter_basic_headers(&hop.headers), hop.body, ResponseType::Basic),
                _ => (hop.status, hop.headers, hop.body, ResponseType::Basic),
            };
            let mut headers = headers;
            if let Some(referrer) = sent_referrer {
                headers.retain(|(name, _)| name != SENT_REFERRER);
                headers.push((SENT_REFERRER.into(), referrer));
            }
            let reason = if kind == ResponseType::Opaque { Some(String::new()) } else { hop.reason };
            let opaque = req.mode.is_none_or(|mode| mode == RequestMode::NoCors)
                && client.origin().is_some_and(|own| url_list.iter().any(|url| url.is_http() && url.origin() != own));
            return Ok(Outcome { peer: hop.peer, url, status, reason, headers, body, content_length: hop.content_length, h1_framing: hop.h1_framing, kind, url_list, opaque, hop_timing_allow, body_abort: hop.body_abort, raw_head });
        }
        Err(FetchError::Other("too many redirects".into()))
    }

    /// Like `fetch_many`, for subresources of a page: browser headers for
    /// `dest`, with `initiator` as referer/initiator.
    /// The same URL listed several times (a font shared by several
    /// `@font-face` rules, an image used twice…) is fetched once.
    pub fn fetch_many_for(&self, urls: &[Url], parallelism: usize, dest: Destination, initiator: Option<&Url>) -> Vec<Result<Response, FetchError>> {
        // Without a referrer nobody is named: never the user's own request.
        let client = initiator.map_or_else(Initiator::default, Initiator::of);
        self.fetch_many_with_policy(urls, parallelism, dest, initiator, &client, &|_| ReferrerPolicy::default())
    }

    /// [`Fetcher::fetch_many_for`] with the referrer policy of each URL's
    /// request (the document's, or its element's `referrerpolicy`).
    pub fn fetch_many_with_policy(&self, urls: &[Url], parallelism: usize, dest: Destination, initiator: Option<&Url>, client: &Initiator, policy: &dyn Fn(&Url) -> ReferrerPolicy) -> Vec<Result<Response, FetchError>> {
        let mut unique: Vec<&Url> = Vec::with_capacity(urls.len());
        let mut index: Vec<usize> = Vec::with_capacity(urls.len());
        let mut seen: HashMap<String, usize> = HashMap::new();
        for u in urls {
            let i = *seen.entry(u.to_string()).or_insert_with(|| {
                unique.push(u);
                unique.len() - 1
            });
            index.push(i);
        }
        let reqs: Vec<Request> = unique
            .iter()
            .map(|u| {
                let mut r = Request::get((*u).clone()).with_dest(dest).with_referrer_policy(policy(u));
                r.set_client(client.clone());
                r.referer = initiator.cloned();
                r
            })
            .collect();
        let results = self.request_many(&reqs, parallelism);
        if unique.len() == urls.len() {
            return results;
        }
        index.into_iter().map(|i| results[i].clone()).collect()
    }

    /// Perform several requests concurrently, preserving result order.
    /// Requests are started by priority (document > CSS > scripts >
    /// fonts > fetch > images); per-host connection limits and HTTP/2
    /// multiplexing are handled by the connection pool, so `parallelism`
    /// is only a lower bound on the number of workers.
    pub fn request_many(&self, reqs: &[Request], parallelism: usize) -> Vec<Result<Response, FetchError>> {
        self.many(reqs, parallelism, Self::request)
    }

    /// [`Fetcher::request_many`] with each response's URL list
    /// (see [`Fetcher::request_with_url_list`]).
    pub fn request_many_with_url_lists(&self, reqs: &[Request], parallelism: usize) -> Vec<Result<(Response, Vec<Url>), FetchError>> {
        self.many(reqs, parallelism, Self::request_with_url_list)
    }

    fn many<T: Send>(&self, reqs: &[Request], parallelism: usize, one: fn(&Self, &Request) -> Result<T, FetchError>) -> Vec<Result<T, FetchError>> {
        if reqs.is_empty() {
            return Vec::new();
        }
        let mut order: Vec<usize> = (0..reqs.len()).collect();
        order.sort_by_key(|&i| (std::cmp::Reverse(reqs[i].effective_priority()), reqs[i].dest.rank()));
        let workers = parallelism.max(1).max(reqs.len().min(24)).min(reqs.len());
        let results: Mutex<Vec<Option<Result<T, FetchError>>>> = Mutex::new((0..reqs.len()).map(|_| None).collect());
        let next = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| loop {
                    let k = next.fetch_add(1, Ordering::SeqCst);
                    if k >= order.len() {
                        break;
                    }
                    let i = order[k];
                    let r = one(self, &reqs[i]);
                    results.lock().unwrap()[i] = Some(r);
                });
            }
        });
        results
            .into_inner()
            .unwrap()
            .into_iter()
            .map(|r| r.unwrap_or_else(|| Err(FetchError::Other("not fetched".into()))))
            .collect()
    }

    /// Start a request on a background thread; the result arrives on the
    /// returned channel.
    pub fn request_async(&self, req: Request) -> std::sync::mpsc::Receiver<Result<Response, FetchError>> {
        let (tx, rx) = wake_channel(self.signal.as_ref());
        let me = self.clone();
        std::thread::spawn(move || {
            let _ = tx.send(me.request(&req));
        });
        rx
    }

    /// Fetch-API request on a background thread.
    pub fn fetch_api_async(&self, req: Request) -> std::sync::mpsc::Receiver<Result<ApiResponse, FetchError>> {
        let (tx, rx) = wake_channel(self.signal.as_ref());
        let me = self.clone();
        std::thread::spawn(move || {
            let _ = tx.send(me.fetch_api(&req));
        });
        rx
    }

    /// Expose HTTP(S) headers without waiting for the whole body.
    pub fn fetch_api_stream_async(&self, mut req: Request) -> std::sync::mpsc::Receiver<Result<ApiStreamResponse, FetchError>> {
        let (heads, result) = wake_channel(self.signal.as_ref());
        let fetcher = self.clone();
        std::thread::spawn(move || {
            if req.mode.is_none() {
                req = req.with_mode(RequestMode::Cors, CredentialsMode::SameOrigin);
            }
            let log_id = fetcher.log.as_ref().map(|log| log.begin(&req));
            let outcome = match fetcher.run_observed_with_cancel(&req, true) {
                Ok(outcome) => outcome,
                Err(error) => {
                    if let (Some(log), Some(id)) = (&fetcher.log, log_id) {
                        log.fail(id, &error.to_string());
                    }
                    let _ = heads.send(Err(error));
                    return;
                }
            };
            let Outcome { peer, url, status, headers, mut body, content_length, h1_framing, kind, url_list, body_abort, reason, opaque: _, raw_head: _, hop_timing_allow: _ } = outcome;
            let (content_type, charset) = wire_content_type(&headers);
            if let (Some(log), Some(id)) = (&fetcher.log, log_id) {
                log.finish(id, status, &content_type, content_length, None);
            }
            let has_body = req.method != "HEAD" && !matches!(status, 0 | 101 | 103 | 204 | 205 | 304);
            let head = ApiResponse {
                response: Response { url, opaque: false, status, content_type, charset, body: Vec::new(), headers, status_text: reason, from: peer.map(Peer::space) },
                kind,
                redirected: url_list.len() > 1,
                url_list,
            };
            if kind == ResponseType::Opaque {
                let state = Arc::new(BufferedBodyState::default());
                let opaque_transport = body_abort.map(|abort| ApiBodyStream {
                    source: ApiBodySource::Buffered(BufferedBodyReader { state: state.clone(), abort: Some(abort) }),
                    signal: fetcher.signal.clone(),
                });
                let draining = opaque_transport.is_some();
                if heads.send(Ok(ApiStreamResponse { head, body: None, opaque_transport })).is_ok() && draining {
                    // Finish the network transfer under the normal size and
                    // socket limits without exposing its bytes or errors.
                    let limit = (fetcher.max_body as u64).saturating_add(1);
                    let _ = std::io::copy(&mut body.take(limit), &mut std::io::sink());
                    state.body.lock().unwrap().finish(Ok(()));
                }
                return;
            }
            if has_body && content_length.is_none_or(|length| length <= crate::netlog::MAX_KEPT_BODY as u64) {
                if let (Some(log), Some(id)) = (&fetcher.log, log_id) {
                    body = log.retain_stream(id, body);
                }
            }
            let lookahead = match (has_body, h1_framing) {
                (true, Some(Framing::Length(length))) => usize::try_from(length).ok()
                    .filter(|&length| (1..=FETCH_BODY_CHUNK_BYTES.min(fetcher.max_body)).contains(&length))
                    .map(|length| (length, length)),
                (true, Some(Framing::Close)) => {
                    let capacity = FETCH_BODY_CHUNK_BYTES.min(fetcher.max_body.saturating_add(1));
                    Some((capacity, fetcher.max_body))
                }
                _ => None,
            };
            if let Some((capacity, limit)) = lookahead {
                let state = Arc::new(BufferedBodyState::default());
                let reader = BufferedBodyReader { state: state.clone(), abort: body_abort };
                let stream = ApiBodyStream { source: ApiBodySource::Buffered(reader), signal: fetcher.signal.clone() };
                if heads.send(Ok(ApiStreamResponse { head, body: Some(stream), opaque_transport: None })).is_ok() {
                    pump_buffered_body(body, state, capacity, limit);
                }
                return;
            }
            let (commands, reads) = mpsc::channel::<BodyReply>();
            let source = ApiBodySource::Demand { commands, abort: body_abort };
            if heads.send(Ok(ApiStreamResponse { head, body: has_body.then(|| ApiBodyStream { source, signal: fetcher.signal.clone() }), opaque_transport: None })).is_err() {
                return;
            }
            if !has_body {
                // Reading a bodiless response to its end lets the HTTP cache
                // store it (a 204 or 205 has nothing to deliver).
                if matches!(status, 204 | 205) {
                    let _ = body.read(&mut [0u8; 1]);
                }
                return;
            }
            let mut remaining = fetcher.max_body;
            while let Ok(reply) = reads.recv() {
                let mut chunk = vec![0; remaining.saturating_add(1).min(FETCH_BODY_CHUNK_BYTES)];
                let data = match body.read(&mut chunk) {
                    Ok(len) if len <= remaining => {
                        remaining -= len;
                        chunk.truncate(len);
                        Ok(chunk)
                    }
                    Ok(_) => Err(FetchError::TooLarge),
                    Err(error) => Err(FetchError::Io(error.to_string())),
                };
                let end = data.as_ref().map_or(true, Vec::is_empty);
                if reply.send(data).is_err() || end {
                    break;
                }
            }
        });
        result
    }

    pub fn fetch_many(&self, urls: &[Url], parallelism: usize) -> Vec<Result<Response, FetchError>> {
        let parallelism = parallelism.max(1).min(urls.len().max(1));
        let results: Mutex<Vec<Option<Result<Response, FetchError>>>> = Mutex::new((0..urls.len()).map(|_| None).collect());
        let next = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..parallelism {
                scope.spawn(|| loop {
                    let i = next.fetch_add(1, Ordering::SeqCst);
                    if i >= urls.len() {
                        break;
                    }
                    let r = self.fetch(&urls[i]);
                    results.lock().unwrap()[i] = Some(r);
                });
            }
        });
        results
            .into_inner()
            .unwrap()
            .into_iter()
            .map(|r| r.unwrap_or_else(|| Err(FetchError::Other("not fetched".into()))))
            .collect()
    }
}

/// Does the server let the page of `req` load this response, a redirect
/// included? Only loads without CORS ask. Whoever sent the request may say that
/// it checks CORS itself (a font, `metadata_mode`): that holds only for a
/// response that passes that check.
fn resource_policy_allows(req: &Request, headers: &[(String, String)], url: &Url) -> bool {
    if req.dest.is_navigation() || req.mode.is_some_and(|mode| mode != RequestMode::NoCors) || cors_disabled() {
        return true;
    }
    cors::resource_policy_allows(headers, req.client(), url)
        || req.mode.is_none() && (req.dest == Destination::Font || req.metadata_mode == Some("cors"))
            && cors::cors_check(headers, req.client().origin().as_deref().unwrap_or("null"), false).is_ok()
}

/// Opaque Response Blocking for cross-origin no-cors images: MIME types
/// that are never sniffed, and HTML, JSON or (non-SVG) XML with
/// `X-Content-Type-Options: nosniff`, are never image data.
fn orb_blocks_image(req: &Request, url: &Url, headers: &[(String, String)]) -> bool {
    if req.client().origin().is_none_or(|origin| origin == url.origin()) {
        return false;
    }
    crate::orb::blocks_image_headers(headers)
}

fn wire_content_type(headers: &[(String, String)]) -> (String, Option<String>) {
    let mut values = headers.iter().filter(|(name, _)| name.eq_ignore_ascii_case("content-type")).map(|(_, value)| value.as_str()).peekable();
    let Some(&first) = values.peek() else { return parse_content_type("") };
    // Fetch's "extract a MIME type" over every Content-Type value (the
    // last valid type wins; a charset carries over within one essence).
    // Keep the legacy type string for invalid fields, but never let a
    // discarded wildcard supply a charset that ORB did not see.
    let extracted = crate::mime::from_content_type_headers(values);
    if extracted.is_empty() {
        return (parse_content_type(&native_response_value(first)).0, None);
    }
    parse_content_type(&native_response_value(&extracted))
}

fn wire_validators(headers: Vec<(String, String)>) -> impl Iterator<Item = (String, RequestHeaderValue)> {
    headers.into_iter().filter_map(|(name, value)| {
        RequestHeaderValue::from_byte_string(&value).map(|value| (name, value))
    })
}

fn hop_from_entry(e: &CacheEntry) -> Hop {
    let len = e.body.len() as u64;
    Hop { peer: e.peer, status: e.status, reason: None, headers: e.headers.clone(), body: Box::new(std::io::Cursor::new(ArcBytes(e.body.clone()))), content_length: Some(len), h1_framing: None, body_abort: None, live: None }
}

/// `AsRef<[u8]>` over shared bytes (cache bodies are not copied).
struct ArcBytes(Arc<Vec<u8>>);

impl AsRef<[u8]> for ArcBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

fn default_mode(dest: Destination) -> &'static str {
    match dest {
        Destination::Document | Destination::Frame | Destination::IFrame => "navigate",
        Destination::Image | Destination::Style | Destination::Script | Destination::Audio | Destination::Video => "no-cors",
        Destination::Worker | Destination::SharedWorker => "same-origin",
        Destination::Font | Destination::Empty | Destination::AudioWorklet | Destination::PaintWorklet => "cors",
    }
}

fn default_accept(dest: Destination) -> &'static str {
    match dest {
        Destination::Document | Destination::Frame | Destination::IFrame => "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,*/*;q=0.8,application/signed-exchange;v=b3;q=0.7",
        Destination::Image => "image/avif,image/webp,image/apng,image/svg+xml,image/*,*/*;q=0.8",
        Destination::Style => "text/css,*/*;q=0.1",
        Destination::Script | Destination::Worker | Destination::SharedWorker | Destination::AudioWorklet | Destination::PaintWorklet | Destination::Font | Destination::Empty => "*/*",
        Destination::Audio | Destination::Video => "*/*",
    }
}

fn dest_name(dest: Destination) -> &'static str {
    if dest == Destination::Empty { "empty" } else { dest.as_str() }
}


impl crate::broker::BrokeredResponse {
    /// The `Content-Disposition` value and the content type, as the loader
    /// reads them from a streamed response (see [`StreamedResponse`]).
    pub fn disposition_and_type(&self) -> (Option<String>, String) {
        let disposition = self.headers.iter().find(|(name, _)| name == "content-disposition").map(|(_, value)| native_response_value(value).into_owned());
        (disposition, wire_content_type(&self.headers).0)
    }

    /// The same response as a [`StreamedResponse`] (what `request_stream`
    /// builds from the answer of a broker).
    pub fn into_streamed(self) -> StreamedResponse {
        let (content_type, charset) = wire_content_type(&self.headers);
        StreamedResponse { url: self.url, status: self.status, content_type, charset, headers: native_response_headers(self.headers), content_length: self.content_length, reader: self.body, status_text: self.reason, from: self.peer.map(Peer::space) }
    }
}

impl Fetcher {
    /// The browser side of [`NetworkBroker::run`]: the real redirect loop,
    /// with the outcome as plain data.
    pub(crate) fn run_for_broker(&self, req: &Request, cancellable: bool) -> Result<BrokeredResponse, FetchError> {
        let o = self.run_for_orb(req, cancellable)?;
        Ok(BrokeredResponse {
            peer: o.peer,
            url: o.url,
            status: o.status,
            reason: o.reason,
            headers: o.headers,
            content_length: o.content_length,
            kind: o.kind,
            url_list: o.url_list,
            opaque: o.opaque,
            raw_head: o.raw_head,
            body: o.body,
            abort: o.body_abort.map(|a| Box::new(move || a.cancel()) as crate::broker::AbortHandle),
        })
    }

    /// The browser side of [`NetworkBroker::read_file`].
    pub(crate) fn read_file_local(&self, url: &Url) -> Result<Response, FetchError> {
        self.fetch_file(url)
    }

    fn fetch_file(&self, url: &Url) -> Result<Response, FetchError> {
        let path = url.file_path().ok_or_else(|| FetchError::Other("invalid file URL".into()))?;
        let meta = std::fs::metadata(&path).map_err(|e| FetchError::Io(format!("{}: {e}", path.display())))?;
        if meta.is_dir() {
            let mut entries: Vec<(String, bool)> = std::fs::read_dir(&path)
                .map_err(|e| FetchError::Io(e.to_string()))?
                .filter_map(|e| e.ok())
                .map(|e| {
                    let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
                    (e.file_name().to_string_lossy().into_owned(), is_dir)
                })
                .collect();
            entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase())));
            let base = if url.path.ends_with('/') { url.path.clone() } else { format!("{}/", url.path) };
            let mut html = format!(
                "<!doctype html><html><head><meta charset=utf-8><title>Index of {0}</title></head><body><h1>Index of {0}</h1><ul>",
                html_escape(&percent_decode(&url.path))
            );
            if path.parent().is_some() && url.path != "/" {
                html.push_str("<li><a href=\"../\">../</a></li>");
            }
            for (name, is_dir) in entries {
                let suffix = if is_dir { "/" } else { "" };
                let href = format!("{}{}{}", base, percent_encode_component(&name), suffix);
                html.push_str(&format!(
                    "<li><a href=\"{}\">{}{}</a></li>",
                    html_escape(&href),
                    html_escape(&name),
                    suffix
                ));
            }
            html.push_str("</ul></body></html>");
            return Ok(Response {
                url: url.clone(),
                opaque: false,
                status: 200,
                content_type: "text/html".into(),
                charset: Some("utf-8".into()),
                body: html.into_bytes(),
                headers: Vec::new(),
                status_text: None,
                from: None,
            });
        }
        if meta.len() as usize > self.max_body {
            return Err(FetchError::TooLarge);
        }
        let body = std::fs::read(&path).map_err(|e| FetchError::Io(format!("{}: {e}", path.display())))?;
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        Ok(Response {
            url: url.clone(),
            opaque: false,
            status: 200,
            content_type: mime_for_extension(ext).into(),
            charset: None,
            body,
            headers: Vec::new(),
            status_text: None,
            from: None,
        })
    }
}

/// Fallback ad and tracker domains, used only while the filter-list engine
/// (`rabbithole_adblock`, see `blocker`) is still being built on its
/// background thread at startup.
const TRACKER_DOMAINS: &[&str] = &[
    "doubleclick.net", "googlesyndication.com", "googleadservices.com", "google-analytics.com", "googletagmanager.com",
    "googletagservices.com", "adservice.google.com", "pagead2.googlesyndication.com", "amazon-adsystem.com", "adsrvr.org",
    "criteo.com", "criteo.net", "taboola.com", "outbrain.com", "scorecardresearch.com", "quantserve.com", "quantcount.com",
    "hotjar.com", "hotjar.io", "facebook.net", "connect.facebook.net", "fuseplatform.net", "publift.com", "adnxs.com",
    "rubiconproject.com", "pubmatic.com", "openx.net", "casalemedia.com", "indexww.com", "smartadserver.com", "teads.tv",
    "yieldmo.com", "sharethrough.com", "33across.com", "moatads.com", "adsafeprotected.com", "doubleverify.com",
    "chartbeat.com", "chartbeat.net", "newrelic.com", "nr-data.net", "segment.io", "segment.com", "mixpanel.com",
    "cloudflareinsights.com", "clarity.ms", "bat.bing.com", "ads-twitter.com", "analytics.tiktok.com", "snap.licdn.com",
    "adform.net", "bidswitch.net", "media.net", "imasdk.googleapis.com", "securepubads.g.doubleclick.net", "seedtag.com",
    "richaudience.com", "permutive.com", "permutive.app", "lijit.com", "sovrn.com", "gumgum.com", "id5-sync.com",
];

/// Is `host` a known ad/tracker domain (or a subdomain of one)?
pub fn is_tracker_host(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    TRACKER_DOMAINS.iter().any(|d| host == *d || host.ends_with(&format!(".{d}")))
}

pub use crate::ua_hints::CHROME_MAJOR;

/// RabbitHole's User-Agent: Chrome's for the current OS (the reduced form
/// Chrome sends, with `Mobile` on Android) followed by a `RabbitHole/`
/// token, as Chromium-based browsers such as Edge add their own.
pub fn default_user_agent() -> &'static str {
    static UA: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        let chrome = crate::ua_hints::chrome_token();
        let version = env!("CARGO_PKG_VERSION");
        if cfg!(target_os = "android") {
            format!("Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) {chrome} Mobile Safari/537.36 RabbitHole/{version}")
        } else if cfg!(target_os = "windows") {
            format!("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) {chrome} Safari/537.36 RabbitHole/{version}")
        } else if cfg!(target_os = "macos") {
            format!("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) {chrome} Safari/537.36 RabbitHole/{version}")
        } else {
            format!("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) {chrome} Safari/537.36 RabbitHole/{version}")
        }
    });
    UA.as_str()
}

/// `Sec-CH-UA-Mobile`.
fn mobile_hint() -> &'static str {
    if cfg!(target_os = "android") { "?1" } else { "?0" }
}

fn platform_name() -> &'static str {
    if cfg!(target_os = "android") {
        "\"Android\""
    } else if cfg!(target_os = "windows") {
        "\"Windows\""
    } else if cfg!(target_os = "macos") {
        "\"macOS\""
    } else {
        "\"Linux\""
    }
}

/// Mixed Content §4: a request from a secure context to an insecure URL is
/// upgraded to `https` for images, audio and video ("upgradeable"
/// content) and blocked otherwise. Top-level navigations are not mixed
/// content.
fn mixed_content(url: &mut Url, dest: Destination) -> Result<(), FetchError> {
    *url = upgraded(url, dest).ok_or_else(|| FetchError::Other(format!("Mixed Content: insecure request to {url} blocked")))?;
    Ok(())
}

/// The address asked for instead of an insecure one, for upgradeable content:
/// there is none for a host that is an IP address.
fn upgraded(url: &Url, dest: Destination) -> Option<Url> {
    if url.scheme != "http" || crate::cookies::is_ip_host(&url.host) || !matches!(dest, Destination::Image | Destination::Audio | Destination::Video) {
        return None;
    }
    let port = url.port.filter(|port| *port != 80 && *port != 443);
    Some(Url { scheme: "https".into(), port, ..url.clone() })
}

/// The address a request of `client` for `url` will be sent to, when it is
/// upgraded: what the enforced policies of the document are asked about
/// (Fetch §4.1, main fetch). Not for a host that declares itself local: that
/// request may go as it is, with the permission.
pub fn upgraded_url(url: &Url, dest: Destination, client: &Initiator) -> Option<Url> {
    let mixed = client.is_secure() && !crate::cookies::is_secure_url(url) && !crate::local_network::declared_local(url);
    mixed.then(|| upgraded(url, dest)).flatten()
}

/// Should a response with `headers` be blocked for a script-like
/// destination because of its MIME type (Fetch §2.10)?
fn script_mime_blocked(headers: &[(String, String)]) -> bool {
    let mime = crate::mime::from_content_type_headers(headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("content-type")).map(|(_, v)| v.as_str()));
    let essence = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    essence.starts_with("audio/") || essence.starts_with("image/") || essence.starts_with("video/") || essence == "text/csv"
}

/// Fetch Metadata headers are sent only to potentially trustworthy URLs
/// (Fetch Metadata §5.1: `https`, `wss`, loopback hosts).
fn sends_fetch_metadata(url: &Url) -> bool {
    crate::cookies::is_secure_url(url)
}

/// `Sec-Fetch-Site` for a request to `url` initiated from `initiator`.
pub(crate) fn fetch_site(client: &Initiator, url: &Url) -> &'static str {
    match client {
        Initiator::Browser => "none",
        Initiator::Opaque(_) => "cross-site",
        Initiator::Page(i) if i.origin() == url.origin() => "same-origin",
        Initiator::Page(i) if i.scheme == url.scheme && site_of(&i.host) == site_of(&url.host) => "same-site",
        Initiator::Page(_) => "cross-site",
    }
}

/// The headers Chrome sends for a request of `dest` to `url`.
pub fn browser_headers(dest: Destination, method: &str, url: &Url, client: &Initiator, accept_language: &str) -> Vec<(String, String)> {
    let mut h: Vec<(String, String)> = Vec::with_capacity(12);
    let mut push = |k: &str, v: &str| h.push((k.to_string(), v.to_string()));
    let brand = crate::ua_hints::default_sec_ch_ua();
    push("sec-ch-ua", &brand);
    push("sec-ch-ua-mobile", mobile_hint());
    push("sec-ch-ua-platform", platform_name());
    let accept = default_accept(dest);
    let mode = default_mode(dest);
    if dest.is_navigation() {
        push("Upgrade-Insecure-Requests", "1");
    }
    push("Accept", accept);
    let site = fetch_site(client, url);
    if sends_fetch_metadata(url) {
        push("Sec-Fetch-Site", site);
        push("Sec-Fetch-Mode", mode);
        if dest == Destination::Document {
            push("Sec-Fetch-User", "?1");
        }
        push("Sec-Fetch-Dest", dest_name(dest));
    }
    if mode == "cors" && (site != "same-origin" || method != "GET") {
        if let Some(origin) = client.origin() {
            push("Origin", &origin);
        }
    }
    push("Accept-Encoding", "gzip, deflate, br, zstd");
    push("Accept-Language", accept_language);
    h
}

fn fetch_data(url: &Url) -> Result<Response, FetchError> {
    // Fetch §4.2.1, the data: URL processor, on the URL without its fragment.
    let mut input = url.path.clone();
    if let Some(q) = &url.query {
        input.push('?');
        input.push_str(q);
    }
    let (mime, data) = input.split_once(',').ok_or_else(|| FetchError::Other("malformed data: URL".into()))?;
    let mut mime = mime.trim_matches(|c: char| c.is_ascii_whitespace()).to_string();
    let mut body = percent_decode_bytes(data);
    if let Some(rest) = strip_base64_suffix(&mime) {
        let text: String = body.iter().map(|&b| b as char).collect();
        body = forgiving_base64_decode(&text).ok_or_else(|| FetchError::Other("invalid base64 in data: URL".into()))?;
        mime = rest.to_string();
    }
    if mime.starts_with(';') {
        mime.insert_str(0, "text/plain");
    }
    let header = crate::mime::parse_and_serialize(&mime).unwrap_or_else(|| "text/plain;charset=US-ASCII".into());
    let essence = header.split(';').next().unwrap_or("").to_string();
    let charset = crate::mime::charset(&header);
    Ok(Response { url: url.clone(), opaque: false, status: 200, content_type: essence, charset, body, headers: vec![("content-type".into(), header)], status_text: None, from: None })
}

/// `mime` without a final `;` + spaces + `base64` (ASCII case-insensitive),
/// when it has one.
fn strip_base64_suffix(mime: &str) -> Option<&str> {
    let n = mime.len();
    if n < 6 || !mime.is_char_boundary(n - 6) || !mime[n - 6..].eq_ignore_ascii_case("base64") {
        return None;
    }
    mime[..n - 6].trim_end_matches(' ').strip_suffix(';')
}

/// Forgiving-base64 decode (Infra §4.6): ASCII whitespace is ignored, up
/// to two `=` of padding when the length is a multiple of four, and any
/// other character or a length of 1 modulo 4 is a failure.
pub fn forgiving_base64_decode(input: &str) -> Option<Vec<u8>> {
    let mut data: Vec<u8> = input.bytes().filter(|b| !matches!(b, b'\t' | b'\n' | b'\x0c' | b'\r' | b' ')).collect();
    if data.len() % 4 == 0 {
        for _ in 0..2 {
            if data.last() == Some(&b'=') {
                data.pop();
            }
        }
    }
    if data.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(data.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in data {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// Percent-decode to raw bytes (no UTF-8 validation).
fn percent_decode_bytes(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

pub fn fetch(url: &Url) -> Result<Response, FetchError> {
    Fetcher::default().fetch(url)
}

pub fn fetch_many(urls: &[Url], parallelism: usize) -> Vec<Result<Response, FetchError>> {
    Fetcher::default().fetch_many(urls, parallelism)
}

#[cfg(test)]
mod local_network_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insecure_images_and_media_are_upgraded_by_host_name_only() {
        let url = |u: &str| Url::parse_absolute(u).unwrap();
        let secure = Initiator::of(&url("https://a.test/"));
        let to = |u: &str, dest, client: &Initiator| upgraded_url(&url(u), dest, client).map(|u| u.to_string());
        for dest in [Destination::Image, Destination::Audio, Destination::Video] {
            assert_eq!(to("http://b.test/x?q", dest, &secure).as_deref(), Some("https://b.test/x?q"));
            assert_eq!(to("http://b.test:8080/x", dest, &secure).as_deref(), Some("https://b.test:8080/x"));
            for same in ["https://b.test/x", "http://localhost/x", "http://127.0.0.1/x", "http://93.184.216.34/x", "http://[2001:db8::1]/x", "http://192.168.1.4/x", "http://printer.local/x"] {
                assert_eq!(to(same, dest, &secure), None, "{same}");
            }
        }
        assert_eq!(to("http://b.test/x", Destination::Script, &secure), None);
        assert_eq!(to("http://b.test/x", Destination::Image, &Initiator::of(&url("http://a.test/"))), None);
        assert_eq!(to("http://b.test/x", Destination::Image, &Initiator::Opaque(Some(url("https://a.test/")))).as_deref(), Some("https://b.test/x"));
    }

    #[test]
    fn a_navigation_back_from_another_origin_still_needs_timing_allow_origin() {
        let urls: Vec<Url> = ["http://a.test/1", "http://b.test/2", "http://a.test/3"].iter().map(|u| Url::parse_absolute(u).unwrap()).collect();
        let mut event = TimingEvent {
            request_url: urls[0].clone(), url: urls[2].clone(), url_list: urls, dest: Destination::IFrame,
            beacon: false, render_blocking: false, started: std::time::Instant::now(), response_at: std::time::Instant::now(),
            status: 200, response_type: "basic", redirected: true, content_type: String::new(), content_disposition: None,
            content_encoding: String::new(), content_length: None, hop_timing_allow: vec![Some("*".into()), Some("*".into()), None],
            cors_request: false, cors_credentials: false, cors_headers: Vec::new(),
        };
        assert!(!event.timing_allowed("http://a.test"));
        event.hop_timing_allow[2] = Some("*".into());
        assert!(event.timing_allowed("http://a.test"));
    }

    #[test]
    fn timing_allow_and_cors_checks_of_an_opaque_origin() {
        let url = Url::parse_absolute("http://a.test/x.png").unwrap();
        let mut event = TimingEvent {
            request_url: url.clone(), url: url.clone(), url_list: vec![url], dest: Destination::Image,
            beacon: false, render_blocking: false, started: std::time::Instant::now(), response_at: std::time::Instant::now(),
            status: 200, response_type: "basic", redirected: false, content_type: String::new(), content_disposition: None,
            content_encoding: String::new(), content_length: None, hop_timing_allow: vec![None],
            cors_request: false, cors_credentials: false, cors_headers: Vec::new(),
        };
        assert!(event.timing_allowed("http://a.test") && event.cors_same_origin("http://a.test"));
        // An opaque origin is same-origin with nothing and only "*" or "null" name it.
        assert!(!event.timing_allowed("null") && !event.cors_same_origin("null"));
        for (value, allowed) in [("http://a.test", false), ("x, null", true), ("*", true)] {
            event.hop_timing_allow = vec![Some(value.to_string())];
            assert_eq!(event.timing_allowed("null"), allowed, "{value}");
        }
    }

    #[test]
    fn response_tee_is_driven_by_either_branch_and_queues_for_the_slower_one() {
        let (commands, reads) = mpsc::channel();
        let body = ApiBodyStream { source: ApiBodySource::Demand { commands, abort: None }, signal: None };
        let (page, worker) = body.tee();
        let bound = Duration::from_secs(2);
        let first = page.read();
        let also_first = worker.read();
        let reply = reads.recv_timeout(bound).unwrap();
        assert!(reads.try_recv().is_err(), "only one upstream read per chunk");
        reply.send(Ok(b"one".to_vec())).unwrap();
        assert_eq!(first.recv_timeout(bound).unwrap().unwrap(), b"one");
        assert_eq!(also_first.recv_timeout(bound).unwrap().unwrap(), b"one");
        assert!(reads.try_recv().is_err(), "no read ahead or wait for EOF");
        let second = worker.read();
        reads.recv_timeout(bound).unwrap().send(Ok(b"two".to_vec())).unwrap();
        assert_eq!(second.recv_timeout(bound).unwrap().unwrap(), b"two");
        let stop = worker.read();
        reads.recv_timeout(bound).unwrap().send(Err(FetchError::TooLarge)).unwrap();
        assert!(matches!(stop.recv_timeout(bound), Ok(Err(FetchError::TooLarge))));
        assert_eq!(page.read().recv_timeout(bound).unwrap().unwrap(), b"two");
        assert!(matches!(page.read().recv_timeout(bound), Ok(Err(FetchError::TooLarge))));
        assert!(reads.try_recv().is_err());
    }

    #[test]
    fn response_tee_handles_inline_buffered_replies_and_cloning_after_eof() {
        let state = Arc::new(BufferedBodyState::default());
        state.body.lock().unwrap().enqueue(b"payload");
        state.body.lock().unwrap().finish(Ok(()));
        let reader = BufferedBodyReader { state, abort: None };
        let (page, worker) = ApiBodyStream { source: ApiBodySource::Buffered(reader), signal: None }.tee();
        let bound = Duration::from_secs(2);
        assert_eq!(worker.read().recv_timeout(bound).unwrap().unwrap(), b"payload");
        assert!(worker.read().recv_timeout(bound).unwrap().unwrap().is_empty());
        let (first, second) = page.tee();
        for branch in [first, second] {
            assert_eq!(branch.read().recv_timeout(bound).unwrap().unwrap(), b"payload");
            assert!(branch.read().recv_timeout(bound).unwrap().unwrap().is_empty());
        }
    }

    #[test]
    fn response_tee_cancels_the_producer_only_after_the_last_branch() {
        let (commands, reads) = mpsc::channel();
        let (cancel, aborted) = mpsc::channel();
        let abort = Some(BodyAbort::new(move || { let _ = cancel.send(()); }));
        let (page, worker) = ApiBodyStream { source: ApiBodySource::Demand { commands, abort }, signal: None }.tee();
        let bound = Duration::from_secs(2);
        let pending = page.read();
        page.cancel();
        assert!(matches!(pending.recv_timeout(bound), Err(mpsc::RecvTimeoutError::Disconnected)));
        assert!(aborted.try_recv().is_err());
        let live = worker.read();
        reads.recv_timeout(bound).unwrap().send(Ok(b"alive".to_vec())).unwrap();
        assert_eq!(live.recv_timeout(bound).unwrap().unwrap(), b"alive");
        worker.cancel();
        aborted.recv_timeout(bound).unwrap();
    }

    #[test]
    fn response_tee_shares_queued_bytes_and_drops_them_with_the_branches() {
        let (commands, reads) = mpsc::channel();
        let (page, idle) = ApiBodyStream { source: ApiBodySource::Demand { commands, abort: None }, signal: None }.tee();
        let mut clones = Vec::new();
        let mut page = page;
        for _ in 0..50 {
            let (rest, clone) = page.tee();
            page = rest;
            clones.push(clone);
        }
        let bound = Duration::from_secs(2);
        for _ in 0..8 {
            let read = page.read();
            reads.recv_timeout(bound).unwrap().send(Ok(vec![7; 1 << 20])).unwrap();
            assert_eq!(read.recv_timeout(bound).unwrap().unwrap().len(), 1 << 20);
        }
        let ApiBodySource::Tee(reader) = &idle.source else { panic!() };
        let queued: Vec<_> = reader.state.lock().unwrap().branches[reader.slot].as_ref().unwrap().available.iter().map(Arc::downgrade).collect();
        assert_eq!(queued.len(), 8);
        // One copy of each chunk, whatever the number of clones.
        assert!(queued.iter().all(|chunk| chunk.strong_count() == 51));
        drop(clones);
        assert!(queued.iter().all(|chunk| chunk.strong_count() == 1), "only the unread branch holds them");
        drop(idle);
        assert!(queued.iter().all(|chunk| chunk.strong_count() == 0), "released though the page still reads");
        let read = page.read();
        reads.recv_timeout(bound).unwrap().send(Ok(b"on".to_vec())).unwrap();
        assert_eq!(read.recv_timeout(bound).unwrap().unwrap(), b"on");
    }

    #[test]
    fn response_tee_rejects_all_pending_reads_if_the_producer_disconnects() {
        let (commands, reads) = mpsc::channel();
        let (page, worker) = ApiBodyStream { source: ApiBodySource::Demand { commands, abort: None }, signal: None }.tee();
        let pending = [page.read(), worker.read(), worker.read()];
        drop(reads);
        for result in pending {
            assert!(matches!(result.recv_timeout(Duration::from_secs(2)), Ok(Err(FetchError::Io(_)))));
        }
    }

    #[test]
    fn fetch_body_lookahead_waits_for_buffer_space() {
        struct ObservedBody {
            source: std::io::Cursor<&'static [u8]>,
            reads: mpsc::Sender<usize>,
        }

        impl Read for ObservedBody {
            fn read(&mut self, data: &mut [u8]) -> std::io::Result<usize> {
                let count = self.source.read(data)?;
                let _ = self.reads.send(count);
                Ok(count)
            }
        }

        let (reads, observed) = mpsc::channel();
        let body = ObservedBody { source: std::io::Cursor::new(b"abcdefgh"), reads };
        let state = Arc::new(BufferedBodyState::default());
        let reader = BufferedBodyReader { state: state.clone(), abort: None };
        let stream = ApiBodyStream { source: ApiBodySource::Buffered(reader), signal: None };
        let pump = std::thread::spawn(move || pump_buffered_body(Box::new(body), state, 4, 16));
        let deadline = Duration::from_secs(2);

        for expected in [b"abcd", b"efgh"] {
            assert_eq!(observed.recv_timeout(deadline).unwrap(), expected.len());
            assert_eq!(observed.recv_timeout(Duration::from_millis(100)), Err(mpsc::RecvTimeoutError::Timeout));
            let actual = stream.read().recv_timeout(deadline).unwrap().unwrap();
            assert_eq!(actual, expected.as_slice());
        }
        assert_eq!(observed.recv_timeout(deadline).unwrap(), 0);
        assert!(stream.read().recv_timeout(deadline).unwrap().unwrap().is_empty());
        pump.join().unwrap();
    }

    #[test]
    fn response_header_octets_survive_http1_and_cached_api_views() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = Url::parse_absolute(&format!("http://{}/response-headers", listener.local_addr().unwrap())).unwrap();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut reader = BufReader::new(&mut socket);
            loop {
                let mut line = Vec::new();
                assert_ne!(reader.read_until(b'\n', &mut line).unwrap(), 0);
                if line.as_slice() == b"\r\n" {
                    break;
                }
            }
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nCache-Control: max-age=600\r\nConnection: close\r\nX-Raw: x\x80x\r\nX-Utf8: x\xc3\xa9x\r\n\r\n").unwrap();
        });
        let fetcher = Fetcher::isolated();
        let request = Request::get(url).from_client(crate::Initiator::Browser);
        let native = fetcher.request(&request).unwrap();
        server.join().unwrap();
        assert_eq!(native.header("x-raw"), Some("x\u{fffd}x"));
        assert_eq!(native.header("x-utf8"), Some("xéx"));

        let xhr = fetcher.request(&request.clone().with_mode(RequestMode::Cors, CredentialsMode::SameOrigin)).unwrap();
        let fetch = fetcher.fetch_api(&request).unwrap();
        let streamed = fetcher.fetch_api_stream_async(request).recv_timeout(Duration::from_secs(2)).unwrap().unwrap();
        for response in [&xhr, &fetch.response, &streamed.head.response] {
            assert_eq!(response.header("x-raw"), Some("x\u{80}x"));
            assert_eq!(response.header("x-utf8"), Some("x\u{c3}\u{a9}x"));
        }
    }

    #[test]
    fn classic_script_encoding_only_uses_a_charset_retained_by_fetch() {
        let wildcard = ("content-type".to_string(), "*/*; charset=UTF-16".to_string());
        let (mime, charset) = wire_content_type(std::slice::from_ref(&wildcard));
        assert_eq!(mime, "*/*");
        assert_eq!(charset, None);
        assert_eq!(crate::decode_script(b"x=y", charset.as_deref(), Some("UTF-8")), "x=y");
        let fields = [
            ("Content-Type".to_string(), "text/javascript; charset=\"UTF-16BE\"".to_string()),
            ("content-type".to_string(), "text/javascript".to_string()),
            wildcard,
        ];
        let (mime, charset) = wire_content_type(&fields);
        assert_eq!(mime, "text/javascript");
        assert_eq!(charset.as_deref(), Some("utf-16be"));
    }

    #[test]
    fn classic_script_encoding_is_request_metadata_only() {
        let url = Url::parse_absolute("https://example.test/script").unwrap();
        let script = Request::get(url).with_dest(Destination::Script);
        let hinted = script.clone().with_script_encoding(Some(" utf-16 "));
        assert_eq!(hinted.script_encoding, Some("UTF-16LE"));
        let fetcher = Fetcher::default();
        let headers = |req: &Request| fetcher.build_headers(req, &RedirectHeaders::default(), None, None, None, None, None, true);
        assert_eq!(headers(&hinted), headers(&script));
        assert!(script.with_script_encoding(Some("bogus")).script_encoding.is_none());
        let image = hinted.with_dest(Destination::Image);
        assert_eq!(image.script_encoding, None);
        assert_eq!(image.with_script_encoding(Some("utf-16")).script_encoding, None);
    }

    #[test]
    fn fetch_metadata_follows_user_activation_destination_names_and_credentials() {
        let url = Url::parse_absolute("https://example.test/page").unwrap();
        let fetcher = Fetcher::default();
        let value = |req: &Request, site: &'static str, credentialed: bool, name: &str| {
            fetcher.build_headers(req, &RedirectHeaders::default(), Some(site), None, None, None, None, credentialed)
                .into_iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| String::from_utf8_lossy(v.as_bytes()).into_owned())
        };
        // A browser-started navigation carries the user flag; a script's does not unless it had activation.
        let navigation = Request::get(url.clone());
        assert_eq!(value(&navigation, "none", true, "Sec-Fetch-User").as_deref(), Some("?1"));
        let scripted = navigation.clone().with_user_activation(false);
        assert_eq!(value(&scripted, "same-origin", true, "Sec-Fetch-User"), None);
        assert_eq!(value(&scripted.clone().with_dest(Destination::IFrame).with_user_activation(true), "same-origin", true, "Sec-Fetch-User").as_deref(), Some("?1"));
        assert_eq!(value(&scripted.clone().with_dest(Destination::Image).with_user_activation(true), "same-origin", true, "Sec-Fetch-User"), None);
        // Destination and mode names for requests the enum cannot name.
        let embed = scripted.clone().with_metadata("embed", Some("navigate"));
        assert_eq!(value(&embed, "same-origin", true, "Sec-Fetch-Dest").as_deref(), Some("embed"));
        assert_eq!(value(&embed, "same-origin", true, "Sec-Fetch-Mode").as_deref(), Some("navigate"));
        let image = Request::get(url).with_dest(Destination::Image);
        assert_eq!(value(&image, "same-origin", true, "Sec-Fetch-Dest").as_deref(), Some("image"));
        // Storage access: only cross-site requests with credentials, never top-level navigations.
        assert_eq!(value(&image, "cross-site", true, "Sec-Fetch-Storage-Access").as_deref(), Some("none"));
        assert_eq!(value(&image, "cross-site", false, "Sec-Fetch-Storage-Access"), None);
        assert_eq!(value(&image, "same-site", true, "Sec-Fetch-Storage-Access"), None);
        assert_eq!(value(&scripted, "cross-site", true, "Sec-Fetch-Storage-Access"), None);
        assert_eq!(value(&scripted.with_dest(Destination::IFrame), "cross-site", true, "Sec-Fetch-Storage-Access").as_deref(), Some("none"));
    }

    #[test]
    fn request_header_octets_survive_http1_serialization() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = Url::parse_absolute(&format!("http://{}/headers", listener.local_addr().unwrap())).unwrap();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut lines = Vec::new();
            loop {
                let mut line = Vec::new();
                assert_ne!(reader.read_until(b'\n', &mut line).unwrap(), 0);
                if line.as_slice() == b"\r\n" {
                    break;
                }
                lines.push(line);
            }
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            lines
        });
        let value = RequestHeaderValue::from_byte_string("caf\u{c3}\u{a9}").unwrap();
        let request = Request::get(url).with_header("X-Native", "café")
            .with_header_bytes("Last-Event-ID", value.as_bytes().to_vec())
            .with_header_bytes("X-Raw", vec![0xe9])
            .with_header_bytes("X-Invalid", vec![b'a', 0, b'b']);
        Fetcher::default().request(&request).unwrap();
        let lines = server.join().unwrap();
        assert!(lines.iter().any(|line| line.as_slice() == b"X-Native: caf\xc3\xa9\r\n"));
        assert!(lines.iter().any(|line| line.as_slice() == b"Last-Event-ID: caf\xc3\xa9\r\n"));
        assert!(lines.iter().any(|line| line.as_slice() == b"X-Raw: \xe9\r\n"));
        assert!(!lines.iter().any(|line| line.starts_with(b"X-Invalid:")));
    }

    /// The one who watches gets a request with nothing of the one before; any
    /// other fetch ends as it did.
    #[test]
    fn a_redirect_to_another_program_is_offered_with_nothing_of_the_request() {
        use std::io::{Read, Write};

        for (dest, taken) in [(Destination::Document, true), (Destination::Document, false), (Destination::Image, true)] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = std::thread::spawn(move || {
                let (mut socket, _) = listener.accept().unwrap();
                let _ = socket.read(&mut [0u8; 4096]).unwrap();
                write!(socket, "HTTP/1.1 302 Found\r\nLocation: intent://back?code=1#Intent;scheme=someapp;end\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            });
            let page = Url::parse_absolute("https://page.test/secret").unwrap();
            let mut request = Request::get(Url::parse_absolute(&format!("http://127.0.0.1:{port}/login?token=1")).unwrap())
                .with_dest(dest).from_client(Initiator::of(&page)).with_referer(page).with_header("X-Secret", "1");
            let offered: Arc<Mutex<Vec<Request>>> = Arc::default();
            let sink = offered.clone();
            request.redirect_handoff = Some(RedirectHandoff(Arc::new(move |next| {
                sink.lock().unwrap().push(next.request.clone());
                taken
            })));
            let result = Fetcher::default().request(&request);
            server.join().unwrap();
            let offered = offered.lock().unwrap();
            let handed = matches!(&result, Err(FetchError::Other(m)) if m == REDIRECT_HANDED_OFF);
            assert_eq!((offered.len(), handed), if dest == Destination::Image { (0, false) } else { (1, taken) });
            let Some(next) = offered.first() else { continue };
            assert_eq!(next.url.to_string(), "intent://back?code=1#Intent;scheme=someapp;end");
            assert_eq!(*next.client(), Initiator::Opaque(Url::parse_absolute(&format!("http://127.0.0.1:{port}"))));
            assert!(next.referer.is_none() && next.headers.is_empty() && next.redirect_handoff.is_none());
            assert_eq!(next.navigation_redirect.as_ref().unwrap().site(), "cross-site");
        }
    }

    #[test]
    fn a_redirect_handoff_gets_the_request_the_redirect_rules_give_and_stops_the_fetch() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        for (status, method, kept_method, keeps_body) in [(301, "POST", "GET", false), (302, "POST", "GET", false), (303, "PUT", "GET", false), (307, "POST", "POST", true), (308, "POST", "POST", true), (302, "GET", "GET", false)] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = std::thread::spawn(move || {
                let (mut socket, _) = listener.accept().unwrap();
                socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut got = Vec::new();
                let mut buf = [0u8; 1024];
                loop {
                    let n = socket.read(&mut buf).unwrap();
                    got.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&got).to_ascii_lowercase();
                    if let Some(end) = text.find("\r\n\r\n") {
                        let length: usize = text.split("content-length:").nth(1).and_then(|v| v.split("\r\n").next()).and_then(|v| v.trim().parse().ok()).unwrap_or(0);
                        if got.len() >= end + 4 + length || n == 0 {
                            break;
                        }
                    }
                }
                write!(socket, "HTTP/1.1 {status} Moved\r\nLocation: http://localhost:{port}/next#part\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            });
            let mut request = Request::new(method, Url::parse(&format!("http://127.0.0.1:{port}/start")).unwrap());
            if method != "GET" {
                request.body = Some(Body { content_type: "text/plain".into(), data: b"payload".to_vec() });
            }
            let handed: Arc<Mutex<Vec<(u16, Request)>>> = Arc::default();
            let sink = handed.clone();
            request.redirect_handoff = Some(RedirectHandoff(Arc::new(move |next| {
                sink.lock().unwrap().push((next.status, next.request.clone()));
                true
            })));
            let result = Fetcher::default().request(&request);
            server.join().unwrap();
            assert!(matches!(&result, Err(FetchError::Other(m)) if m == REDIRECT_HANDED_OFF), "{status}: {result:?}");
            let handed = handed.lock().unwrap();
            assert_eq!(handed.len(), 1, "offered once, and the target was never contacted");
            let (got_status, next) = &handed[0];
            assert_eq!(*got_status, status);
            assert_eq!(next.method, kept_method, "{status} {method}");
            assert_eq!(next.body.is_some(), keeps_body, "{status} {method}");
            assert_eq!((next.url.host.as_str(), next.url.path.as_str(), next.url.fragment.as_deref()), ("localhost", "/next", Some("part")));
            assert!(next.navigation_redirect.is_some() && next.redirect_handoff.is_none());
        }
    }

    #[test]
    fn bodyless_http_headers_are_retained_until_a_redirect_rewrites_the_method() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let mut observed = Vec::new();
            for response in [
                "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                "HTTP/1.1 303 See Other\r\nLocation: /after\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            ] {
                let (mut socket, _) = listener.accept().unwrap();
                socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let (request, length) = {
                    let mut reader = BufReader::new(&mut socket);
                    let mut request = String::new();
                    let mut length: usize = 0;
                    loop {
                        let mut line = String::new();
                        assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                        if line == "\r\n" {
                            break;
                        }
                        let line = line.to_ascii_lowercase();
                        if let Some(value) = line.strip_prefix("content-length:") {
                            length = value.trim().parse().unwrap();
                        }
                        request.push_str(&line);
                    }
                    reader.read_exact(&mut vec![0; length]).unwrap();
                    (request, length)
                };
                observed.push((request, length));
                socket.write_all(response.as_bytes()).unwrap();
            }
            observed
        });
        let client = Fetcher::default();
        let url = |path| Url::parse_absolute(&format!("{origin}{path}")).unwrap();
        let get = Request::get(url("/bodyless")).from_client(crate::Initiator::Browser).with_header("content-type", "text/plain");
        client.fetch_api(&get).unwrap();
        let post = Request::post(url("/redirect"), Body { content_type: "text/plain".into(), data: b"one".to_vec() }).from_client(crate::Initiator::Browser)
            .with_header("content-language", "en");
        let reply = client.fetch_api(&post).unwrap();
        assert!(reply.redirected);
        assert_eq!(reply.response.url.path, "/after");

        let requests = server.join().unwrap();
        assert!(requests[0].0.starts_with("get /bodyless "));
        assert!(requests[0].0.contains("content-type: text/plain\r\n"));
        assert!(requests[1].0.starts_with("post /redirect "));
        assert!(requests[1].0.contains("content-language: en\r\n"));
        assert_eq!(requests[1].1, 3);
        assert!(requests[2].0.starts_with("get /after "));
        assert!(!requests[2].0.contains("content-type:"));
        assert!(!requests[2].0.contains("content-language:"));
    }

    #[test]
    fn api_fetch_stream_stores_a_bodiless_204_in_the_http_cache() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = Url::parse_absolute(&format!("http://{}/no-content", listener.local_addr().unwrap())).unwrap();
        let server = std::thread::spawn(move || {
            // One connection only: a second request would find the port closed.
            let (mut socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut reader = BufReader::new(&mut socket);
            loop {
                let mut line = Vec::new();
                assert_ne!(reader.read_until(b'\n', &mut line).unwrap(), 0);
                if line.as_slice() == b"\r\n" {
                    break;
                }
            }
            socket.write_all(b"HTTP/1.1 204 No Content\r\nCache-Control: max-age=600\r\nConnection: close\r\n\r\n").unwrap();
        });
        let fetcher = Fetcher::isolated();
        let first = fetcher.fetch_api_stream_async(Request::get(url.clone()).from_client(crate::Initiator::Browser)).recv_timeout(Duration::from_secs(2)).unwrap().unwrap();
        assert_eq!(first.head.response.status, 204);
        server.join().unwrap();
        // The fetch thread stores the response once it has read it to its
        // end; the server is gone, so only the HTTP cache can answer.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let second = loop {
            match fetcher.fetch_api_stream_async(Request::get(url.clone()).from_client(crate::Initiator::Browser)).recv_timeout(Duration::from_secs(2)) {
                Ok(Ok(r)) => break r,
                _ if std::time::Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
                other => panic!("not served from the HTTP cache: {:?}", other.map(|r| r.map(|r| r.head.response.status))),
            }
        };
        assert_eq!(second.head.response.status, 204);
    }

    #[test]
    fn api_fetch_stream_delivers_headers_and_chunks_before_eof() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        use std::sync::mpsc::channel;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (allow_chunk, wait_for_chunk) = channel();
        let deadline = Duration::from_secs(5);
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(deadline)).unwrap();
            {
                let mut reader = BufReader::new(&mut socket);
                let mut line = String::new();
                loop {
                    line.clear();
                    assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                }
            }
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 8\r\nConnection: close\r\n\r\n").unwrap();
            wait_for_chunk.recv_timeout(deadline).unwrap();
            socket.write_all(b"abcd").unwrap();
            // The client must release the transport upon cancel, while the
            // server is still holding the second half of the response.
            assert_eq!(socket.read(&mut [0]).unwrap(), 0);
        });
        let url = Url::parse_absolute(&format!("http://{addr}/body")).unwrap();
        let started = Fetcher::default().fetch_api_stream_async(Request::get(url).from_client(crate::Initiator::Browser));
        let stream = started.recv_timeout(deadline).unwrap().unwrap();
        assert_eq!(stream.head.response.status, 200);
        let body = stream.body.unwrap();
        let chunk = body.read();
        assert!(matches!(chunk.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)));
        allow_chunk.send(()).unwrap();
        assert_eq!(chunk.recv_timeout(deadline).unwrap().unwrap(), b"abcd");
        let pending = body.read();
        body.cancel();
        assert!(pending.recv_timeout(deadline).unwrap().is_err());
        server.join().unwrap();
    }

    #[test]
    fn multipart_preserves_entry_order_and_file_bytes() {
        let body = Body::multipart_entries([
            ("a\nb", MultipartValue::Text("first\rline\n")),
            ("upload", MultipartValue::File { filename: "x\n\"y", mime: "", bytes: b"\x00\n\xff" }),
            ("a\nb", MultipartValue::Text("last")),
        ]);
        let boundary = body.content_type.split_once("boundary=").unwrap().1;
        let mut expected = format!("--{boundary}\r\nContent-Disposition: form-data; name=\"a%0D%0Ab\"\r\n\r\nfirst\r\nline\r\n\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"upload\"; filename=\"x%0A%22y\"\r\nContent-Type: application/octet-stream\r\n\r\n").into_bytes();
        expected.extend_from_slice(b"\x00\n\xff");
        expected.extend_from_slice(format!("\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"a%0D%0Ab\"\r\n\r\nlast\r\n--{boundary}--\r\n").as_bytes());
        assert_eq!(body.data, expected);
    }


    #[test]
    fn base64() {
        assert_eq!(base64_decode("SGVsbG8=").unwrap(), b"Hello");
        assert_eq!(base64_decode("SGVsbG8").unwrap(), b"Hello");
        assert_eq!(base64_decode("SGVs\nbG8gd29y bGQ=").unwrap(), b"Hello world");
        assert_eq!(base64_decode("").unwrap(), b"");
        assert_eq!(base64_decode("_-8").unwrap(), base64_decode("/+8").unwrap());
        assert!(base64_decode("SGV*").is_none());
    }

    #[test]
    fn base64_quartets_and_partial_groups_handle_the_same_alphabets() {
        let raw: Vec<u8> = (0..4099).map(|i| (i * 197 + 3) as u8).collect();
        for n in (0..15).chain(4094..raw.len()) {
            let input = crate::transport::base64_encode(&raw[..n]);
            for encoded in [input.clone(), input.trim_end_matches('=').replace('+', "-").replace('/', "_")] {
                assert_eq!(base64_decode(&encoded).unwrap(), &raw[..n]);
                for split in 0..=encoded.len().min(9) {
                    let mut spaced = encoded.clone();
                    spaced.insert_str(split, " \r\n\t");
                    assert_eq!(base64_decode(&spaced).unwrap(), &raw[..n]);
                }
            }
        }
        for pos in 0..12 {
            let mut s = "AAAAAQIDBAUG".to_string();
            s.insert(pos, '!');
            assert!(base64_decode(&s).is_none());
        }
    }

    #[test]
    fn content_type_parsing() {
        assert_eq!(
            parse_content_type("Text/HTML; Charset=\"UTF-8\""),
            ("text/html".to_string(), Some("utf-8".to_string()))
        );
        assert_eq!(parse_content_type("image/png"), ("image/png".to_string(), None));
        assert_eq!(parse_content_type(""), (String::new(), None));
        // MIME Sniffing parameter parsing: quoted strings and invalid names.
        assert_eq!(parse_content_type("text/html;charset='gbk'").1.as_deref(), Some("'gbk'"));
        assert_eq!(parse_content_type("text/html;charset=\"\\g\\b\\k\"").1.as_deref(), Some("gbk"));
        assert_eq!(parse_content_type("text/html;charset=\"gbk\"x").1.as_deref(), Some("gbk"));
        assert_eq!(parse_content_type("text/html;\x0bcharset=gbk").1, None);
        assert_eq!(parse_content_type("text/html;charset= \"\x7f;charset=GBK").1.as_deref(), Some("gbk"));
    }

    #[test]
    fn orb_blocks_cross_origin_non_image_types() {
        let page = Url::parse_absolute("http://a.test/page").unwrap();
        let other = Url::parse_absolute("http://b.test/img").unwrap();
        let req = Request::get(other.clone()).with_dest(Destination::Image).with_referer(page.clone());
        let h = |ct: &str, nosniff: bool| {
            let mut h = vec![("content-type".to_string(), ct.to_string())];
            if nosniff { h.push(("x-content-type-options".into(), "nosniff".into())); }
            h
        };
        assert!(orb_blocks_image(&req, &other, &h("application/pdf", false)));
        assert!(orb_blocks_image(&req, &other, &h("text/html", true)));
        assert!(!orb_blocks_image(&req, &other, &h("text/html", false)), "sniffed");
        assert!(!orb_blocks_image(&req, &other, &h("image/svg+xml", true)));
        assert!(!orb_blocks_image(&req, &page, &h("application/pdf", true)), "same origin");
    }

    #[test]
    fn data_urls() {
        let u = Url::parse_absolute("data:text/html;charset=utf-8;base64,PGI+aGk8L2I+").unwrap();
        let r = fetch(&u).unwrap();
        assert_eq!(r.content_type, "text/html");
        assert_eq!(r.charset.as_deref(), Some("utf-8"));
        assert_eq!(r.body, b"<b>hi</b>");
        assert_eq!(r.headers, vec![("content-type".to_string(), "text/html;charset=utf-8".to_string())]);

        let u = Url::parse_absolute("data:,Hello%2C%20World%21").unwrap();
        let r = fetch(&u).unwrap();
        assert_eq!(r.content_type, "text/plain");
        assert_eq!(r.charset.as_deref(), Some("US-ASCII"));
        assert_eq!(r.body, b"Hello, World!");
        assert_eq!(r.headers[0].1, "text/plain;charset=US-ASCII");

        // Invalid types fall back to text/plain;charset=US-ASCII; the
        // base64 marker may be followed by spaces only before it.
        let r = fetch(&Url::parse_absolute("data:/,x").unwrap()).unwrap();
        assert_eq!(r.headers[0].1, "text/plain;charset=US-ASCII");
        let r = fetch(&Url::parse_absolute("data:text/plain;  BASE64,WA").unwrap()).unwrap();
        assert_eq!((r.body.as_slice(), r.headers[0].1.as_str()), (b"X".as_slice(), "text/plain"));
        let r = fetch(&Url::parse_absolute("data:;charset=x;base64,WA==").unwrap()).unwrap();
        assert_eq!((r.body.as_slice(), r.headers[0].1.as_str()), (b"X".as_slice(), "text/plain;charset=x"));
        assert!(fetch(&Url::parse_absolute("data:;base64,WA=").unwrap()).is_err());
        assert!(fetch(&Url::parse_absolute("data:;base64,W-==").unwrap()).is_err());
        assert_eq!(fetch(&Url::parse_absolute("data:,a?b").unwrap()).unwrap().body, b"a?b");

        let u = Url::parse_absolute("data:text/plain,a b").unwrap();
        assert_eq!(fetch(&u).unwrap().body, b"a b");

        let u = Url::parse_absolute("data:nocomma").unwrap();
        assert!(fetch(&u).is_err());
    }

    #[test]
    fn about_and_unsupported() {
        let r = fetch(&Url::parse_absolute("about:blank").unwrap()).unwrap();
        assert_eq!(r.content_type, "text/html");
        assert!(r.body.is_empty());
        assert!(matches!(
            fetch(&Url::parse_absolute("about:home").unwrap()),
            Err(FetchError::UnsupportedScheme(_))
        ));
        assert!(matches!(
            fetch(&Url::parse_absolute("gopher://x/").unwrap()),
            Err(FetchError::UnsupportedScheme(_))
        ));
    }

    #[test]
    fn file_urls() {
        let dir = std::env::temp_dir().join(format!("rabbithole-net-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("pa ge.html");
        std::fs::write(&file, "<p>hi</p>").unwrap();
        std::fs::create_dir_all(dir.join("sub")).unwrap();

        let u = Url::parse_absolute(&format!("file://{}/pa%20ge.html", dir.display())).unwrap();
        let r = fetch(&u).unwrap();
        assert_eq!(r.content_type, "text/html");
        assert_eq!(r.body, b"<p>hi</p>");

        let u = Url::parse_absolute(&format!("file://{}", dir.display())).unwrap();
        let r = fetch(&u).unwrap();
        assert_eq!(r.content_type, "text/html");
        let listing = String::from_utf8(r.body).unwrap();
        assert!(listing.contains("pa ge.html"), "{listing}");
        assert!(listing.contains("href=\"../\""), "{listing}");
        assert!(listing.contains("sub/"), "{listing}");
        assert!(listing.find("sub/").unwrap() < listing.find("pa ge.html").unwrap());

        let u = Url::parse_absolute(&format!("file://{}/missing.html", dir.display())).unwrap();
        assert!(matches!(fetch(&u), Err(FetchError::Io(_))));

        let many = fetch_many(
            &[
                Url::parse_absolute(&format!("file://{}/pa%20ge.html", dir.display())).unwrap(),
                Url::parse_absolute("data:,x").unwrap(),
                Url::parse_absolute("about:blank").unwrap(),
            ],
            2,
        );
        assert_eq!(many.len(), 3);
        assert_eq!(many[0].as_ref().unwrap().body, b"<p>hi</p>");
        assert_eq!(many[1].as_ref().unwrap().body, b"x");
        assert!(many[2].as_ref().unwrap().body.is_empty());

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn mime_guess() {
        assert_eq!(mime_for_extension("HTM"), "text/html");
        assert_eq!(mime_for_extension("svg"), "image/svg+xml");
        assert_eq!(mime_for_extension("bin"), "application/octet-stream");
    }

    #[test]
    fn a_picture_moved_to_https_has_a_canonical_address() {
        for (port, kept) in [("", None), (":80", None), (":443", None), (":8443", Some(8443))] {
            let moved = upgraded(&Url::parse_absolute(&format!("http://a.test{port}/x.png")).unwrap(), Destination::Image).unwrap();
            assert!(moved.is_canonical() && moved.scheme == "https" && moved.port == kept, "{moved:?}");
        }
    }

    #[test]
    fn restricted_ports_fail_before_cache_or_transport() {
        let fetcher = Fetcher::default();
        for url in ["http://127.0.0.1:0/", "https://127.0.0.1:4190/"] {
            let req = Request::get(Url::parse_absolute(url).unwrap());
            assert!(matches!(fetcher.fetch_api(&req),
                Err(FetchError::Other(message)) if message == "Restricted network port"));
        }
        assert!(!crate::url::is_bad_port(443));
        assert!(!crate::url::is_bad_port(8443));
    }

    #[test]
    fn tracker_blocking() {
        assert!(super::is_tracker_host("www.googletagmanager.com"));
        assert!(super::is_tracker_host("cdn.fuseplatform.net"));
        assert!(!super::is_tracker_host("www.wikipedia.org"));
        assert!(!super::is_tracker_host("notdoubleclick.net"));
        let f = Fetcher::default();
        // A cross-site subresource of an http(s) page: blocked (by the
        // filter lists, or the fallback list while they are being built).
        let mut req = Request::get(Url::parse_absolute("https://www.google-analytics.com/analytics.js").unwrap()).with_dest(Destination::Script);
        req.set_client(Initiator::of(&Url::parse_absolute("https://news.example/").unwrap()));
        assert!(matches!(f.request(&req), Err(FetchError::Blocked(_))));
        // Without an http(s) initiator (internal pages): not checked.
        let internal = Request::get(Url::parse_absolute("https://www.google-analytics.com/analytics.js").unwrap()).with_dest(Destination::Script);
        assert!(!crate::blocker::should_block(&internal));
    }
}
