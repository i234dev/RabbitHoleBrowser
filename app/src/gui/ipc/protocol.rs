//! The envelope messages between the browser and a renderer process, carried
//! as [`super::transport::Channel`] messages (the channel's kind byte says
//! which direction's enum the payload is: [`KIND_TO_RENDERER`] or
//! [`KIND_TO_BROWSER`]). Every message is encoded with the wire codec, so
//! decoding bounds every length and never panics.
//!
//! Frame pixels do not travel here: a [`ToBrowser::Frame`] names a shared
//! memory buffer (its descriptor is attached to the channel message the
//! first time the buffer is used) and carries the frame without pixels.

use std::path::PathBuf;

use rabbithole_engine::net::{CookieContext, Request, Url};
use rabbithole_engine::script::{WindowInfo, WindowOpenRequest};

use super::wire::{Decode, Encode, Reader, WireError, Writer};
use crate::gui::browsing_context::BlankOrigin;
use crate::gui::content::{ContentSettings, FromContent, ToContent, ViewSize};

/// Channel kind byte of [`ToRenderer`] messages.
pub const KIND_TO_RENDERER: u8 = 1;
/// Channel kind byte of [`ToBrowser`] messages.
pub const KIND_TO_BROWSER: u8 = 2;

/// Browser to renderer.
#[derive(Debug)]
pub enum ToRenderer {
    /// First message: what the process needs from the profile.
    Hello {
        /// The profile directory (read-only localStorage seed); None in a private window.
        profile_dir: Option<PathBuf>,
        /// Where the filter lists live (None: bundled lists only).
        lists_dir: Option<PathBuf>,
        private: bool,
    },
    /// Start a content worker for a tab.
    StartTab {
        tab: u64,
        epoch: u64,
        settings: ContentSettings,
        view: ViewSize,
        system_fonts: bool,
        console_to_stderr: bool,
        /// (browsing context id, initial blank popup) when the tab has a window context.
        window: Option<(u64, bool)>,
    },
    ToTab { tab: u64, epoch: u64, msg: ToContent },
    /// The browser dropped the frame that used this shared buffer.
    Release { tab: u64, epoch: u64, buffer: u32 },
    /// Answer to a [`ToBrowser::Call`].
    Reply { id: u64, payload: RpcReply },
}

/// Renderer to browser.
#[derive(Debug)]
pub enum ToBrowser {
    /// Any `FromContent` except `Download` (which never crosses). `Frame`
    /// only appears here when no shared buffer was free (pixels inline).
    FromTab { tab: u64, epoch: u64, msg: FromContent },
    /// A frame whose pixels are in shared buffer `buffer` (`buffer_len`
    /// bytes). The descriptor is attached the first time a buffer id is used.
    /// `meta` is the frame without pixels (`encode_frame(.., false)`).
    Frame { tab: u64, epoch: u64, buffer: u32, buffer_len: u64, meta: Vec<u8> },
    /// The tab's busy state changed: None idle, else how long ago the
    /// current task started.
    Busy { tab: u64, epoch: u64, since_ms_ago: Option<u64> },
    /// A request for the browser. `id` 0 expects no reply.
    Call { id: u64, tab: u64, epoch: u64, call: RpcCall },
    /// Download this (navigations that turned into downloads, save link as).
    Download { tab: u64, epoch: u64, request: Request },
}

/// Operations the renderer asks the browser to run.
#[derive(Debug)]
pub enum RpcCall {
    // `WindowHost`
    WindowOpen(WindowOpenRequest),
    WindowInfo { id: u64 },
    WindowNavigate { source: u64, target: u64, url: Url, replace: bool },
    WindowFocus { source: u64, target: u64 },
    WindowClose { source: u64, target: u64 },
    WindowSetName { source: u64, target: u64, name: String },
    WindowPostMessage { source: u64, target: u64, data: String, target_origin_key: Option<String> },
    WindowDisown { source: u64 },
    WindowDocumentChanged { id: u64, url: Url, origin: String },
    // Registry calls of the worker
    Ready { id: u64 },
    Acknowledge { id: u64, ticket: u64 },
    PrepareBlank { id: u64, seed: BlankOrigin },
    AllowJavascript { id: u64, key: String },
    // `CookieBroker`
    CookieRequestHeader { url: Url, ctx: CookieContext },
    CookieStoreResponse { url: Url, ctx: CookieContext, values: Vec<String> },
    CookieScript { url: Url },
    CookieStoreScript { url: Url, value: String },
}

/// Answers to calls that expect one.
#[derive(Debug)]
pub enum RpcReply {
    /// Refused, unknown or nothing to say.
    None,
    Bool(bool),
    Id(Option<u64>),
    Info(Option<WindowInfo>),
    Text(Option<String>),
}

// ---------------------------------------------------------------- codecs

impl Encode for ToRenderer {
    fn encode(&self, w: &mut Writer) {
        match self {
            ToRenderer::Hello { profile_dir, lists_dir, private } => { w.tag(0); profile_dir.encode(w); lists_dir.encode(w); private.encode(w); }
            ToRenderer::StartTab { tab, epoch, settings, view, system_fonts, console_to_stderr, window } => {
                w.tag(1);
                tab.encode(w);
                epoch.encode(w);
                settings.encode(w);
                view.encode(w);
                system_fonts.encode(w);
                console_to_stderr.encode(w);
                window.encode(w);
            }
            ToRenderer::ToTab { tab, epoch, msg } => { w.tag(2); tab.encode(w); epoch.encode(w); msg.encode(w); }
            ToRenderer::Release { tab, epoch, buffer } => { w.tag(3); tab.encode(w); epoch.encode(w); buffer.encode(w); }
            ToRenderer::Reply { id, payload } => { w.tag(4); id.encode(w); payload.encode(w); }
        }
    }
}

impl Decode for ToRenderer {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(match r.tag()? {
            0 => ToRenderer::Hello { profile_dir: Option::<PathBuf>::decode(r)?, lists_dir: Option::<PathBuf>::decode(r)?, private: bool::decode(r)? },
            1 => ToRenderer::StartTab {
                tab: u64::decode(r)?,
                epoch: u64::decode(r)?,
                settings: ContentSettings::decode(r)?,
                view: ViewSize::decode(r)?,
                system_fonts: bool::decode(r)?,
                console_to_stderr: bool::decode(r)?,
                window: Option::<(u64, bool)>::decode(r)?,
            },
            2 => ToRenderer::ToTab { tab: u64::decode(r)?, epoch: u64::decode(r)?, msg: ToContent::decode(r)? },
            3 => ToRenderer::Release { tab: u64::decode(r)?, epoch: u64::decode(r)?, buffer: u32::decode(r)? },
            4 => ToRenderer::Reply { id: u64::decode(r)?, payload: RpcReply::decode(r)? },
            t => return Err(WireError::Tag("ToRenderer", t)),
        })
    }
}

impl Encode for ToBrowser {
    fn encode(&self, w: &mut Writer) {
        match self {
            ToBrowser::FromTab { tab, epoch, msg } => { w.tag(0); tab.encode(w); epoch.encode(w); msg.encode(w); }
            ToBrowser::Frame { tab, epoch, buffer, buffer_len, meta } => {
                w.tag(1);
                tab.encode(w);
                epoch.encode(w);
                buffer.encode(w);
                buffer_len.encode(w);
                w.byte_vec(meta);
            }
            ToBrowser::Busy { tab, epoch, since_ms_ago } => { w.tag(2); tab.encode(w); epoch.encode(w); since_ms_ago.encode(w); }
            ToBrowser::Call { id, tab, epoch, call } => { w.tag(3); id.encode(w); tab.encode(w); epoch.encode(w); call.encode(w); }
            ToBrowser::Download { tab, epoch, request } => { w.tag(4); tab.encode(w); epoch.encode(w); request.encode(w); }
        }
    }
}

impl Decode for ToBrowser {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(match r.tag()? {
            0 => ToBrowser::FromTab { tab: u64::decode(r)?, epoch: u64::decode(r)?, msg: FromContent::decode(r)? },
            1 => ToBrowser::Frame { tab: u64::decode(r)?, epoch: u64::decode(r)?, buffer: u32::decode(r)?, buffer_len: u64::decode(r)?, meta: r.byte_vec()? },
            2 => ToBrowser::Busy { tab: u64::decode(r)?, epoch: u64::decode(r)?, since_ms_ago: Option::<u64>::decode(r)? },
            3 => ToBrowser::Call { id: u64::decode(r)?, tab: u64::decode(r)?, epoch: u64::decode(r)?, call: RpcCall::decode(r)? },
            4 => ToBrowser::Download { tab: u64::decode(r)?, epoch: u64::decode(r)?, request: Request::decode(r)? },
            t => return Err(WireError::Tag("ToBrowser", t)),
        })
    }
}

impl Encode for RpcCall {
    fn encode(&self, w: &mut Writer) {
        match self {
            RpcCall::WindowOpen(request) => { w.tag(0); request.encode(w); }
            RpcCall::WindowInfo { id } => { w.tag(1); id.encode(w); }
            RpcCall::WindowNavigate { source, target, url, replace } => { w.tag(2); source.encode(w); target.encode(w); url.encode(w); replace.encode(w); }
            RpcCall::WindowFocus { source, target } => { w.tag(3); source.encode(w); target.encode(w); }
            RpcCall::WindowClose { source, target } => { w.tag(4); source.encode(w); target.encode(w); }
            RpcCall::WindowSetName { source, target, name } => { w.tag(5); source.encode(w); target.encode(w); name.encode(w); }
            RpcCall::WindowPostMessage { source, target, data, target_origin_key } => {
                w.tag(6);
                source.encode(w);
                target.encode(w);
                data.encode(w);
                target_origin_key.encode(w);
            }
            RpcCall::WindowDisown { source } => { w.tag(7); source.encode(w); }
            RpcCall::WindowDocumentChanged { id, url, origin } => { w.tag(8); id.encode(w); url.encode(w); origin.encode(w); }
            RpcCall::Ready { id } => { w.tag(9); id.encode(w); }
            RpcCall::Acknowledge { id, ticket } => { w.tag(10); id.encode(w); ticket.encode(w); }
            RpcCall::PrepareBlank { id, seed } => { w.tag(11); id.encode(w); seed.encode(w); }
            RpcCall::AllowJavascript { id, key } => { w.tag(12); id.encode(w); key.encode(w); }
            RpcCall::CookieRequestHeader { url, ctx } => { w.tag(13); url.encode(w); ctx.encode(w); }
            RpcCall::CookieStoreResponse { url, ctx, values } => { w.tag(14); url.encode(w); ctx.encode(w); values.encode(w); }
            RpcCall::CookieScript { url } => { w.tag(15); url.encode(w); }
            RpcCall::CookieStoreScript { url, value } => { w.tag(16); url.encode(w); value.encode(w); }
        }
    }
}

impl Decode for RpcCall {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(match r.tag()? {
            0 => RpcCall::WindowOpen(WindowOpenRequest::decode(r)?),
            1 => RpcCall::WindowInfo { id: u64::decode(r)? },
            2 => RpcCall::WindowNavigate { source: u64::decode(r)?, target: u64::decode(r)?, url: Url::decode(r)?, replace: bool::decode(r)? },
            3 => RpcCall::WindowFocus { source: u64::decode(r)?, target: u64::decode(r)? },
            4 => RpcCall::WindowClose { source: u64::decode(r)?, target: u64::decode(r)? },
            5 => RpcCall::WindowSetName { source: u64::decode(r)?, target: u64::decode(r)?, name: String::decode(r)? },
            6 => RpcCall::WindowPostMessage {
                source: u64::decode(r)?,
                target: u64::decode(r)?,
                data: String::decode(r)?,
                target_origin_key: Option::<String>::decode(r)?,
            },
            7 => RpcCall::WindowDisown { source: u64::decode(r)? },
            8 => RpcCall::WindowDocumentChanged { id: u64::decode(r)?, url: Url::decode(r)?, origin: String::decode(r)? },
            9 => RpcCall::Ready { id: u64::decode(r)? },
            10 => RpcCall::Acknowledge { id: u64::decode(r)?, ticket: u64::decode(r)? },
            11 => RpcCall::PrepareBlank { id: u64::decode(r)?, seed: BlankOrigin::decode(r)? },
            12 => RpcCall::AllowJavascript { id: u64::decode(r)?, key: String::decode(r)? },
            13 => RpcCall::CookieRequestHeader { url: Url::decode(r)?, ctx: CookieContext::decode(r)? },
            14 => RpcCall::CookieStoreResponse { url: Url::decode(r)?, ctx: CookieContext::decode(r)?, values: Vec::<String>::decode(r)? },
            15 => RpcCall::CookieScript { url: Url::decode(r)? },
            16 => RpcCall::CookieStoreScript { url: Url::decode(r)?, value: String::decode(r)? },
            t => return Err(WireError::Tag("RpcCall", t)),
        })
    }
}

impl Encode for RpcReply {
    fn encode(&self, w: &mut Writer) {
        match self {
            RpcReply::None => w.tag(0),
            RpcReply::Bool(b) => { w.tag(1); b.encode(w); }
            RpcReply::Id(id) => { w.tag(2); id.encode(w); }
            RpcReply::Info(info) => { w.tag(3); info.encode(w); }
            RpcReply::Text(text) => { w.tag(4); text.encode(w); }
        }
    }
}

impl Decode for RpcReply {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(match r.tag()? {
            0 => RpcReply::None,
            1 => RpcReply::Bool(bool::decode(r)?),
            2 => RpcReply::Id(Option::<u64>::decode(r)?),
            3 => RpcReply::Info(Option::<WindowInfo>::decode(r)?),
            4 => RpcReply::Text(Option::<String>::decode(r)?),
            t => return Err(WireError::Tag("RpcReply", t)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::wire::{from_bytes, to_bytes};
    use super::*;

    fn url(s: &str) -> Url { Url::parse(s).unwrap() }

    #[test]
    fn calls_and_replies_round_trip() {
        let calls = vec![
            RpcCall::WindowOpen(WindowOpenRequest {
                source: 1,
                source_origin: "https://a.example.test".into(),
                source_url: url("https://a.example.test/x"),
                source_base_url: url("https://a.example.test/"),
                url: Some(url("https://b.example.test/")),
                name: "n".into(),
                noopener: true,
                noreferrer: false,
            }),
            RpcCall::WindowInfo { id: 3 },
            RpcCall::WindowNavigate { source: 1, target: 2, url: url("https://a.example.test/"), replace: true },
            RpcCall::WindowPostMessage { source: 1, target: 2, data: "{}".into(), target_origin_key: Some("k".into()) },
            RpcCall::WindowDocumentChanged { id: 1, url: url("about:blank"), origin: "null".into() },
            RpcCall::PrepareBlank { id: 1, seed: BlankOrigin { origin: "o".into(), key: "k".into(), base_url: url("https://a.example.test/") } },
            RpcCall::CookieRequestHeader { url: url("https://a.example.test/"), ctx: CookieContext::new(None, &url("https://a.example.test/"), true, "GET") },
            RpcCall::CookieStoreResponse { url: url("https://a.example.test/"), ctx: CookieContext::default(), values: vec!["a=b".into(), "c=d; Secure".into()] },
            RpcCall::CookieStoreScript { url: url("https://a.example.test/"), value: "x=y".into() },
        ];
        for call in calls {
            let bytes = to_bytes(&call);
            let back: RpcCall = from_bytes(&bytes).unwrap();
            assert_eq!(format!("{call:?}"), format!("{back:?}"));
            for n in 0..bytes.len() {
                assert!(from_bytes::<RpcCall>(&bytes[..n]).is_err());
            }
        }
        for reply in [RpcReply::None, RpcReply::Bool(true), RpcReply::Id(Some(9)), RpcReply::Text(Some("a=b".into())), RpcReply::Text(None)] {
            assert_eq!(format!("{:?}", from_bytes::<RpcReply>(&to_bytes(&reply)).unwrap()), format!("{reply:?}"));
        }
    }

    #[test]
    fn envelopes_round_trip_and_reject_unknown_tags() {
        let hello = ToRenderer::Hello { profile_dir: Some("/p".into()), lists_dir: None, private: true };
        assert_eq!(format!("{:?}", from_bytes::<ToRenderer>(&to_bytes(&hello)).unwrap()), format!("{hello:?}"));
        let busy = ToBrowser::Busy { tab: 1, epoch: 2, since_ms_ago: Some(30) };
        assert_eq!(format!("{:?}", from_bytes::<ToBrowser>(&to_bytes(&busy)).unwrap()), format!("{busy:?}"));
        let mut w = Writer::new();
        w.tag(99);
        assert!(from_bytes::<ToBrowser>(&w.buf).is_err());
        assert!(from_bytes::<ToRenderer>(&w.buf).is_err());
        assert!(from_bytes::<RpcCall>(&w.buf).is_err());
    }

    #[test]
    fn window_info_round_trips() {
        let info = WindowInfo {
            url: url("https://a.example.test/"),
            base_url: url("https://a.example.test/"),
            origin: "https://a.example.test".into(),
            origin_key: "https://a.example.test".into(),
            opener: Some(4),
            closed: false,
            name: "w".into(),
        };
        let back: WindowInfo = from_bytes(&to_bytes(&info)).unwrap();
        assert_eq!(format!("{back:?}"), format!("{info:?}"));
    }
}
