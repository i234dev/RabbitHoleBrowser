//! Cache Storage RPC. Check limits before allocating on receive and before
//! serializing on send, including repeated references to the same body.

use super::{CacheCall, CacheReply, Decode, Encode, Reader, WireError, Writer};
use rabbithole_engine::script::{CacheEntry, CacheRow};
use std::sync::Arc;

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
use super::super::{
    policy::{MAX_ORIGIN, MAX_URL},
    transport::MAX_PAYLOAD,
};
// Keep the wire codec available on targets without a renderer process.
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
use super::super::wire::MAX_LEN as MAX_PAYLOAD;
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
const MAX_ORIGIN: usize = 4096;
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
const MAX_URL: usize = 64 * 1024;

const MAX_ITEMS: usize = 65_536;

fn text(r: &mut Reader, limit: usize) -> Result<String, WireError> {
    let n = r.len(1)?;
    if n > limit {
        return Err(WireError::Length(n as u64));
    }
    let value = std::str::from_utf8(r.take(n)?).map_err(|_| WireError::Invalid("utf-8"))?;
    Ok(value.to_owned())
}

pub(super) fn origin(r: &mut Reader) -> Result<String, WireError> {
    if r.remaining() > MAX_PAYLOAD - CALL_HEADER {
        return Err(WireError::Length(r.remaining() as u64));
    }
    text(r, MAX_ORIGIN)
}

fn body(r: &mut Reader) -> Result<Arc<[u8]>, WireError> {
    let n = r.len(1)?;
    Ok(Arc::from(r.take(n)?))
}

fn list<T: Decode>(r: &mut Reader, min_bytes: usize) -> Result<Vec<T>, WireError> {
    let n = r.len(min_bytes)?;
    if n > MAX_ITEMS {
        return Err(WireError::Length(n as u64));
    }
    let mut result = Vec::with_capacity(n.min(64));
    for _ in 0..n {
        result.push(T::decode(r)?);
    }
    Ok(result)
}

impl Encode for CacheEntry {
    fn encode(&self, w: &mut Writer) {
        self.key.encode(w);
        self.url.encode(w);
        self.meta.encode(w);
        w.byte_vec(&self.body);
    }
}

impl Decode for CacheEntry {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(Self { key: String::decode(r)?, url: text(r, MAX_URL)?, meta: String::decode(r)?, body: body(r)? })
    }
}

impl Encode for CacheRow {
    fn encode(&self, w: &mut Writer) {
        self.key.encode(w);
        self.meta.encode(w);
        self.body.is_some().encode(w);
        if let Some(bytes) = &self.body {
            w.byte_vec(bytes);
        }
    }
}

impl Decode for CacheRow {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(Self {
            key: String::decode(r)?,
            meta: String::decode(r)?,
            body: if bool::decode(r)? { Some(body(r)?) } else { None },
        })
    }
}

impl Encode for CacheCall {
    fn encode(&self, w: &mut Writer) {
        match self {
            Self::Names => w.tag(0),
            Self::Find(name) => { w.tag(1); name.encode(w); }
            Self::Open(name) => { w.tag(2); name.encode(w); }
            Self::Delete(name) => { w.tag(3); name.encode(w); }
            Self::Estimate => w.tag(4),
            Self::Query { id, url, ignore_search, bodies } => {
                w.tag(5);
                w.u64(*id);
                url.encode(w);
                ignore_search.encode(w);
                bodies.encode(w);
            }
            Self::Replace { id, revision, removals, puts } => {
                w.tag(6);
                w.u64(*id);
                w.u64(*revision);
                removals.encode(w);
                puts.encode(w);
            }
        }
    }
}

impl Decode for CacheCall {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(match r.tag()? {
            0 => Self::Names,
            1 => Self::Find(String::decode(r)?),
            2 => Self::Open(String::decode(r)?),
            3 => Self::Delete(String::decode(r)?),
            4 => Self::Estimate,
            5 => Self::Query { id: r.u64()?, url: text(r, MAX_URL)?, ignore_search: bool::decode(r)?, bodies: bool::decode(r)? },
            6 => Self::Replace { id: r.u64()?, revision: r.u64()?, removals: list(r, 8)?, puts: list(r, 4 * 8)? },
            tag => return Err(WireError::Tag("CacheCall", tag)),
        })
    }
}

impl Encode for CacheReply {
    fn encode(&self, w: &mut Writer) {
        match self {
            Self::Denied => w.tag(0),
            Self::Quota => w.tag(1),
            Self::Storage => w.tag(2),
            Self::Names(names) => { w.tag(3); names.encode(w); }
            Self::Id(id) => { w.tag(4); id.encode(w); }
            Self::Bool(value) => { w.tag(5); value.encode(w); }
            Self::Estimate { usage, quota } => { w.tag(6); w.u64(*usage); w.u64(*quota); }
            Self::Rows { revision, rows } => { w.tag(7); w.u64(*revision); rows.encode(w); }
        }
    }
}

impl Decode for CacheReply {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        if r.remaining() > MAX_PAYLOAD - REPLY_HEADER {
            return Err(WireError::Length(r.remaining() as u64));
        }
        Ok(match r.tag()? {
            0 => Self::Denied,
            1 => Self::Quota,
            2 => Self::Storage,
            3 => Self::Names(list(r, 8)?),
            4 => Self::Id(Option::<u64>::decode(r)?),
            5 => Self::Bool(bool::decode(r)?),
            6 => Self::Estimate { usage: r.u64()?, quota: r.u64()? },
            7 => Self::Rows { revision: r.u64()?, rows: list(r, 8 + 8 + 1)? },
            tag => return Err(WireError::Tag("CacheReply", tag)),
        })
    }
}

// The two outer tags and the call ID, plus tab and epoch on calls.
// Each cache operation then has its own tag. Strings, bodies and vectors
// have an eight-byte length. Count bytes without copying any data.
const CALL_HEADER: usize = 4 + 8 + 8 + 8 + 4;
const REPLY_HEADER: usize = 4 + 8 + 4;

fn list_size<T>(items: &[T], mut item_size: impl FnMut(&T) -> Option<usize>) -> Option<usize> {
    if items.len() > MAX_ITEMS {
        return None;
    }
    items.iter().try_fold(8usize, |size, item| size.checked_add(item_size(item)?))
}

fn string_size(text: &str) -> Option<usize> {
    8usize.checked_add(text.len())
}

fn call_size(origin: &str, call: &CacheCall) -> Option<usize> {
    if origin.len() > MAX_ORIGIN {
        return None;
    }
    let size = match call {
        CacheCall::Names | CacheCall::Estimate => 0,
        CacheCall::Find(name) | CacheCall::Open(name) | CacheCall::Delete(name) => string_size(name)?,
        CacheCall::Query { url, .. } => {
            if url.len() > MAX_URL {
                return None;
            }
            8 + 8 + url.len() + 2
        }
        CacheCall::Replace { removals, puts, .. } => {
            let removed = list_size(removals, |key| string_size(key))?;
            let added = list_size(puts, |entry| {
                if entry.url.len() > MAX_URL {
                    return None;
                }
                (4 * 8 + entry.url.len()).checked_add(entry.key.len())?.checked_add(entry.meta.len())?.checked_add(entry.body.len())
            })?;
            16usize.checked_add(removed)?.checked_add(added)?
        }
    };
    (CALL_HEADER + 8 + origin.len() + 4).checked_add(size)
}

fn reply_size(reply: &CacheReply) -> Option<usize> {
    let size = match reply {
        CacheReply::Denied | CacheReply::Quota | CacheReply::Storage => 0,
        CacheReply::Names(names) => list_size(names, |name| string_size(name))?,
        CacheReply::Id(Some(_)) => 1 + 8,
        CacheReply::Id(None) | CacheReply::Bool(_) => 1,
        CacheReply::Estimate { .. } => 8 + 8,
        CacheReply::Rows { rows, .. } => {
            let entries = list_size(rows, |row| {
                let metadata = string_size(&row.key)?.checked_add(string_size(&row.meta)?)?.checked_add(1)?;
                match &row.body {
                    None => Some(metadata),
                    Some(bytes) => metadata.checked_add(8)?.checked_add(bytes.len()),
                }
            })?;
            8usize.checked_add(entries)?
        }
    };
    (REPLY_HEADER + 4).checked_add(size)
}

pub fn cache_call_fits(origin: &str, call: &CacheCall) -> bool {
    call_size(origin, call).is_some_and(|size| size <= MAX_PAYLOAD)
}

pub fn cache_reply_fits(reply: &CacheReply) -> bool {
    reply_size(reply).is_some_and(|size| size <= MAX_PAYLOAD)
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{RpcCall, RpcReply, ToBrowser, ToRenderer};
    use super::super::super::wire::{from_bytes, to_bytes};

    const ORIGIN: &str = "https://a.example.test";

    fn entry() -> CacheEntry {
        CacheEntry {
            key: "key".into(),
            url: format!("{ORIGIN}/a?b"),
            meta: "{}".into(),
            body: Arc::from(&b"\x00\xff"[..]),
        }
    }

    fn round_trip<T: Encode + Decode + std::fmt::Debug>(message: T, predicted: Option<usize>) {
        let bytes = to_bytes(&message);
        assert_eq!(predicted, Some(bytes.len()));
        let decoded = from_bytes::<T>(&bytes).unwrap();
        assert_eq!(format!("{decoded:?}"), format!("{message:?}"));
        for n in 0..bytes.len() {
            assert!(from_bytes::<T>(&bytes[..n]).is_err(), "truncated at {n}");
        }
    }

    #[test]
    fn cache_envelopes_round_trip_and_match_preflight_sizes() {
        for call in [
            CacheCall::Names,
            CacheCall::Find("café".into()),
            CacheCall::Open("v1".into()),
            CacheCall::Delete(String::new()),
            CacheCall::Estimate,
            CacheCall::Query { id: 4, url: entry().url, ignore_search: true, bodies: false },
            CacheCall::Replace { id: 5, revision: 6, removals: vec!["old".into()], puts: vec![entry()] },
        ] {
            let size = call_size(ORIGIN, &call);
            let call = RpcCall::Cache { origin: ORIGIN.into(), call };
            round_trip(ToBrowser::Call { id: 1, tab: 2, epoch: 3, call }, size);
        }
        let rows = [None, Some(Arc::from(&b""[..])), Some(entry().body)]
            .into_iter()
            .map(|body| CacheRow { key: "k".into(), meta: "{}".into(), body })
            .collect();
        for reply in [
            CacheReply::Denied,
            CacheReply::Quota,
            CacheReply::Storage,
            CacheReply::Names(vec!["v1".into(), "café".into()]),
            CacheReply::Id(None),
            CacheReply::Id(Some(9)),
            CacheReply::Bool(false),
            CacheReply::Estimate { usage: 14, quota: 95 },
            CacheReply::Rows { revision: 8, rows },
        ] {
            let size = reply_size(&reply);
            round_trip(ToRenderer::Reply { id: 7, payload: RpcReply::Cache(reply) }, size);
        }
    }

    #[test]
    fn shared_bodies_are_charged_for_each_occurrence_in_both_directions() {
        // Reach the exact transport boundary without allocating a full-size message.
        let body: Arc<[u8]> = vec![0; 65_536].into();
        let n = MAX_PAYLOAD / body.len() - 2;
        let call = |padding| {
            let mut puts = vec![CacheEntry { body: body.clone(), ..entry() }; n];
            puts[0].meta = "a".repeat(padding);
            CacheCall::Replace { id: 1, revision: 2, removals: vec![], puts }
        };
        let room = MAX_PAYLOAD - call_size(ORIGIN, &call(0)).unwrap();
        assert!(cache_call_fits(ORIGIN, &call(room)));
        assert!(!cache_call_fits(ORIGIN, &call(room + 1)));

        let reply = |padding| {
            let mut rows = vec![CacheRow { key: "k".into(), meta: String::new(), body: Some(body.clone()) }; n];
            rows[0].meta = "a".repeat(padding);
            CacheReply::Rows { revision: 4, rows }
        };
        let room = MAX_PAYLOAD - reply_size(&reply(0)).unwrap();
        assert!(cache_reply_fits(&reply(room)));
        assert!(!cache_reply_fits(&reply(room + 1)));
    }

    #[test]
    fn rejects_excessive_origins_urls_and_counts_before_sending_or_decoding() {
        let origin = "a".repeat(MAX_ORIGIN + 1);
        assert!(!cache_call_fits(&origin, &CacheCall::Names));
        let msg = RpcCall::Cache { origin, call: CacheCall::Names };
        assert!(matches!(from_bytes::<RpcCall>(&to_bytes(&msg)), Err(WireError::Length(_))));

        let url = "x".repeat(MAX_URL + 1);
        for call in [
            CacheCall::Query { id: 1, url: url.clone(), ignore_search: false, bodies: true },
            CacheCall::Replace { id: 1, revision: 0, removals: vec![], puts: vec![CacheEntry { url, ..entry() }] },
        ] {
            assert!(!cache_call_fits(ORIGIN, &call));
            assert!(matches!(from_bytes::<CacheCall>(&to_bytes(&call)), Err(WireError::Length(_))));
        }
        let reply = CacheReply::Names(vec![String::new(); MAX_ITEMS + 1]);
        assert!(!cache_reply_fits(&reply));
        assert!(matches!(from_bytes::<CacheReply>(&to_bytes(&reply)), Err(WireError::Length(_))));
    }

    #[test]
    fn rejects_bad_cache_tags_flags_and_body_lengths() {
        let tag = u32::MAX.to_le_bytes();
        assert!(matches!(from_bytes::<CacheCall>(&tag), Err(WireError::Tag("CacheCall", _))));
        assert!(matches!(from_bytes::<CacheReply>(&tag), Err(WireError::Tag("CacheReply", _))));
        let mut bytes = to_bytes(&CacheRow { key: "k".into(), meta: "{}".into(), body: None });
        *bytes.last_mut().unwrap() = 2;
        assert!(matches!(from_bytes::<CacheRow>(&bytes), Err(WireError::Invalid("bool"))));
        *bytes.last_mut().unwrap() = 1;
        bytes.extend_from_slice(&u64::MAX.to_le_bytes());
        assert!(matches!(from_bytes::<CacheRow>(&bytes), Err(WireError::Length(u64::MAX))));
    }
}
