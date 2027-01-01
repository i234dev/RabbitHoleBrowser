//! Networking: URL parsing/resolution, fetching over http(s)/file/data/about
//! and text decoding.
//!
//! The HTTP stack is our own: HTTP/2 (framing, HPACK, flow control) and
//! HTTP/1.1 over TCP or TLS (rustls or BoringSSL, ALPN `h2`/`http/1.1`), connection
//! pooling and per-host limits (`client`), an RFC 9111 HTTP cache in
//! memory and on disk (`cache`), Fetch-standard CORS / referrer policy /
//! redirect semantics for scripts (`cors`), plus WebSocket (`websocket`)
//! and EventSource (`eventsource`) clients.

pub mod access;
pub mod local_network;
pub mod url;
mod idna_table;
pub mod psl;
pub mod fetch;
pub mod coding;
pub mod charset;
pub mod encoding;
pub mod cookies;
pub mod hsts;
pub mod auth;
pub mod cache;
pub mod storage_io;
pub mod client;
pub mod cors;
pub mod csp;
pub mod reporting;
pub mod mime;
pub mod h1;
pub mod h2;
mod tls;
pub mod transport;
pub mod broker;
pub mod websocket;
pub mod eventsource;
mod headers;
pub mod ua_hints;
pub mod netlog;
pub mod robots;
pub mod blocker;
pub mod orb;
pub mod origin_mark;
pub mod wake;
mod rec;

mod initiator;
pub use initiator::Initiator;
pub use auth::{AuthPrompt, AuthQuestion, AuthStore, Credentials};
pub use hsts::HstsStore;
pub use access::{is_public_ip, local_refusal, may_load_file, AccessPolicy, LocalFiles};
pub use url::{percent_decode, percent_encode_component, site_of, site_key, Url};
pub use broker::{AbortHandle, BrokeredResponse, BrokeredSocket, LocalNetworkBroker, NetworkBroker, SocketWriter};
pub use cookies::{Cookie, CookieBroker, CookieContext, CookieJar, LocalCookieBroker};
pub use fetch::{
    base64_decode, bot_user_agent, browser_headers, cors_enforced, decode_content, default_user_agent, CHROME_MAJOR, fetch, fetch_many, form_encode, mime_for_extension, parse_content_type, sanitize_filename, ApiResponse, Body, Destination,
    FetchError, Fetcher, HeaderProfile, NetContext, NetEvent, NetObserver, PreconnectBudget, TimingEvent, TimingObserver, NavigationRedirectContext, RedirectCheck, RedirectHandoff, RedirectNext, REDIRECT_HANDED_OFF, SENT_REFERRER, Request, Response, StreamedResponse,
};
pub use cache::{platform_cache_dir, CacheMode, HttpCache};
pub use client::{CancelToken, Priority};
pub use headers::RequestHeaderValue;
pub use cors::{CredentialsMode, RedirectMode, ReferrerPolicy, RequestMode, ResponseType};
pub use websocket::{WebSocket, WsEvent, WsMessage};
pub use eventsource::{EventSource, SseEvent};
pub use netlog::{NetLog, NetLogEntry};
pub use robots::{Robots, BOT_TOKEN};
pub use charset::{decode_css, decode_script, decode_text, decode_text_with_encoding, script_encoding, sniff_meta_charset, TextStream};
