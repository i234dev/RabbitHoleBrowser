//! Network broker: the seam that lets a sandboxed renderer (no sockets, no
//! files) have every network and `file:` fetch performed by the browser
//! process.
//!
//! A [`Fetcher`] with `network_broker` set never touches its own cookies,
//! HTTP cache, connection pool, blocker or the filesystem. Its redirect
//! loop (`Fetcher::run`), `file:` reads and WebSocket connections are
//! delegated to the broker. `data:` and `about:` URLs stay local (no I/O).
//! Another process implements the trait over IPC; [`LocalNetworkBroker`] is
//! the in-process reference implementation over a real, non-brokered
//! [`Fetcher`].
//!
//! Arguments and results are plain data so they can be serialized. The
//! response body of [`NetworkBroker::run`] is a plain reader (the IPC
//! version streams it in chunks); the abort handle stops the transfer early.
//!
//! Not brokered: `Fetcher::download` (refused with a broker set: downloads
//! belong to the browser) and `blocker::download_lists` (browser only).
//! robots.txt checks and CORS preflights happen inside the broker's `run`
//! (the renderer-side robots check is itself a brokered request).

use crate::cors::ResponseType;
use crate::fetch::{FetchError, Fetcher, RedirectCheck, Request, Response};
use crate::local_network::{AddressSpace, Restrictions};
use crate::transport;
use crate::url::Url;
use std::io::{self, Read};
use std::sync::Arc;

/// Stops an in-flight body transfer (cancellable requests only).
pub type AbortHandle = Box<dyn FnOnce() + Send>;

/// A response head with a streaming body, as produced by the browser side.
pub struct BrokeredResponse {
    /// Only the browser retains the target IP, including on an early load.
    /// Renderer-side responses always carry None here.
    pub peer: Option<crate::local_network::Peer>,
    /// Final URL after redirects.
    pub url: Url,
    pub status: u16,
    /// HTTP/1 reason phrase (`None` for cached or non-HTTP responses).
    pub reason: Option<String>,
    /// All response headers (lower-cased names) of the final response.
    pub headers: Vec<(String, String)>,
    pub content_length: Option<u64>,
    pub kind: ResponseType,
    pub url_list: Vec<Url>,
    /// See [`crate::Response::opaque`].
    pub opaque: bool,
    /// The real status and headers of an opaque response (its own are empty),
    /// for Opaque Response Blocking in the browser; None from a renderer.
    pub raw_head: Option<(u16, Vec<(String, String)>)>,
    pub body: Box<dyn Read + Send>,
    /// Aborts the transfer; only meaningful when the request was cancellable.
    pub abort: Option<AbortHandle>,
}

/// The sending side of a brokered WebSocket.
pub trait SocketWriter: Send + Sync {
    /// Write raw WebSocket frame bytes (already masked by the caller).
    fn send(&self, data: &[u8]) -> io::Result<()>;
    /// Close the socket.
    fn shutdown(&self);
}

/// A WebSocket whose handshake the browser performed. The renderer keeps
/// the frame protocol: it reads raw frames from `reader` and writes raw
/// frames through `writer`.
pub struct BrokeredSocket {
    pub reader: Box<dyn Read + Send>,
    pub writer: Arc<dyn SocketWriter>,
    /// Negotiated subprotocol (may be empty).
    pub protocol: String,
    /// Negotiated extensions header (may be empty).
    pub extensions: String,
    /// `Some(server_no_context_takeover)` when permessage-deflate was
    /// negotiated.
    pub deflate: Option<bool>,
}

/// What a renderer-side [`Fetcher`] asks the browser process to do.
pub trait NetworkBroker: Send + Sync {
    /// Can an HTTP or WS local target be checked after resolution?
    fn checks_local_network(&self) -> bool { false }

    /// A frame in the same process can have stricter Permissions Policy
    /// than the top-level document. Brokers with local access implement this.
    fn restricted_network(&self, _extra: Restrictions) -> Option<Arc<dyn NetworkBroker>> { None }

    /// Ask about the bound document's permission without starting a request.
    fn network_permission(&self, _origin: &str, _space: AddressSpace) -> Option<bool> { Some(false) }

    /// The whole redirect loop (cookies, CORS, cache, blocker, Sec-Fetch
    /// headers: everything `Fetcher::run` does). `redirect_check` is the
    /// request's local redirect check; an implementation may call it for
    /// each redirect target (an IPC version calls back into the renderer).
    fn run(&self, req: &Request, cancellable: bool, redirect_check: Option<&RedirectCheck>) -> Result<BrokeredResponse, FetchError>;

    /// Read a `file:` URL (the browser decides the policy).
    fn read_file(&self, url: &Url) -> Result<Response, FetchError>;

    /// Open a WebSocket (`ws:`/`wss:` URL, already validated by the caller):
    /// handshake, cookies, Origin and blocker in the browser. `client` is
    /// the document URL. Blocks until the handshake finished; the error is
    /// the message for the script's `error` event.
    fn websocket_connect(&self, url: &Url, protocols: &[String], client: &crate::Initiator) -> Result<BrokeredSocket, String>;

    /// As above, with cancellation while the browser is waiting for a
    /// permission decision. Simple embedders need only implement the former.
    fn websocket_connect_cancellable(
        &self, url: &Url, protocols: &[String], client: &crate::Initiator, cancel: &crate::CancelToken,
    ) -> Result<BrokeredSocket, String> {
        if cancel.is_cancelled() { return Err("WebSocket closed".into()); }
        self.websocket_connect(url, protocols, client)
    }

    /// Connect ahead of the requests of a document of `client` (see
    /// [`Fetcher::preconnect`]). Only a hint: by default nothing happens.
    fn preconnect(&self, _url: &Url, _client: &crate::Initiator) {}
}

impl std::fmt::Debug for dyn NetworkBroker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("dyn NetworkBroker")
    }
}

/// A [`NetworkBroker`] that runs in this process over a real
/// (non-brokered) [`Fetcher`]: for tests and as the reference for the
/// browser side. Each call marks its thread as browser side (see
/// [`transport::browser_side`]) so it may connect after
/// [`transport::forbid_direct_network`].
pub struct LocalNetworkBroker {
    pub fetcher: Fetcher,
}

impl LocalNetworkBroker {
    /// [`NetworkBroker::preconnect`]; `hold` is dropped when it has ended, or
    /// at once if there is nothing to do.
    pub fn preconnect_holding(&self, url: &Url, client: &crate::Initiator, hold: crate::client::Hold) {
        let _browser = transport::browser_side();
        self.fetcher.preconnect_now(url, client, hold);
    }
}

impl NetworkBroker for LocalNetworkBroker {
    fn checks_local_network(&self) -> bool { self.fetcher.local_network.is_some() }

    fn restricted_network(&self, extra: Restrictions) -> Option<Arc<dyn NetworkBroker>> {
        let mut fetcher = self.fetcher.clone();
        fetcher.restrict_local_network(extra);
        Some(Arc::new(Self { fetcher }))
    }

    fn network_permission(&self, origin: &str, space: AddressSpace) -> Option<bool> {
        self.fetcher.local_network.as_ref().map_or(Some(false), |n| n.decision(origin, space))
    }

    fn run(&self, req: &Request, cancellable: bool, redirect_check: Option<&RedirectCheck>) -> Result<BrokeredResponse, FetchError> {
        let _browser = transport::browser_side();
        let mut req = req.clone();
        req.redirect_check = redirect_check.cloned();
        self.fetcher.run_for_broker(&req, cancellable)
    }

    fn read_file(&self, url: &Url) -> Result<Response, FetchError> {
        if url.scheme != "file" {
            return Err(FetchError::UnsupportedScheme(url.scheme.clone()));
        }
        let _browser = transport::browser_side();
        self.fetcher.read_file_local(url)
    }

    fn websocket_connect(&self, url: &Url, protocols: &[String], client: &crate::Initiator) -> Result<BrokeredSocket, String> {
        self.websocket_connect_cancellable(url, protocols, client, &crate::CancelToken::new())
    }

    fn websocket_connect_cancellable(
        &self, url: &Url, protocols: &[String], client: &crate::Initiator, cancel: &crate::CancelToken,
    ) -> Result<BrokeredSocket, String> {
        let _browser = transport::browser_side();
        crate::websocket::connect_raw(&self.fetcher, url, protocols, client, cancel)
    }

    fn preconnect(&self, url: &Url, client: &crate::Initiator) {
        self.preconnect_holding(url, client, Box::new(()));
    }
}
