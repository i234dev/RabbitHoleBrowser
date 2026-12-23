//! Operations available to the renderer. Profile administration and the
//! choice of a durable or in-memory store stay in the browser.

use super::{Backend, CacheEntry, CacheRow, CacheStorage, WriteError};
use rabbithole_net::Url;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CacheCall {
    Names,
    Find(String),
    Open(String),
    Delete(String),
    Estimate,
    Query { id: u64, url: String, ignore_search: bool, bodies: bool },
    Replace { id: u64, revision: u64, removals: Vec<String>, puts: Vec<CacheEntry> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CacheReply {
    Denied,
    Quota,
    Storage,
    Names(Vec<String>),
    Id(Option<u64>),
    Bool(bool),
    Estimate { usage: u64, quota: u64 },
    Rows { revision: u64, rows: Vec<CacheRow> },
}

pub trait CacheBroker: Send + Sync {
    fn call(&self, origin: &str, call: CacheCall) -> CacheReply;
}

impl CacheReply {
    pub(super) fn into_error(self) -> WriteError {
        match self {
            Self::Quota => WriteError::Quota,
            Self::Storage => WriteError::Storage(std::io::Error::other("Cache Storage operation failed")),
            _ => WriteError::Identity,
        }
    }
}

impl CacheStorage {
    /// Use the browser's store, without a renderer-local fallback.
    pub fn with_broker(broker: Arc<dyn CacheBroker>) -> Self {
        Self(Backend::Remote(broker))
    }

    /// The caller must authorize the origin against the sending process's
    /// sites. Validate it again here against the rules used to reopen a
    /// profile. Cache requests may point at resources on other origins.
    pub fn serve(&self, origin: &str, call: CacheCall) -> CacheReply {
        if !matches!(&self.0, Backend::Local(_))
            || origin.len() > 4096
            || Url::parse_absolute(origin).is_none_or(|url| !crate::service_worker::trustworthy(&url) || url.origin() != origin)
        {
            return CacheReply::Denied;
        }
        let reply = match call {
            CacheCall::Names => self.names(origin).map(CacheReply::Names),
            CacheCall::Find(name) => self.find(origin, &name).map(CacheReply::Id),
            CacheCall::Open(name) => self.open_cache(origin.into(), name).map(|id| CacheReply::Id(Some(id))),
            CacheCall::Delete(name) => self.delete_cache(origin, &name).map(CacheReply::Bool),
            CacheCall::Estimate => {
                let (usage, quota) = self.estimate(origin);
                Ok(CacheReply::Estimate { usage: usage.origin_bytes as u64, quota: quota as u64 })
            }
            CacheCall::Query { id, url, ignore_search, bodies } => {
                if url.len() > MAX_URL {
                    return CacheReply::Quota;
                }
                self.query(id, origin, &url, ignore_search, bodies).map(|(revision, rows)| CacheReply::Rows { revision, rows })
            }
            CacheCall::Replace { id, revision, removals, puts } => {
                if removals.len() > 65_536 || puts.len() > 65_536 {
                    return CacheReply::Quota;
                }
                // Validate before entering the write transaction. replace()
                // checks ownership, revision and final budgets under the lock.
                let mut keys = HashSet::new();
                for entry in &puts {
                    if entry.url.len() > MAX_URL || entry.meta.len() > MAX_METADATA {
                        return CacheReply::Quota;
                    }
                    if !keys.insert(entry.key.as_str()) || !valid_entry(entry) {
                        return CacheReply::Denied;
                    }
                }
                self.replace(id, origin, revision, &removals, puts).map(CacheReply::Bool)
            }
        };
        match reply {
            Ok(reply) => reply,
            Err(WriteError::Identity) => CacheReply::Denied,
            Err(WriteError::Quota) => CacheReply::Quota,
            Err(WriteError::Storage(_)) => CacheReply::Storage,
        }
    }
}

const MAX_URL: usize = 64 * 1024;
// Metadata is decoded independently of the response body. Bound the scratch
// space needed for JSON strings and header pairs before deserializing.
const MAX_METADATA: usize = 1024 * 1024;

type Headers = Vec<(String, String)>;

// Keep this schema and field order in sync with cacheEncode in js/platform.js.
/// `meta` (the Cache API's description of a pair) with its response record
/// written by the engine, in the one encoding the broker accepts.
pub(crate) fn encode_meta(meta: &str, record: &crate::fetch::ResponseRecord) -> Option<String> {
    #[derive(Deserialize)]
    struct Described { request: Request }
    let described: Described = serde_json::from_str(meta).ok()?;
    serde_json::to_string(&Metadata {
        request: described.request,
        response: Response {
            status: record.status, status_text: record.status_text.clone(), headers: record.headers.clone(),
            url: record.url.clone(), kind: record.ty.clone(), redirected: record.redirected,
        },
    }).ok()
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Metadata {
    request: Request,
    response: Response,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Request {
    url: String,
    headers: Headers,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Response {
    status: u16,
    status_text: String,
    headers: Headers,
    url: String,
    #[serde(rename = "type")]
    kind: String,
    redirected: bool,
}

fn valid_headers(headers: &Headers) -> bool {
    headers.iter().all(|(name, value)| {
        rabbithole_net::mime::is_http_token(name) && !value.contains(['\0', '\r', '\n'])
    })
}

fn valid_entry(entry: &CacheEntry) -> bool {
    let Ok(meta) = serde_json::from_str::<Metadata>(&entry.meta) else { return false };
    let response = &meta.response;
    // key and meta already pay for the indexed URL in the existing snapshot
    // budget. Require the exact encodings the Cache API uses for matching.
    meta.request.url == entry.url
        && Url::parse_absolute(&entry.url).is_some_and(|url| url.is_http() && url.fragment.is_none())
        && valid_headers(&meta.request.headers)
        && valid_headers(&response.headers)
        && !response.headers.iter().any(|(name, value)| name.eq_ignore_ascii_case("vary") && value.split(',').any(|v| v.trim() == "*"))
        && matches!(response.status, 0 | 200..=205 | 207..=599)
        && !response.status_text.contains(['\0', '\r', '\n'])
        && matches!(response.kind.as_str(), "basic" | "cors" | "default" | "error" | "opaque" | "opaqueredirect")
        && (response.url.is_empty() || Url::parse_absolute(&response.url).is_some())
        && serde_json::to_string(&meta.request).is_ok_and(|key| key == entry.key)
        && serde_json::to_string(&meta).is_ok_and(|json| json == entry.meta)
}
