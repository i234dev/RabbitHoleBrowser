//! `Encode` / `Decode` for the content-thread messages (`ToContent`,
//! `FromContent`) and the types they carry.
//!
//! Every enum has explicit numeric tags, written as one `match` per enum in
//! the encoder (exhaustive: a new variant does not compile until it has a
//! tag) and the inverse in the decoder. Tags are part of the wire format:
//! never renumber, only add.
//!
//! Not plain data, and how it crosses (see docs/multiprocess.md):
//! - `Request.redirect_check` (a closure) is not encoded and decodes as
//!   `None`. Brokered fetches carry a separate redirect-check flag.
//! - `&'static str` values (`Loading` phase, `Hover.cursor`, `MemReport`
//!   label, the `Sec-Fetch-Site` of a redirect chain) are sent as strings
//!   and mapped onto fixed tables on decode; unknown strings decode to a
//!   safe default. Nothing is leaked.
//! - `Favicon` crosses as raster RGBA.
//! - `Download` events never cross ([`crosses_process`]); the reserved tag
//!   decodes to an error.
//! - `Frame.video` and `Frame.raster_timing` are not encoded. The canvas
//!   pixels may travel out of band ([`encode_frame`] / [`decode_frame`]).
//!   The video plane of a frame follows the frame in the same message
//!   ([`VideoInfo`]); the pictures themselves go through shared memory.
//! - A sticky inset backed by a process-local math expression is resolved
//!   against the layer's viewport before crossing the channel.

use std::sync::Arc;

use rabbithole_engine::consent::{Choice, ConsentOutcome};
use rabbithole_engine::overlays::Left;
use rabbithole_engine::field_menu::{FieldEdit, FieldMenu};
use rabbithole_engine::ime::{Capitals, EnterKey, ImeEdit, TextInput, TextKind};
use rabbithole_engine::gfx::{Color, Image, Rect};
use rabbithole_engine::layout::paint::{filter_in_range, LayerMotion, PageLayer, RasterForeground, VideoBackdrop, VideoGroupFilter, VideoPlane, LiveBackdrop, MAX_COVER_RUNS, MAX_LIVE_FILTERS, MAX_GROUP_FILTERS, MAX_VIDEO_BACKDROPS};
use rabbithole_engine::layout::{display_list::StickyAnchor, StickyPatch};
use rabbithole_engine::net::{Initiator,
    Body, CacheMode, CredentialsMode, Destination, NavigationRedirectContext, NetEvent, Priority, RedirectMode, ReferrerPolicy,
    Request, RequestHeaderValue, RequestMode, Url,
};
use rabbithole_engine::net::{FetchError, Response, ResponseType};
use rabbithole_engine::net::csp::{FormAction, RefusedForm};
use rabbithole_engine::net::local_network::Restrictions as NetworkRestrictions;
use rabbithole_engine::net::local_network::AddressSpace;
use rabbithole_engine::net::CookieContext;
use rabbithole_engine::script::{WindowInfo, WindowMessage, WindowOpenRequest, WindowPolicy};
use rabbithole_engine::style::{Edges, FilterOp, Length};
use rabbithole_engine::{Modifiers, Viewport};

use rabbithole_engine::{SavedControl, SavedState};
use super::wire::{Decode, Encode, Reader, WireError, Writer};
use crate::autocookies::{ConsentMode, ConsentPolicy, ConsentEvent, SiteRule};
use crate::gui::browsing_context::BlankOrigin;
use crate::gui::content::{Backdrop, ContentSettings, DomRow, FieldText, Frame, FromContent, KeyInput, NodeDetails, OverlaysDone, PageState, Pixels, ToContent, TouchPhase, ViewSize};
use crate::gui::shortcut::{IconCandidate, PageLinks};

#[cfg(any(test, target_os = "android"))]
#[path = "android/layers.rs"]
mod mobile;

/// Largest width or height accepted for a frame canvas or an icon.
pub const MAX_DIMENSION: u32 = 16384;

/// Known `Hover.cursor` values; unknown ones decode to the first.
const CURSORS: [&str; 3] = ["default", "pointer", "text"];
/// Known `Loading` phases; unknown ones decode to the first.
const PHASES: [&str; 4] = ["Loading", "Running scripts", "Loading images", "Loading scripts"];
/// Known `MemReport` labels; unknown ones decode to the first.
const MEM_LABELS: [&str; 5] = ["ipc", "suspended", "low memory", "trim", "nav finish"];

/// The entry of `table` equal to `s`, else the first entry.
fn known(table: &'static [&'static str], s: &str) -> &'static str {
    table.iter().copied().find(|k| *k == s).unwrap_or(table[0])
}

/// Does this message cross a process boundary? Downloads, context handoffs
/// and reports of a hanging tab are sent directly to the UI by the browser.
pub fn crosses_process(msg: &FromContent) -> bool {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    if matches!(msg, FromContent::Arrived(_)) { return false; }
    !matches!(msg, FromContent::Download(_) | FromContent::ContextHandoff { .. } | FromContent::Hanging | FromContent::RasterReleased | FromContent::RasterQuiet | FromContent::PopupBlocked(_) | FromContent::SignIn(_) | FromContent::NetworkAccess(_))
}

/// Enum with explicit tags: the encoder match is exhaustive.
macro_rules! tagged {
    ($t:ty, $name:literal, { $($v:path = $n:literal),* $(,)? }) => {
        impl Encode for $t {
            fn encode(&self, w: &mut Writer) { w.tag(match self { $($v => $n,)* }); }
        }
        impl Decode for $t {
            fn decode(r: &mut Reader) -> Result<Self, WireError> {
                match r.tag()? { $($n => Ok($v),)* t => Err(WireError::Tag($name, t)) }
            }
        }
    };
}

tagged!(Destination, "Destination", {
    Destination::Document = 0, Destination::Frame = 1, Destination::IFrame = 2, Destination::Image = 3,
    Destination::Style = 4, Destination::Script = 5, Destination::Worker = 6, Destination::SharedWorker = 7,
    Destination::AudioWorklet = 8, Destination::PaintWorklet = 9, Destination::Font = 10, Destination::Audio = 11,
    Destination::Video = 12, Destination::Empty = 13,
});
tagged!(RequestMode, "RequestMode", {
    RequestMode::Navigate = 0, RequestMode::SameOrigin = 1, RequestMode::NoCors = 2, RequestMode::Cors = 3,
});
tagged!(CredentialsMode, "CredentialsMode", {
    CredentialsMode::Omit = 0, CredentialsMode::SameOrigin = 1, CredentialsMode::Include = 2,
});
tagged!(RedirectMode, "RedirectMode", {
    RedirectMode::Follow = 0, RedirectMode::Error = 1, RedirectMode::Manual = 2,
});
tagged!(ReferrerPolicy, "ReferrerPolicy", {
    ReferrerPolicy::NoReferrer = 0, ReferrerPolicy::NoReferrerWhenDowngrade = 1, ReferrerPolicy::Origin = 2,
    ReferrerPolicy::OriginWhenCrossOrigin = 3, ReferrerPolicy::SameOrigin = 4, ReferrerPolicy::StrictOrigin = 5,
    ReferrerPolicy::StrictOriginWhenCrossOrigin = 6, ReferrerPolicy::UnsafeUrl = 7,
});
tagged!(CacheMode, "CacheMode", {
    CacheMode::Default = 0, CacheMode::NoStore = 1, CacheMode::Reload = 2, CacheMode::NoCache = 3,
    CacheMode::ForceCache = 4, CacheMode::OnlyIfCached = 5,
});
tagged!(Priority, "Priority", {
    Priority::Lowest = 0, Priority::Low = 1, Priority::Medium = 2, Priority::High = 3, Priority::Highest = 4,
});
tagged!(AddressSpace, "AddressSpace", {
    AddressSpace::Public = 0, AddressSpace::Local = 1, AddressSpace::Loopback = 2,
});
tagged!(ResponseType, "ResponseType", {
    ResponseType::Basic = 0, ResponseType::Cors = 1, ResponseType::Default = 2, ResponseType::Opaque = 3, ResponseType::OpaqueRedirect = 4,
});
tagged!(ConsentMode, "ConsentMode", { ConsentMode::Off = 0, ConsentMode::Accept = 1, ConsentMode::Reject = 2 });
tagged!(SiteRule, "SiteRule", { SiteRule::Accept = 0, SiteRule::Reject = 1, SiteRule::Never = 2 });
tagged!(Choice, "Choice", { Choice::Accept = 0, Choice::Reject = 1 });
tagged!(Left, "Left", { Left::SignIn = 0, Left::Typed = 1, Left::Opened = 2, Left::Frame = 3, Left::Large = 4 });
tagged!(ConsentOutcome, "ConsentOutcome", {
    ConsentOutcome::Accepted = 0, ConsentOutcome::Rejected = 1, ConsentOutcome::NoButton = 2, ConsentOutcome::StillShown = 3,
});

// ------------------------------------------------------------ plain data

impl Encode for Rect {
    fn encode(&self, w: &mut Writer) { self.x.encode(w); self.y.encode(w); self.w.encode(w); self.h.encode(w); }
}
impl Decode for Rect {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(Rect { x: f32::decode(r)?, y: f32::decode(r)?, w: f32::decode(r)?, h: f32::decode(r)? })
    }
}

impl Encode for Color {
    fn encode(&self, w: &mut Writer) { w.u8(self.r); w.u8(self.g); w.u8(self.b); w.u8(self.a); }
}
impl Decode for Color {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(Color { r: r.u8()?, g: r.u8()?, b: r.u8()?, a: r.u8()? })
    }
}

impl Encode for Modifiers {
    fn encode(&self, w: &mut Writer) { self.ctrl.encode(w); self.shift.encode(w); self.alt.encode(w); self.meta.encode(w); }
}
impl Decode for Modifiers {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(Modifiers { ctrl: bool::decode(r)?, shift: bool::decode(r)?, alt: bool::decode(r)?, meta: bool::decode(r)? })
    }
}

impl Encode for FieldMenu {
    fn encode(&self, w: &mut Writer) { self.cut.encode(w); self.copy.encode(w); self.paste.encode(w); self.select_all.encode(w); }
}
impl Decode for FieldMenu {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(FieldMenu { cut: bool::decode(r)?, copy: bool::decode(r)?, paste: bool::decode(r)?, select_all: bool::decode(r)? })
    }
}

/// Enums without data: a tag each, in the order given.
macro_rules! tags {
    ($name:ident: $($variant:ident),+) => {
        impl Encode for $name {
            fn encode(&self, w: &mut Writer) {
                const ALL: &[$name] = &[$($name::$variant),+];
                w.tag(ALL.iter().position(|v| v == self).unwrap_or(0) as u32);
            }
        }
        impl Decode for $name {
            fn decode(r: &mut Reader) -> Result<Self, WireError> {
                const ALL: &[$name] = &[$($name::$variant),+];
                let tag = r.tag()?;
                ALL.get(tag as usize).copied().ok_or(WireError::Tag(stringify!($name), tag))
            }
        }
    };
}
tags!(TextKind: Text, Password, Email, Url, Phone, Number, Decimal, Search, NoKeyboard);
tags!(EnterKey: NewLine, Done, Go, Next, Previous, Search, Send);
tags!(Capitals: Off, Sentences, Words, Characters);

impl Encode for ImeEdit {
    fn encode(&self, w: &mut Writer) {
        match self {
            ImeEdit::Compose { text, caret } => { w.tag(0); text.encode(w); caret.encode(w); }
            ImeEdit::Commit { text, caret } => { w.tag(1); text.encode(w); caret.encode(w); }
            ImeEdit::Finish => w.tag(2),
            ImeEdit::Recompose { start, end } => { w.tag(3); start.encode(w); end.encode(w); }
            ImeEdit::Delete { before, after } => { w.tag(4); before.encode(w); after.encode(w); }
            ImeEdit::Select { start, end } => { w.tag(5); start.encode(w); end.encode(w); }
            ImeEdit::NextField => w.tag(6),
        }
    }
}
impl Decode for ImeEdit {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(match r.tag()? {
            0 => ImeEdit::Compose { text: String::decode(r)?, caret: i32::decode(r)? },
            1 => ImeEdit::Commit { text: String::decode(r)?, caret: i32::decode(r)? },
            2 => ImeEdit::Finish,
            3 => ImeEdit::Recompose { start: i32::decode(r)?, end: i32::decode(r)? },
            4 => ImeEdit::Delete { before: u32::decode(r)?, after: u32::decode(r)? },
            5 => ImeEdit::Select { start: i32::decode(r)?, end: i32::decode(r)? },
            6 => ImeEdit::NextField,
            t => return Err(WireError::Tag("ImeEdit", t)),
        })
    }
}

impl Encode for FieldText {
    fn encode(&self, w: &mut Writer) {
        let i = &self.input;
        self.field.encode(w); self.session.encode(w); self.n.encode(w);
        i.kind.encode(w); i.multiline.encode(w); i.enter.encode(w); i.capitals.encode(w); i.correct.encode(w); i.suggest.encode(w); i.readonly.encode(w);
        i.before.encode(w); i.selected.encode(w); i.after.encode(w); i.whole.0.encode(w); i.whole.1.encode(w); i.composing.encode(w);
    }
}
impl Decode for FieldText {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(FieldText {
            field: u64::decode(r)?, session: u64::decode(r)?, n: u32::decode(r)?,
            input: TextInput {
                kind: TextKind::decode(r)?, multiline: bool::decode(r)?, enter: EnterKey::decode(r)?, capitals: Capitals::decode(r)?,
                correct: bool::decode(r)?, suggest: bool::decode(r)?, readonly: bool::decode(r)?,
                before: String::decode(r)?, selected: String::decode(r)?, after: String::decode(r)?,
                whole: (bool::decode(r)?, bool::decode(r)?), composing: bool::decode(r)?,
            },
        })
    }
}

impl Encode for Viewport {
    fn encode(&self, w: &mut Writer) { self.width.encode(w); self.height.encode(w); }
}
impl Decode for Viewport {
    fn decode(r: &mut Reader) -> Result<Self, WireError> { Ok(Viewport { width: f32::decode(r)?, height: f32::decode(r)? }) }
}

impl Encode for ViewSize {
    fn encode(&self, w: &mut Writer) { self.viewport.encode(w); self.device_scale.encode(w); self.scale.encode(w); self.width.encode(w); self.height.encode(w); let (sw, sh) = self.screen.unwrap_or((0, 0)); sw.encode(w); sh.encode(w); self.viewport_meta.encode(w); }
}
impl Decode for ViewSize {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        let (viewport, device_scale, scale) = (Viewport::decode(r)?, f32::decode(r)?, f32::decode(r)?);
        let (width, height) = (u32::decode(r)?, u32::decode(r)?);
        let (sw, sh) = (u32::decode(r)?, u32::decode(r)?);
        Ok(ViewSize { viewport, device_scale, scale, width, height, screen: (sw > 0 && sh > 0).then_some((sw, sh)), viewport_meta: Option::<f32>::decode(r)? })
    }
}

impl Encode for Url {
    fn encode(&self, w: &mut Writer) {
        self.scheme.encode(w);
        self.username.encode(w);
        self.password.encode(w);
        self.host.encode(w);
        self.has_host.encode(w);
        self.port.encode(w);
        self.path.encode(w);
        self.opaque_path.encode(w);
        self.query.encode(w);
        self.fragment.encode(w);
    }
}
/// An address crosses as its parts, and is taken only if they are those of its
/// text ([`Url::is_canonical`]): whoever reads the message checks the parts,
/// shows the text and sends either.
impl Decode for Url {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        let url = Url {
            scheme: String::decode(r)?,
            username: String::decode(r)?,
            password: String::decode(r)?,
            host: String::decode(r)?,
            has_host: bool::decode(r)?,
            port: Option::<u16>::decode(r)?,
            path: String::decode(r)?,
            opaque_path: bool::decode(r)?,
            query: Option::<String>::decode(r)?,
            fragment: Option::<String>::decode(r)?,
        };
        if !url.is_canonical() { return Err(WireError::Invalid("address")); }
        Ok(url)
    }
}

impl Encode for Body {
    fn encode(&self, w: &mut Writer) { self.content_type.encode(w); w.byte_vec(&self.data); }
}
impl Decode for Body {
    fn decode(r: &mut Reader) -> Result<Self, WireError> { Ok(Body { content_type: String::decode(r)?, data: r.byte_vec()? }) }
}

impl Encode for RequestHeaderValue {
    fn encode(&self, w: &mut Writer) { w.byte_vec(self.as_bytes()); }
}
impl Decode for RequestHeaderValue {
    fn decode(r: &mut Reader) -> Result<Self, WireError> { Ok(RequestHeaderValue::from_bytes(r.byte_vec()?)) }
}

impl Encode for NavigationRedirectContext {
    fn encode(&self, w: &mut Writer) { self.site().encode(w); self.same_site_chain().encode(w); }
}
impl Decode for NavigationRedirectContext {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        let site = String::decode(r)?;
        Ok(NavigationRedirectContext::from_parts(&site, bool::decode(r)?))
    }
}

impl Encode for Initiator {
    fn encode(&self, w: &mut Writer) {
        match self {
            Initiator::Browser => w.u8(0),
            Initiator::Page(url) => { w.u8(1); url.encode(w); }
            Initiator::Opaque(from) => { w.u8(2); from.encode(w); }
        }
    }
}
impl Decode for Initiator {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(match r.u8()? {
            0 => Initiator::Browser,
            1 => match Initiator::of(&Url::decode(r)?) {
                page @ Initiator::Page(_) => page,
                _ => return Err(WireError::Invalid("initiator origin")),
            },
            2 => Initiator::Opaque(Option::<Url>::decode(r)?),
            _ => return Err(WireError::Invalid("initiator tag")),
        })
    }
}

impl Encode for Request {
    fn encode(&self, w: &mut Writer) {
        self.method.encode(w);
        self.url.encode(w);
        self.body.encode(w);
        self.headers.encode(w);
        self.referer.encode(w);
        self.client().encode(w);
        self.navigation_redirect.encode(w);
        self.follow_redirects.encode(w);
        self.dest.encode(w);
        self.mode.encode(w);
        self.credentials.encode(w);
        self.redirect.encode(w);
        self.referrer_policy.encode(w);
        self.cache.encode(w);
        self.priority.encode(w);
        self.target_address_space.encode(w);
        self.user_activation.encode(w);
        self.form_action.as_ref().map(FormAction::parts).encode(w);
        self.script_encoding.is_some().encode(w);
        if let Some(name) = self.script_encoding {
            w.byte_vec(name.as_bytes());
        }
    }
}
impl Decode for Request {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        let (method, url) = (String::decode(r)?, Url::decode(r)?);
        let mut req = Request::new(&method, url);
        req.body = Option::<Body>::decode(r)?;
        req.headers = Vec::<(String, RequestHeaderValue)>::decode(r)?;
        req.referer = Option::<Url>::decode(r)?;
        req.set_client(Initiator::decode(r)?);
        req.navigation_redirect = Option::<NavigationRedirectContext>::decode(r)?;
        req.follow_redirects = bool::decode(r)?;
        req.dest = Destination::decode(r)?;
        req.mode = Option::<RequestMode>::decode(r)?;
        req.credentials = CredentialsMode::decode(r)?;
        req.redirect = RedirectMode::decode(r)?;
        req.referrer_policy = ReferrerPolicy::decode(r)?;
        req.cache = CacheMode::decode(r)?;
        req.priority = Option::<Priority>::decode(r)?;
        req.target_address_space = Option::<AddressSpace>::decode(r)?;
        req.user_activation = bool::decode(r)?;
        req.form_action = Option::<(Vec<(String, Url, bool)>, u64, Url)>::decode(r)?.and_then(FormAction::from_parts);
        // `beacon` and `render_blocking` label Resource Timing only; neither
        // crosses the process boundary.
        if bool::decode(r)? {
            // Match borrowed bytes against the fixed table. Never allocate
            // or intern a renderer-supplied label, or accept a non-script hint.
            let len = r.len(1)?;
            if req.dest != Destination::Script || len > 32 {
                return Err(WireError::Invalid("script encoding"));
            }
            let bytes = r.take(len)?;
            let name = rabbithole_engine::net::encoding::NAMES.iter().copied()
                .find(|name| name.as_bytes() == bytes)
                .ok_or(WireError::Invalid("script encoding"))?;
            req.script_encoding = Some(name);
        }
        Ok(req)
    }
}

impl Encode for NetEvent {
    fn encode(&self, w: &mut Writer) {
        self.method.encode(w);
        self.url.encode(w);
        self.dest.encode(w);
        self.status.encode(w);
        self.content_type.encode(w);
        self.size.encode(w);
        self.duration.encode(w);
        self.error.encode(w);
    }
}
impl Decode for NetEvent {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(NetEvent {
            method: String::decode(r)?,
            url: Url::decode(r)?,
            dest: Destination::decode(r)?,
            status: Option::<u16>::decode(r)?,
            content_type: String::decode(r)?,
            size: Option::<u64>::decode(r)?,
            duration: std::time::Duration::decode(r)?,
            error: Option::<String>::decode(r)?,
        })
    }
}

impl Encode for FetchError {
    fn encode(&self, w: &mut Writer) {
        match self {
            FetchError::Blocked(s) => { w.tag(0); s.encode(w); }
            FetchError::UnsupportedScheme(s) => { w.tag(1); s.encode(w); }
            FetchError::Io(s) => { w.tag(2); s.encode(w); }
            FetchError::Http(code) => { w.tag(3); code.encode(w); }
            FetchError::Timeout => w.tag(4),
            FetchError::TooLarge => w.tag(5),
            FetchError::Cors(s) => { w.tag(6); s.encode(w); }
            FetchError::Robots(s) => { w.tag(7); s.encode(w); }
            FetchError::Other(s) => { w.tag(8); s.encode(w); }
        }
    }
}
impl Decode for FetchError {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(match r.tag()? {
            0 => FetchError::Blocked(String::decode(r)?),
            1 => FetchError::UnsupportedScheme(String::decode(r)?),
            2 => FetchError::Io(String::decode(r)?),
            3 => FetchError::Http(u16::decode(r)?),
            4 => FetchError::Timeout,
            5 => FetchError::TooLarge,
            6 => FetchError::Cors(String::decode(r)?),
            7 => FetchError::Robots(String::decode(r)?),
            8 => FetchError::Other(String::decode(r)?),
            t => return Err(WireError::Tag("FetchError", t)),
        })
    }
}

impl Encode for Response {
    fn encode(&self, w: &mut Writer) {
        self.url.encode(w);
        self.opaque.encode(w);
        self.status.encode(w);
        self.content_type.encode(w);
        self.charset.encode(w);
        w.byte_vec(&self.body);
        self.headers.encode(w);
        self.status_text.encode(w);
    }
}
impl Decode for Response {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(Response {
            url: Url::decode(r)?,
            opaque: bool::decode(r)?,
            status: u16::decode(r)?,
            content_type: String::decode(r)?,
            charset: Option::<String>::decode(r)?,
            body: r.byte_vec()?,
            headers: Vec::<(String, String)>::decode(r)?,
            status_text: Option::<String>::decode(r)?,
            // (Never told to a renderer, never taken from one.)
            from: None,
        })
    }
}

impl Encode for WindowMessage {
    fn encode(&self, w: &mut Writer) { self.source.encode(w); self.data.encode(w); self.origin.encode(w); self.target_origin_key.encode(w); }
}
impl Decode for WindowMessage {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(WindowMessage { source: u64::decode(r)?, data: String::decode(r)?, origin: String::decode(r)?, target_origin_key: Option::<String>::decode(r)? })
    }
}

impl Encode for WindowPolicy {
    fn encode(&self, w: &mut Writer) {
        self.csp.encode(w);
        self.sandboxed.encode(w);
        self.referrer.encode(w);
    }
}
impl Decode for WindowPolicy {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(WindowPolicy { csp: Vec::<(String, bool)>::decode(r)?, sandboxed: bool::decode(r)?, referrer: Option::<ReferrerPolicy>::decode(r)? })
    }
}

impl Encode for WindowOpenRequest {
    fn encode(&self, w: &mut Writer) {
        self.source.encode(w);
        self.source_origin.encode(w);
        self.source_url.encode(w);
        self.source_base_url.encode(w);
        self.url.encode(w);
        self.name.encode(w);
        self.noopener.encode(w);
        self.noreferrer.encode(w);
        self.activated.encode(w);
        self.policy.encode(w);
    }
}
impl Decode for WindowOpenRequest {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(WindowOpenRequest {
            source: u64::decode(r)?,
            source_origin: String::decode(r)?,
            source_url: Url::decode(r)?,
            source_base_url: Url::decode(r)?,
            url: Option::<Url>::decode(r)?,
            name: String::decode(r)?,
            noopener: bool::decode(r)?,
            noreferrer: bool::decode(r)?,
            activated: bool::decode(r)?,
            policy: WindowPolicy::decode(r)?,
        })
    }
}

impl Encode for WindowInfo {
    fn encode(&self, w: &mut Writer) {
        self.url.encode(w);
        self.base_url.encode(w);
        self.origin.encode(w);
        self.origin_key.encode(w);
        self.file_origin.encode(w);
        self.opener.encode(w);
        self.closed.encode(w);
        self.name.encode(w);
        self.policy.encode(w);
    }
}
impl Decode for WindowInfo {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(WindowInfo {
            url: Url::decode(r)?,
            base_url: Url::decode(r)?,
            origin: String::decode(r)?,
            origin_key: String::decode(r)?,
            file_origin: bool::decode(r)?,
            opener: Option::<u64>::decode(r)?,
            closed: bool::decode(r)?,
            name: String::decode(r)?,
            policy: WindowPolicy::decode(r)?,
        })
    }
}

impl Encode for NetworkRestrictions {
    fn encode(&self, w: &mut Writer) {
        self.deny_local.encode(w);
        self.deny_loopback.encode(w);
    }
}
impl Decode for NetworkRestrictions {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(Self { deny_local: bool::decode(r)?, deny_loopback: bool::decode(r)? })
    }
}

impl Encode for CookieContext {
    fn encode(&self, w: &mut Writer) {
        self.initiator.encode(w);
        self.top_level_navigation.encode(w);
        self.safe_method.encode(w);
        self.same_site_chain.encode(w);
    }
}
impl Decode for CookieContext {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(CookieContext {
            initiator: Option::<Url>::decode(r)?,
            top_level_navigation: bool::decode(r)?,
            safe_method: bool::decode(r)?,
            same_site_chain: bool::decode(r)?,
        })
    }
}

impl Encode for BlankOrigin {
    fn encode(&self, w: &mut Writer) { self.origin.encode(w); self.key.encode(w); self.file_origin.encode(w); self.base_url.encode(w); self.policy.encode(w); }
}
impl Decode for BlankOrigin {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(BlankOrigin { origin: String::decode(r)?, key: String::decode(r)?, file_origin: bool::decode(r)?, base_url: Url::decode(r)?, policy: WindowPolicy::decode(r)?, creator: None })
    }
}

impl Encode for ConsentPolicy {
    fn encode(&self, w: &mut Writer) { self.mode.encode(w); self.sites.encode(w); }
}
impl Decode for ConsentPolicy {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(ConsentPolicy { mode: ConsentMode::decode(r)?, sites: std::collections::BTreeMap::decode(r)? })
    }
}

impl Encode for ContentSettings {
    fn encode(&self, w: &mut Writer) {
        self.javascript.encode(w);
        self.images.encode(w);
        self.block_trackers.encode(w);
        self.adblock_allowed.encode(w);
        self.autoplay_allowed.encode(w);
        self.overlays.encode(w);
        self.accept_language.encode(w);
        self.download_dir.encode(w);
        self.ask_download.encode(w);
        self.consent.encode(w);
        self.tiles.encode(w);
        self.dark.encode(w);
    }
}
impl Decode for ContentSettings {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(ContentSettings {
            javascript: bool::decode(r)?,
            images: bool::decode(r)?,
            block_trackers: bool::decode(r)?,
            adblock_allowed: std::collections::BTreeSet::decode(r)?,
            autoplay_allowed: std::collections::BTreeSet::decode(r)?,
            overlays: std::collections::BTreeMap::decode(r)?,
            accept_language: String::decode(r)?,
            download_dir: std::path::PathBuf::decode(r)?,
            ask_download: bool::decode(r)?,
            consent: ConsentPolicy::decode(r)?,
            tiles: bool::decode(r)?,
            dark: bool::decode(r)?,
        })
    }
}

impl Encode for KeyInput {
    fn encode(&self, w: &mut Writer) {
        self.key.encode(w);
        self.code.encode(w);
        self.text.encode(w);
        self.mods.encode(w);
        self.repeat.encode(w);
        self.pressed.encode(w);
        self.clipboard.encode(w);
    }
}
impl Decode for KeyInput {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(KeyInput {
            key: String::decode(r)?,
            code: String::decode(r)?,
            text: Option::<String>::decode(r)?,
            mods: Modifiers::decode(r)?,
            repeat: bool::decode(r)?,
            pressed: bool::decode(r)?,
            clipboard: Option::<String>::decode(r)?,
        })
    }
}

impl Encode for DomRow {
    fn encode(&self, w: &mut Writer) { self.node.encode(w); self.depth.encode(w); self.label.encode(w); self.is_text.encode(w); }
}
impl Decode for DomRow {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(DomRow { node: usize::decode(r)?, depth: usize::decode(r)?, label: String::decode(r)?, is_text: bool::decode(r)? })
    }
}

impl Encode for NodeDetails {
    fn encode(&self, w: &mut Writer) { self.node.encode(w); self.styles.encode(w); self.attrs.encode(w); }
}
impl Decode for NodeDetails {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(NodeDetails { node: Option::<usize>::decode(r)?, styles: Vec::decode(r)?, attrs: Vec::decode(r)? })
    }
}

impl Encode for PageState {
    fn encode(&self, w: &mut Writer) {
        self.editing.encode(w);
        self.key_listeners.encode(w);
        self.focused.encode(w);
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        self.focus_control.encode(w);
        self.wheel_listeners.encode(w);
        self.wheel_blocking.encode(w);
        self.touch_blocking.encode(w);
        self.touch_listeners.encode(w);
        self.scroll_lock_x.encode(w);
        self.scroll_lock_y.encode(w);
        self.overscroll_kept.encode(w);
        self.has_selection.encode(w);
        self.inner_scroll_target.encode(w);
        self.blocked.encode(w);
        self.fullscreen.encode(w);
        self.media.encode(w);
        self.orientation.code().encode(w);
        self.keyboard_lock.encode(w);
        self.typed.encode(w);
        self.audible.encode(w);
        self.zoom_max.encode(w);
        self.zoom_min.encode(w);
        self.zoom_initial.encode(w);
        self.zoom_layout.encode(w);
        self.wide_viewport.encode(w);
        self.manual_scroll.encode(w);
        self.overlays_removed.encode(w);
        self.double_tap.encode(w);
        self.closable.encode(w);
    }
}
impl Decode for PageState {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(PageState {
            editing: bool::decode(r)?,
            key_listeners: bool::decode(r)?,
            focused: bool::decode(r)?,
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            focus_control: Option::decode(r)?,
            wheel_listeners: bool::decode(r)?,
            wheel_blocking: bool::decode(r)?,
            touch_blocking: bool::decode(r)?,
            touch_listeners: bool::decode(r)?,
            scroll_lock_x: bool::decode(r)?,
            scroll_lock_y: bool::decode(r)?,
            overscroll_kept: bool::decode(r)?,
            has_selection: bool::decode(r)?,
            inner_scroll_target: bool::decode(r)?,
            blocked: u64::decode(r)?,
            fullscreen: bool::decode(r)?,
            media: bool::decode(r)?,
            orientation: crate::gui::content::OrientationLock::from_code(u8::decode(r)?),
            keyboard_lock: bool::decode(r)?,
            typed: bool::decode(r)?,
            audible: bool::decode(r)?,
            zoom_max: f32::decode(r)?,
            zoom_min: f32::decode(r)?,
            zoom_initial: f32::decode(r)?,
            zoom_layout: f32::decode(r)?,
            wide_viewport: bool::decode(r)?,
            manual_scroll: bool::decode(r)?,
            overlays_removed: bool::decode(r)?,
            double_tap: bool::decode(r)?,
            closable: bool::decode(r)?,
        })
    }
}

impl Encode for ConsentEvent {
    fn encode(&self, w: &mut Writer) {
        self.host.encode(w);
        self.url.encode(w);
        self.outcome.encode(w);
        self.choice.encode(w);
        self.button.encode(w);
        self.vendor.encode(w);
        self.in_frame.encode(w);
        self.steps.encode(w);
    }
}
impl Decode for ConsentEvent {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(ConsentEvent {
            host: String::decode(r)?,
            url: String::decode(r)?,
            outcome: ConsentOutcome::decode(r)?,
            choice: Choice::decode(r)?,
            button: String::decode(r)?,
            vendor: Option::<String>::decode(r)?,
            in_frame: bool::decode(r)?,
            steps: Vec::decode(r)?,
        })
    }
}

impl Encode for IconCandidate {
    fn encode(&self, w: &mut Writer) { self.url.encode(w); self.size.encode(w); }
}
impl Decode for IconCandidate {
    fn decode(r: &mut Reader) -> Result<Self, WireError> { Ok(IconCandidate { url: Url::decode(r)?, size: Option::<u32>::decode(r)? }) }
}

impl Encode for PageLinks {
    fn encode(&self, w: &mut Writer) { self.page.encode(w); self.title.encode(w); self.manifest.encode(w); self.icons.encode(w); }
}
impl Decode for PageLinks {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(PageLinks { page: Url::decode(r)?, title: String::decode(r)?, manifest: Option::<Url>::decode(r)?, icons: Vec::decode(r)? })
    }
}

// ------------------------------------------------------- favicon (raster)

/// An icon as raster RGBA, or none when it has no usable raster (broken,
/// empty or inconsistent). Vector and animated images send the pixels they
/// currently show.
fn encode_icon(icon: &Option<Arc<Image>>, w: &mut Writer) {
    let raster = icon.as_ref().filter(|i| !i.broken && i.width > 0 && i.height > 0 && i.width <= MAX_DIMENSION && i.height <= MAX_DIMENSION).and_then(|i| {
        let len = i.width as usize * i.height as usize * 4;
        [i.pixels(), i.rgba.as_slice()].into_iter().find(|p| p.len() == len).map(|p| (i, p))
    });
    match raster {
        None => w.u8(0),
        Some((i, pixels)) => {
            w.u8(1);
            w.u32(i.width);
            w.u32(i.height);
            w.u32(i.natural_width);
            w.u32(i.natural_height);
            w.byte_vec(pixels);
        }
    }
}

fn decode_icon(r: &mut Reader) -> Result<Option<Arc<Image>>, WireError> {
    match r.u8()? {
        0 => Ok(None),
        1 => {
            let (width, height, natural_width, natural_height) = (r.u32()?, r.u32()?, r.u32()?, r.u32()?);
            if width == 0 || height == 0 || width > MAX_DIMENSION || height > MAX_DIMENSION { return Err(WireError::Invalid("icon size")); }
            let rgba = r.byte_vec()?;
            if rgba.len() as u64 != width as u64 * height as u64 * 4 { return Err(WireError::Invalid("icon pixels")); }
            Ok(Some(Arc::new(Image {
                width, height, rgba: Arc::new(rgba), video_frame: false, natural_width, natural_height,
                frame_raster: false, anim: None, broken: false, no_ratio: false, vector: None, unoriented: None, source: None, access: None,
            })))
        }
        _ => Err(WireError::Invalid("option")),
    }
}

// ----------------------------------------------------------------- frames

impl Encode for Length {
    fn encode(&self, w: &mut Writer) {
        match self {
            Length::Px(v) => { w.tag(0); v.encode(w); }
            Length::Percent(v) => { w.tag(1); v.encode(w); }
            Length::Auto => w.tag(2),
            Length::Calc(a, b) => { w.tag(3); a.encode(w); b.encode(w); }
            Length::MinContent => w.tag(4),
            Length::MaxContent => w.tag(5),
            Length::FitContent => w.tag(6),
            // An index into a table of this process: meaningless elsewhere.
            Length::Math(_) => w.tag(2),
        }
    }
}
impl Decode for Length {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        match r.tag()? {
            0 => Ok(Length::Px(f32::decode(r)?)),
            1 => Ok(Length::Percent(f32::decode(r)?)),
            2 => Ok(Length::Auto),
            3 => Ok(Length::Calc(f32::decode(r)?, f32::decode(r)?)),
            4 => Ok(Length::MinContent),
            5 => Ok(Length::MaxContent),
            6 => Ok(Length::FitContent),
            t => Err(WireError::Tag("Length", t)),
        }
    }
}

impl Encode for StickyPatch {
    fn encode(&self, w: &mut Writer) {
        self.item.encode(w);
        self.scope.encode(w);
        self.margin_rect.encode(w);
        self.border_rect.encode(w);
        self.cb.encode(w);
        self.inset.top.encode(w);
        self.inset.right.encode(w);
        self.inset.bottom.encode(w);
        self.inset.left.encode(w);
        self.bounds.encode(w);
        self.port.encode(w);
    }
}
impl Decode for StickyPatch {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(StickyPatch {
            item: usize::decode(r)?,
            scope: u32::decode(r)?,
            margin_rect: Rect::decode(r)?,
            border_rect: Rect::decode(r)?,
            cb: Rect::decode(r)?,
            inset: Edges { top: Length::decode(r)?, right: Length::decode(r)?, bottom: Length::decode(r)?, left: Length::decode(r)? },
            bounds: Rect::decode(r)?,
            port: Option::<Rect>::decode(r)?,
        })
    }
}

impl Encode for LayerMotion {
    fn encode(&self, w: &mut Writer) {
        match self {
            LayerMotion::Fixed => w.tag(0),
            LayerMotion::Scroll => w.tag(1),
            LayerMotion::Sticky { patch, viewport, at } => {
                // The math table belongs to the renderer. Resolve only these
                // insets, with the same axis bases as sticky_offset_for.
                let mut patch = *patch;
                let resolve = |value: Length, base: f32| match value {
                    Length::Math(_) => value.resolve(base).filter(|v| v.is_finite()).map_or(Length::Auto, Length::Px),
                    other => other,
                };
                patch.inset.top = resolve(patch.inset.top, viewport.1);
                patch.inset.bottom = resolve(patch.inset.bottom, viewport.1);
                patch.inset.left = resolve(patch.inset.left, viewport.0);
                patch.inset.right = resolve(patch.inset.right, viewport.0);
                w.tag(2);
                patch.encode(w);
                viewport.encode(w);
                at.encode(w);
            }
        }
    }
}
impl Decode for LayerMotion {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        match r.tag()? {
            0 => Ok(LayerMotion::Fixed),
            1 => Ok(LayerMotion::Scroll),
            2 => Ok(LayerMotion::Sticky { patch: StickyPatch::decode(r)?, viewport: <(f32, f32)>::decode(r)?, at: <(f32, f32)>::decode(r)? }),
            t => Err(WireError::Tag("LayerMotion", t)),
        }
    }
}

impl Encode for PageLayer {
    fn encode(&self, w: &mut Writer) {
        self.motion.encode(w);
        let bands = self.band_list();
        w.len(bands.len());
        for (bounds, band) in bands {
            bounds.encode(w);
            let (width, pixels) = band.parts();
            w.len(width);
            w.u32_vec(pixels);
        }
    }
}
impl Decode for PageLayer {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        read_layer(r, usize::MAX, usize::MAX)
    }
}

fn read_layer(r: &mut Reader, mut bytes: usize, max_bands: usize) -> Result<PageLayer, WireError> {
    let motion = LayerMotion::decode(r)?;
    // Each band takes at least a rect (16 bytes), a width and a length.
    let n = r.len(32)?;
    if n > max_bands { return Err(WireError::Length(n as u64)); }
    let mut bands = Vec::with_capacity(n.min(64));
    for _ in 0..n {
        let bounds = Rect::decode(r)?;
        let width = r.len(0)?;
        if width == 0 || width > MAX_DIMENSION as usize { return Err(WireError::Invalid("layer width")); }
        let pixels = r.u32_vec_bounded(bytes / 4)?;
        bytes -= pixels.len() * 4;
        let band = RasterForeground::from_parts(width, pixels).ok_or(WireError::Invalid("layer band"))?;
        bands.push((bounds, band));
    }
    PageLayer::from_bands(motion, bands).ok_or(WireError::Invalid("layer bands"))
}

/// Most mattes, their run bytes together, pixels of one, and occluders of one
/// a frame may carry: a renderer is not trusted with the browser's memory.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
const MAX_MATTES: usize = 64;
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
const MAX_MATTE_BYTES: usize = 64 * 1024 * 1024;
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
const MAX_MATTE_PIXELS: u64 = 16 * 1024 * 1024;
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
const MAX_OCCLUDERS: usize = 256;
/// Largest magnitude of an entry of a matte's transform.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
const MAX_XFORM: f32 = 1.0e7;

/// A matte plane as its runs, `end, word` per run.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
fn encode_runs(p: &rabbithole_engine::MattePixels, w: &mut Writer) {
    let flat: Vec<u32> = p.runs().iter().flat_map(|&(end, word)| [end, word]).collect();
    w.u32_vec(&flat);
}

/// Decode a matte plane of exactly `area` pixels: runs whose ends strictly
/// increase from above zero to `area`. `left` is what the frame may still take (bytes).
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
fn decode_runs(r: &mut Reader, area: u64, left: &mut usize, what: &'static str) -> Result<rabbithole_engine::MattePixels, WireError> {
    let flat = r.u32_vec_bounded(*left / 4)?;
    *left -= flat.len() * 4;
    if flat.len() % 2 != 0 { return Err(WireError::Invalid(what)); }
    let runs: Vec<(u32, u32)> = flat.chunks_exact(2).map(|c| (c[0], c[1])).collect();
    let pixels = rabbithole_engine::MattePixels::from_runs(runs).ok_or(WireError::Invalid(what))?;
    if pixels.len() as u64 != area { return Err(WireError::Invalid(what)); }
    Ok(pixels)
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
fn encode_mattes(mattes: &[rabbithole_engine::RemoteMatte], w: &mut Writer) {
    w.len(mattes.len());
    for m in mattes {
        m.id.encode(w);
        w.u32(m.offset.0 as u32);
        w.u32(m.offset.1 as u32);
        w.u32(m.width);
        w.u32(m.height);
        encode_runs(&m.pixels, w);
        m.tint.is_some().encode(w);
        if let Some(tint) = &m.tint { encode_runs(tint, w); }
        w.len(m.occluders.len());
        for &(x, y, ow, oh) in &m.occluders {
            w.u32(x as u32);
            w.u32(y as u32);
            w.u32(ow);
            w.u32(oh);
        }
        m.xform.is_some().encode(w);
        if let Some(a) = &m.xform { for v in a { w.u32(v.to_bits()); } }
        w.u8(m.through as u8);
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
fn decode_mattes(r: &mut Reader) -> Result<Vec<rabbithole_engine::RemoteMatte>, WireError> {
    // Each matte takes at least an id, an offset, a size and three lengths.
    let n = r.len(8 + 8 + 8 + 8 + 8 + 1 + 8)?;
    if n > MAX_MATTES { return Err(WireError::Length(n as u64)); }
    let mut left = MAX_MATTE_BYTES;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let id = u64::decode(r)?;
        let offset = (r.u32()? as i32, r.u32()? as i32);
        let (width, height) = (r.u32()?, r.u32()?);
        let area = u64::from(width) * u64::from(height);
        if area > MAX_MATTE_PIXELS { return Err(WireError::Invalid("matte size")); }
        let pixels = decode_runs(r, area, &mut left, "matte pixels")?;
        let tint = if bool::decode(r)? { Some(decode_runs(r, area, &mut left, "matte tint")?) } else { None };
        let count = r.len(16)?;
        if count > MAX_OCCLUDERS { return Err(WireError::Length(count as u64)); }
        let mut occluders = Vec::with_capacity(count);
        for _ in 0..count {
            occluders.push((r.u32()? as i32, r.u32()? as i32, r.u32()?, r.u32()?));
        }
        let xform = if bool::decode(r)? {
            let mut a = [0f32; 6];
            for v in &mut a { *v = f32::from_bits(r.u32()?); }
            // A hostile map must not overflow the browser's sampling arithmetic.
            if !a.iter().all(|v| v.is_finite() && v.abs() < MAX_XFORM) { return Err(WireError::Invalid("matte transform")); }
            Some(a)
        } else { None };
        let through = match r.u8()? {
            0 => rabbithole_engine::MatteThrough::No,
            1 => rabbithole_engine::MatteThrough::Clear,
            2 => rabbithole_engine::MatteThrough::Blind,
            _ => return Err(WireError::Invalid("matte through")),
        };
        out.push(rabbithole_engine::RemoteMatte { id, offset, width, height, pixels, tint, occluders, xform, through });
    }
    Ok(out)
}

fn encode_backdrop(b: Backdrop, w: &mut Writer) {
    w.u8(match b {
        Backdrop::Opaque => 0,
        Backdrop::Clear { dark: false } => 1,
        Backdrop::Clear { dark: true } => 2,
    });
}

fn decode_frame_backdrop(r: &mut Reader) -> Result<Backdrop, WireError> {
    match r.u8()? {
        0 => Ok(Backdrop::Opaque),
        1 => Ok(Backdrop::Clear { dark: false }),
        2 => Ok(Backdrop::Clear { dark: true }),
        _ => Err(WireError::Invalid("frame backdrop")),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
fn encode_unders(unders: &[rabbithole_engine::RemoteUnder], w: &mut Writer) {
    w.len(unders.len());
    for u in unders {
        u.id.encode(w);
        w.u32(u32::from(u.layer));
        w.len(u.pieces.len());
        for p in &u.pieces {
            p.stamp.encode(w);
            w.u32(p.offset.0 as u32);
            w.u32(p.offset.1 as u32);
            w.u32(p.width);
            w.u32(p.height);
        }
    }
}

/// What lies under the frames, in pieces named by their stamps: the pixels of
/// each came before in a message of its own ([`encode_under_pixels`]) and are
/// left empty here. The limits are those the page's side keeps to.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
fn decode_unders(r: &mut Reader) -> Result<Vec<rabbithole_engine::RemoteUnder>, WireError> {
    use rabbithole_engine::{RemoteUnder, UnderPiece, MAX_UNDER_FRAMES, MAX_UNDER_PIECES, UNDER_PIECE};
    let n = r.len(8 + 4 + 8)?;
    if n > MAX_UNDER_FRAMES { return Err(WireError::Length(n as u64)); }
    let mut left = MAX_UNDER_PIECES;
    let mut out = Vec::with_capacity(n);
    let mut seen = std::collections::HashSet::with_capacity(n);
    for _ in 0..n {
        let id = u64::decode(r)?;
        if !seen.insert(id) { return Err(WireError::Invalid("duplicate under")); }
        let layer = u16::try_from(r.u32()?).map_err(|_| WireError::Invalid("under layer"))?;
        let count = r.len(8 + 8 + 8)?;
        if count > left { return Err(WireError::Length(count as u64)); }
        left -= count;
        let mut pieces = Vec::with_capacity(count);
        for _ in 0..count {
            let stamp = u64::decode(r)?;
            let offset = (r.u32()? as i32, r.u32()? as i32);
            let (width, height) = (r.u32()?, r.u32()?);
            // (A piece may stand out of its window on each side.)
            let near = |v: i32| (-(UNDER_PIECE as i32)..=MAX_DIMENSION as i32).contains(&v);
            if !(1..=UNDER_PIECE).contains(&width) || !(1..=UNDER_PIECE).contains(&height) || !near(offset.0) || !near(offset.1) {
                return Err(WireError::Invalid("under placement"));
            }
            pieces.push(UnderPiece { stamp, offset, width, height, pixels: Default::default() });
        }
        out.push(RemoteUnder { id, layer, pieces });
    }
    Ok(out)
}

/// A patch names a layer the frame can have: a tile frame has more layers than
/// bands (its tile layers).
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
fn check_unders(unders: &[rabbithole_engine::RemoteUnder], layers: usize, (width, height): (u32, u32)) -> Result<(), WireError> {
    let layers = layers + if width == 0 || height == 0 { MAX_LAYERS } else { 0 };
    if unders.iter().any(|u| usize::from(u.layer) > layers) { return Err(WireError::Invalid("under layer")); }
    Ok(())
}

/// The pixels of one piece of what lies under a frame.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
pub(super) fn encode_under_pixels(pixels: &rabbithole_engine::MattePixels, w: &mut Writer) {
    w.u32(pixels.len() as u32);
    encode_runs(pixels, w);
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
pub(super) fn decode_under_pixels(r: &mut Reader) -> Result<rabbithole_engine::MattePixels, WireError> {
    let area = r.u32()?;
    let most = rabbithole_engine::UNDER_PIECE * rabbithole_engine::UNDER_PIECE;
    if area == 0 || area > most { return Err(WireError::Invalid("under size")); }
    let pixels = decode_runs(r, u64::from(area), &mut (most as usize * 8), "under pixels")?;
    // Premultiplied.
    let sound = |p: u32| { let a = p >> 24; (p >> 16 & 0xff) <= a && (p >> 8 & 0xff) <= a && (p & 0xff) <= a };
    if !pixels.runs().iter().all(|&(_, p)| sound(p)) { return Err(WireError::Invalid("under alpha")); }
    Ok(pixels)
}

/// What a frame holds besides its pixels fits here, nearly always.
const FRAME_SLACK: usize = 64 << 10;

/// Encode a frame. With `pixels == false` the canvas pixels are left out
/// (only its size is written): the transport delivers them through shared
/// memory and hands them to [`decode_frame`]. `video` and `raster_timing`
/// are never encoded.
pub fn encode_frame(frame: &Frame, w: &mut Writer, pixels: bool) {
    // The bands of its layers travel in the message (megabytes, on each paint): grown band by band,
    // the buffer left a chain of ever larger blocks behind.
    let bands: usize = frame.layers.iter().flat_map(|l| l.band_list()).map(|(_, b)| std::mem::size_of_val(b.parts().1)).sum();
    let bytes = bands + if pixels { std::mem::size_of_val(&frame.canvas.data[..]) } else { 0 };
    if bytes > 0 { w.buf.reserve(bytes + FRAME_SLACK); }
    frame.seq.encode(w);
    frame.origin.encode(w);
    frame.scale.encode(w);
    frame.scroll.encode(w);
    #[cfg(target_os = "android")]
    let mode = mobile::Mode::for_frame(frame.hold_scroll, &frame.layers);
    #[cfg(target_os = "android")]
    mode.encode(w);
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    {
        frame.remote_revision.encode(w);
        encode_mattes(&frame.mattes, w);
    }
    encode_backdrop(frame.backdrop, w);
    frame.content.encode(w);
    frame.min_scroll_x.encode(w);
    frame.background.encode(w);
    frame.scroll_containers.as_slice().encode(w);
    encode_touch_areas(&frame.touch_areas, w);
    frame.blocked_buttons.as_slice().encode(w);
    #[cfg(target_os = "android")]
    mode.write_layers(&frame.layers, w);
    #[cfg(not(target_os = "android"))]
    {
        w.len(frame.layers.len());
        for layer in &frame.layers { layer.encode(w); }
    }
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    encode_unders(&frame.unders, w);
    w.u32(frame.canvas.width);
    w.u32(frame.canvas.height);
    pixels.encode(w);
    if pixels { w.u32_vec(&frame.canvas.data); }
}

/// Decode a frame. If the message carries the pixels they are used;
/// otherwise `canvas` must be given and match the encoded size.
pub fn decode_frame(r: &mut Reader, canvas: Option<Arc<Pixels>>) -> Result<Frame, WireError> {
    decode_frame_with(r, |_, _| canvas)
}

/// Like [`decode_frame`], but the canvas is made from the encoded size
/// (`canvas_for(width, height)`), for pixels that live in shared memory.
pub fn decode_frame_with(r: &mut Reader, canvas_for: impl FnOnce(u32, u32) -> Option<Arc<Pixels>>) -> Result<Frame, WireError> {
    decode_frame_payload(r, canvas_for, true)
}

/// The chunk protocol already supplied the pixel storage. Reject a second
/// inline image before allocating or decoding its payload.
#[cfg(target_os = "macos")]
pub fn decode_chunked_frame(r: &mut Reader, canvas: impl FnOnce(u32, u32) -> Option<Arc<Pixels>>) -> Result<Frame, WireError> {
    decode_frame_payload(r, canvas, false)
}

fn decode_frame_payload(r: &mut Reader, canvas_for: impl FnOnce(u32, u32) -> Option<Arc<Pixels>>, inline: bool) -> Result<Frame, WireError> {
    let seq = u64::decode(r)?;
    let origin = <(f32, f32)>::decode(r)?;
    let scale = f32::decode(r)?;
    let scroll = <(f32, f32)>::decode(r)?;
    #[cfg(target_os = "android")]
    let mode = mobile::Mode::decode(r)?;
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    let (remote_revision, mattes) = (u64::decode(r)?, decode_mattes(r)?);
    let backdrop = decode_frame_backdrop(r)?;
    let content = <(f32, f32)>::decode(r)?;
    let min_scroll_x = Frame::sanitize_min_scroll_x(f32::decode(r)?);
    let background = Color::decode(r)?;
    let scroll_containers = Vec::<(Rect, bool, bool, bool)>::decode(r)?;
    let touch_areas = decode_touch_areas(r)?;
    let blocked_buttons = Vec::<(Rect, bool)>::decode(r)?;
    #[cfg(target_os = "android")]
    let layers = mode.read_layers(r)?;
    #[cfg(not(target_os = "android"))]
    let layers = {
        // Each layer takes at least a tag and a count.
        let n = r.len(12)?;
        let mut layers = Vec::with_capacity(n.min(64));
        for _ in 0..n { layers.push(Arc::new(PageLayer::decode(r)?)); }
        layers
    };
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    let unders = decode_unders(r)?;
    let (width, height) = (r.u32()?, r.u32()?);
    if width > MAX_DIMENSION || height > MAX_DIMENSION { return Err(WireError::Invalid("frame size")); }
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    check_unders(&unders, layers.len(), (width, height))?;
    let canvas = if bool::decode(r)? {
        if !inline { return Err(WireError::Invalid("inline pixels in credited frame")); }
        let data = r.u32_vec()?;
        if data.len() as u64 != width as u64 * height as u64 { return Err(WireError::Invalid("frame pixels")); }
        Arc::new(Pixels { width, height, data: data.into() })
    } else {
        let canvas = canvas_for(width, height).ok_or(WireError::Invalid("frame canvas"))?;
        if (canvas.width, canvas.height) != (width, height) || canvas.data.len() as u64 != width as u64 * height as u64 {
            return Err(WireError::Invalid("frame canvas size"));
        }
        canvas
    };
    Ok(Frame {
        #[cfg(target_os = "android")]
        hold_scroll: mode == mobile::Mode::Held,
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        remote_revision,
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        mattes: Arc::new(mattes),
        backdrop,
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        unders: Arc::new(unders),
        seq, video: Vec::new(), layers, raster_timing: None, canvas, tiles: None, origin, scale, scroll, content, min_scroll_x, background, scroll_containers: Arc::new(scroll_containers), touch_areas: Arc::new(touch_areas), blocked_buttons: Arc::new(blocked_buttons),
    })
}

/// The areas a touch can be cancelled in or `touch-action` forbids a pan:
/// at most `MAX_TOUCH_AREAS`, all of them numbers.
fn encode_touch_areas(t: &rabbithole_engine::TouchAreas, w: &mut Writer) {
    t.everywhere.encode(w);
    t.action.encode(w);
    t.action_unknown.encode(w);
    w.len(t.areas.len());
    for a in &t.areas {
        a.rect.encode(w);
        a.fixed.encode(w);
        a.listener.encode(w);
        a.action.encode(w);
        a.unknown.encode(w);
    }
    t.start_everywhere.encode(w);
    w.len(t.starts.len());
    for (rect, fixed) in &t.starts {
        rect.encode(w);
        fixed.encode(w);
    }
}

fn decode_touch_areas(r: &mut Reader) -> Result<rabbithole_engine::TouchAreas, WireError> {
    let pans = |r: &mut Reader| -> Result<u8, WireError> {
        let bits = u8::decode(r)?;
        if bits > crate::gui::touch::TOUCH_ACTION_AUTO { return Err(WireError::Invalid("touch action")); }
        Ok(bits)
    };
    let everywhere = bool::decode(r)?;
    let action = pans(r)?;
    let action_unknown = bool::decode(r)?;
    // Each area takes four floats and four bytes.
    let n = r.len(20)?;
    if n > rabbithole_engine::MAX_TOUCH_AREAS { return Err(WireError::Invalid("touch areas")); }
    let mut areas = Vec::with_capacity(n);
    for _ in 0..n {
        let rect = Rect::decode(r)?;
        if ![rect.x, rect.y, rect.w, rect.h].iter().all(|v| v.is_finite()) { return Err(WireError::Invalid("touch area")); }
        let (fixed, listener) = (bool::decode(r)?, bool::decode(r)?);
        areas.push(rabbithole_engine::TouchArea { rect, fixed, listener, action: pans(r)?, unknown: bool::decode(r)? });
    }
    let start_everywhere = bool::decode(r)?;
    let n = r.len(17)?;
    if n > rabbithole_engine::MAX_TOUCH_AREAS { return Err(WireError::Invalid("touch areas")); }
    let mut starts = Vec::with_capacity(n);
    for _ in 0..n {
        let (rect, fixed) = <(Rect, bool)>::decode(r)?;
        if ![rect.x, rect.y, rect.w, rect.h].iter().all(|v| v.is_finite()) { return Err(WireError::Invalid("touch area")); }
        starts.push((rect, fixed));
    }
    Ok(rabbithole_engine::TouchAreas { everywhere, action, action_unknown, areas, starts, start_everywhere })
}

// ------------------------------------------------------------------- tiles

use crate::gui::content::tiles::{key_in_window, patch_rect_valid, tree_valid, PatchRect, LayerInfo, LayerProps, LayerTree, TileKey, TileLayerKind, MAX_LAYERS, MAX_TILES};

/// What a tile is on the wire: nothing new (the browser holds this
/// generation), one colour, or a slot of a tile buffer the browser granted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WireTileData {
    Unchanged,
    Solid(u32),
    Slot { buffer: u32, slot: u32 },
}

/// The part of a tile a slot's pixels differ from generation `base` in (the
/// receiver may hold that generation): see [`PatchStep`](crate::gui::content::tiles::PatchStep).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WirePatch {
    pub base: u64,
    pub rect: PatchRect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WireTile {
    pub key: TileKey,
    pub gen: u64,
    pub data: WireTileData,
    /// Only for a slot's pixels; not trusted: a rectangle outside the tile or
    /// a base that is not older than the generation reads as `None`.
    pub patch: Option<WirePatch>,
}

/// Bytes a tile takes at least on the wire (layer, column, row, generation, tag).
const WIRE_TILE_MIN: usize = 2 + 4 + 4 + 8 + 1 + 1;
/// Bytes a layer takes on the wire.
const WIRE_LAYER_BYTES: usize = 2 + 1 + 8 + 8 + 8 + 1 + 1 + 1 + 1;

/// Write the tile part of a tile frame: the layer tree and one entry per tile.
pub fn encode_tiles(tree: &LayerTree, tiles: &[WireTile], w: &mut Writer) {
    tree.scale.encode(w);
    tree.background.encode(w);
    w.len(tree.layers.len());
    for l in &tree.layers {
        w.bytes(&l.id.to_le_bytes());
        w.u8(match l.kind { TileLayerKind::Base => 0, TileLayerKind::Fixed => 1, TileLayerKind::Sticky => 2, TileLayerKind::Scroller => 3, TileLayerKind::Animated => 4, TileLayerKind::Detail { .. } => 5 });
        if let TileLayerKind::Detail { scale, loose } = l.kind { w.u32(scale); loose.encode(w); }
        l.origin_dev.encode(w);
        l.size_dev.encode(w);
        l.offset_dev.encode(w);
        l.opaque.encode(w);
        match &l.props {
            None => w.u8(0),
            Some(p) => {
                w.u8(1);
                for v in p.transform { v.encode(w); }
                p.opacity.encode(w);
            }
        }
        match &l.backdrop {
            None => w.u8(0),
            Some(b) => {
                w.u8(1);
                for v in [b.x, b.y, b.w, b.h] { w.u32(v); }
                w.len(b.filters.len());
                for f in &b.filters { encode_plain_filter(f, w); }
                w.len(b.cover.len());
                for &(n, v) in &b.cover { w.u32(n); w.u8(v); }
            }
        }
        match &l.sticky {
            None => w.u8(0),
            Some(a) => {
                w.u8(1);
                a.border.encode(w);
                a.margin.encode(w);
                a.container.encode(w);
                a.viewport.encode(w);
                for v in a.inset { v.encode(w); }
            }
        }
    }
    w.len(tiles.len());
    for t in tiles {
        w.bytes(&t.key.layer.to_le_bytes());
        t.key.col.encode(w);
        t.key.row.encode(w);
        w.u64(t.gen);
        match t.data {
            WireTileData::Unchanged => w.u8(0),
            WireTileData::Solid(p) => { w.u8(1); w.u32(p); }
            WireTileData::Slot { buffer, slot } => { w.u8(2); w.u32(buffer); w.u32(slot); }
        }
        match t.patch {
            None => w.u8(0),
            Some(p) => {
                w.u8(1);
                w.u64(p.base);
                for v in [p.rect.0, p.rect.1, p.rect.2, p.rect.3] { w.bytes(&v.to_le_bytes()); }
            }
        }
    }
}

/// Read the tile part of a tile frame. Strict: layers numbered in order and
/// in range, windows of sane size, at most [`MAX_TILES`] tiles with keys
/// strictly increasing and inside their layer's window, known tags only.
/// Slots and generations are checked by the caller against what it granted
/// and holds.
pub fn decode_tiles(r: &mut Reader) -> Result<(LayerTree, Vec<WireTile>), WireError> {
    let scale = f32::decode(r)?;
    let background = Color::decode(r)?;
    let n = r.len(WIRE_LAYER_BYTES)?;
    if n == 0 || n > MAX_LAYERS { return Err(WireError::Invalid("tile layers")); }
    let mut layers = Vec::with_capacity(n);
    for _ in 0..n {
        let id = u16::decode(r)?;
        let kind = match r.u8()? {
            0 => TileLayerKind::Base,
            1 => TileLayerKind::Fixed,
            2 => TileLayerKind::Sticky,
            3 => TileLayerKind::Scroller,
            4 => TileLayerKind::Animated,
            5 => TileLayerKind::Detail { scale: r.u32()?, loose: bool::decode(r)? },
            t => return Err(WireError::Tag("TileLayerKind", t as u32)),
        };
        let (origin_dev, size_dev, offset_dev, opaque) = (<(i32, i32)>::decode(r)?, <(u32, u32)>::decode(r)?, <(i32, i32)>::decode(r)?, bool::decode(r)?);
        let props = match r.u8()? {
            0 => None,
            1 => {
                let mut transform = [0.0f32; 6];
                for v in &mut transform { *v = f32::decode(r)?; }
                Some(LayerProps { transform, opacity: f32::decode(r)? })
            }
            t => return Err(WireError::Tag("LayerProps", t as u32)),
        };
        let backdrop = match r.u8()? {
            0 => None,
            1 => {
                let (x, y, w, h) = (r.u32()?, r.u32()?, r.u32()?, r.u32()?);
                let n = r.len(5)?;
                if n > MAX_LIVE_FILTERS { return Err(WireError::Length(n as u64)); }
                let filters = (0..n).map(|_| decode_plain_filter(r)).collect::<Result<Vec<_>, _>>()?;
                let n = r.len(5)?;
                if n > MAX_COVER_RUNS { return Err(WireError::Length(n as u64)); }
                let mut cover = Vec::with_capacity(n);
                for _ in 0..n { cover.push((r.u32()?, r.u8()?)); }
                Some(Arc::new(LiveBackdrop { x, y, w, h, filters, cover }))
            }
            t => return Err(WireError::Tag("LiveBackdrop", t as u32)),
        };
        let sticky = match r.u8()? {
            0 => None,
            1 => {
                let mut a = StickyAnchor { border: Rect::decode(r)?, margin: Rect::decode(r)?, container: Rect::decode(r)?, viewport: <(f32, f32)>::decode(r)?, inset: [None; 4] };
                for inset in &mut a.inset { *inset = Option::<f32>::decode(r)?; }
                Some(a)
            }
            t => return Err(WireError::Tag("StickyAnchor", t as u32)),
        };
        layers.push(LayerInfo { id, kind, origin_dev, size_dev, offset_dev, opaque, sticky, props, backdrop });
    }
    let tree = LayerTree { layers, scale, background };
    if !tree_valid(&tree) { return Err(WireError::Invalid("tile layer tree")); }
    let count = r.len(WIRE_TILE_MIN)?;
    if count > MAX_TILES { return Err(WireError::Invalid("tile count")); }
    let mut tiles: Vec<WireTile> = Vec::with_capacity(count);
    for _ in 0..count {
        let key = TileKey { layer: u16::decode(r)?, col: i32::decode(r)?, row: i32::decode(r)? };
        if !key_in_window(&tree, key) { return Err(WireError::Invalid("tile key")); }
        if tiles.last().is_some_and(|p| p.key >= key) { return Err(WireError::Invalid("tile order")); }
        let gen = r.u64()?;
        let data = match r.u8()? {
            0 => WireTileData::Unchanged,
            1 => WireTileData::Solid(r.u32()?),
            2 => WireTileData::Slot { buffer: r.u32()?, slot: r.u32()? },
            t => return Err(WireError::Tag("WireTileData", t as u32)),
        };
        let patch = match r.u8()? {
            0 => None,
            1 => {
                let base = r.u64()?;
                let rect = (u16::decode(r)?, u16::decode(r)?, u16::decode(r)?, u16::decode(r)?);
                (matches!(data, WireTileData::Slot { .. }) && base < gen && patch_rect_valid(rect)).then_some(WirePatch { base, rect })
            }
            t => return Err(WireError::Tag("WirePatch", t as u32)),
        };
        tiles.push(WireTile { key, gen, data, patch });
    }
    Ok((tree, tiles))
}

// ------------------------------------------------------------------- video

/// Largest width or height of a video picture a renderer may send.
pub const MAX_VIDEO_DIMENSION: u32 = 8192;
/// Largest video picture (RGBA bytes): 4096 x 8192 pixels.
pub const MAX_VIDEO_BYTES: usize = 128 * 1024 * 1024;
/// Most partially covered pixels a video plane lists.
const MAX_VIDEO_EDGES: usize = 1 << 18;
/// Most pixels of the page foreground over a video.
const MAX_VIDEO_FOREGROUND: usize = 1 << 24;

/// Is `(width, height)` a picture size the browser accepts?
pub fn video_size_ok(width: u32, height: u32) -> bool {
    width >= 1 && height >= 1 && width <= MAX_VIDEO_DIMENSION && height <= MAX_VIDEO_DIMENSION
        && (width as usize).saturating_mul(height as usize).saturating_mul(4) <= MAX_VIDEO_BYTES
}

/// The video of a frame: which stream shows it, the size of its pictures and
/// where the pictures go.
pub struct VideoInfo {
    pub stream: u32,
    pub size: (u32, u32),
    pub plane: VideoPlane,
}

impl Encode for VideoInfo {
    fn encode(&self, w: &mut Writer) {
        w.u32(self.stream);
        w.u32(self.size.0);
        w.u32(self.size.1);
        let p = &self.plane;
        p.dest.encode(w);
        p.src.encode(w);
        p.clip.encode(w);
        p.pixelated.encode(w);
        match &p.foreground {
            Some(f) => {
                w.u8(1);
                let (width, pixels) = f.parts();
                w.len(width);
                w.u32_vec(pixels);
            }
            None => w.u8(0),
        }
        w.len(p.edges().len());
        for &(x, y, color) in p.edges() {
            w.u32(x);
            w.u32(y);
            w.u32(color);
        }
        w.len(p.clipped().len());
        for &(x, y, color, coverage) in p.clipped() {
            w.u32(x);
            w.u32(y);
            w.u32(color);
            w.u8(coverage);
        }
        p.device_clip().encode(w);
        p.raster_offset_y().encode(w);
        // Boxes with a `url()` or `drop-shadow()` filter never reach a plane.
        w.len(p.backdrops().len());
        for b in p.backdrops() {
            b.rect.encode(w);
            for (h, v) in b.radii { h.encode(w); v.encode(w); }
            w.len(b.filters.len());
            for f in &b.filters { encode_plain_filter(f, w); }
        }
        // A group filter holds pixel-wise functions only (no blur, shadow or url).
        match p.group_filter() {
            Some(g) => {
                w.u8(1);
                w.len(g.filters.len());
                for f in &g.filters {
                    let (tag, v) = match f {
                        FilterOp::Brightness(v) => (1u8, *v), FilterOp::Contrast(v) => (2, *v),
                        FilterOp::Grayscale(v) => (3, *v), FilterOp::Sepia(v) => (4, *v), FilterOp::Saturate(v) => (5, *v),
                        FilterOp::HueRotate(v) => (6, *v), FilterOp::Invert(v) => (7, *v), FilterOp::Opacity(v) => (8, *v),
                        FilterOp::Blur(_) | FilterOp::DropShadow { .. } | FilterOp::Url(_) => (255, 0.0),
                    };
                    w.u8(tag);
                    v.encode(w);
                }
                match &g.inner {
                    Some(f) => {
                        w.u8(1);
                        let (width, pixels) = f.parts();
                        w.len(width);
                        w.u32_vec(pixels);
                    }
                    None => w.u8(0),
                }
            }
            None => w.u8(0),
        }
    }
}

/// A filter function of one number.
fn decode_plain_filter(r: &mut Reader) -> Result<FilterOp, WireError> {
    let tag = r.u8()?;
    let v = f32::decode(r)?;
    let f = match tag {
        0 => FilterOp::Blur(v), 1 => FilterOp::Brightness(v), 2 => FilterOp::Contrast(v), 3 => FilterOp::Grayscale(v),
        4 => FilterOp::Sepia(v), 5 => FilterOp::Saturate(v), 6 => FilterOp::HueRotate(v), 7 => FilterOp::Invert(v),
        8 => FilterOp::Opacity(v), _ => return Err(WireError::Invalid("backdrop filter tag")),
    };
    if !filter_in_range(&f) { return Err(WireError::Invalid("backdrop filter")); }
    Ok(f)
}

fn encode_plain_filter(f: &FilterOp, w: &mut Writer) {
    let (tag, v) = match f {
        FilterOp::Blur(v) => (0u8, *v), FilterOp::Brightness(v) => (1, *v), FilterOp::Contrast(v) => (2, *v), FilterOp::Grayscale(v) => (3, *v),
        FilterOp::Sepia(v) => (4, *v), FilterOp::Saturate(v) => (5, *v), FilterOp::HueRotate(v) => (6, *v), FilterOp::Invert(v) => (7, *v),
        FilterOp::Opacity(v) => (8, *v),
        // (Never carried: the receiver refuses the tag.)
        FilterOp::DropShadow { .. } | FilterOp::Url(_) => (255, 0.0),
    };
    w.u8(tag);
    v.encode(w);
}

fn decode_backdrop(r: &mut Reader) -> Result<VideoBackdrop, WireError> {
    let rect = sane_rect(Rect::decode(r)?)?;
    let mut radii = [(0.0f32, 0.0f32); 4];
    for corner in &mut radii {
        let (h, v) = (f32::decode(r)?, f32::decode(r)?);
        if ![h, v].iter().all(|x| x.is_finite() && (0.0..=1e7).contains(x)) { return Err(WireError::Invalid("backdrop radii")); }
        *corner = (h, v);
    }
    let n = r.len(5)?;
    if n > 16 { return Err(WireError::Length(n as u64)); }
    let mut filters = Vec::with_capacity(n);
    for _ in 0..n {
        filters.push(decode_plain_filter(r)?);
    }
    Ok(VideoBackdrop { rect, radii, filters })
}

/// A rectangle of finite, moderate numbers.
fn sane_rect(r: Rect) -> Result<Rect, WireError> {
    if [r.x, r.y, r.w, r.h].iter().all(|v| v.is_finite() && v.abs() <= 1e7) && r.w >= 0.0 && r.h >= 0.0 {
        Ok(r)
    } else {
        Err(WireError::Invalid("video rect"))
    }
}

impl Decode for VideoInfo {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        let stream = r.u32()?;
        let size = (r.u32()?, r.u32()?);
        if !video_size_ok(size.0, size.1) { return Err(WireError::Invalid("video size")); }
        let dest = sane_rect(Rect::decode(r)?)?;
        let src = sane_rect(Rect::decode(r)?)?;
        let clip = sane_rect(Rect::decode(r)?)?;
        let pixelated = bool::decode(r)?;
        let foreground = match r.u8()? {
            0 => None,
            1 => {
                let width = r.len(0)?;
                let pixels = r.u32_vec()?;
                if width > MAX_DIMENSION as usize || pixels.len() > MAX_VIDEO_FOREGROUND { return Err(WireError::Invalid("video foreground")); }
                Some(Arc::new(RasterForeground::from_parts(width, pixels).ok_or(WireError::Invalid("video foreground"))?))
            }
            _ => return Err(WireError::Invalid("video foreground tag")),
        };
        // Each edge takes three u32.
        let n = r.len(12)?;
        if n > MAX_VIDEO_EDGES { return Err(WireError::Length(n as u64)); }
        let mut edges = Vec::with_capacity(n.min(4096));
        for _ in 0..n { edges.push((r.u32()?, r.u32()?, r.u32()?)); }
        // Pixels an irregular clip leaves uncovered: three u32 and a u8 each.
        let n = r.len(13)?;
        if n > MAX_VIDEO_EDGES { return Err(WireError::Length(n as u64)); }
        let mut clipped = Vec::with_capacity(n.min(4096));
        for _ in 0..n { clipped.push((r.u32()?, r.u32()?, r.u32()?, r.u8()?)); }
        let device_clip = sane_rect(Rect::decode(r)?)?;
        let offset = f32::decode(r)?;
        if !offset.is_finite() || offset.abs() > 1e7 { return Err(WireError::Invalid("video offset")); }
        let n = r.len(1)?;
        if n > MAX_VIDEO_BACKDROPS { return Err(WireError::Length(n as u64)); }
        let mut backdrops = Vec::with_capacity(n);
        for _ in 0..n { backdrops.push(decode_backdrop(r)?); }
        let group = match r.u8()? {
            0 => None,
            1 => {
                let n = r.len(5)?;
                if n > MAX_GROUP_FILTERS { return Err(WireError::Length(n as u64)); }
                let mut filters = Vec::with_capacity(n);
                for _ in 0..n {
                    let f = decode_plain_filter(r)?;
                    if matches!(f, FilterOp::Blur(_)) { return Err(WireError::Invalid("group filter")); }
                    filters.push(f);
                }
                let inner = match r.u8()? {
                    0 => None,
                    1 => {
                        let width = r.len(0)?;
                        let pixels = r.u32_vec()?;
                        if width > MAX_DIMENSION as usize || pixels.len() > MAX_VIDEO_FOREGROUND { return Err(WireError::Invalid("group foreground")); }
                        Some(Arc::new(RasterForeground::from_parts(width, pixels).ok_or(WireError::Invalid("group foreground"))?))
                    }
                    _ => return Err(WireError::Invalid("group foreground tag")),
                };
                Some(VideoGroupFilter { filters, inner })
            }
            _ => return Err(WireError::Invalid("group filter flag")),
        };
        Ok(VideoInfo { stream, size, plane: VideoPlane::from_parts(dest, src, clip, pixelated, foreground, edges, clipped, device_clip, offset, backdrops, group) })
    }
}

// --------------------------------------------------------------- messages


impl Encode for ToContent {
    fn encode(&self, w: &mut Writer) {
        match self {
            ToContent::Navigate { request, push_history } => { w.tag(0); request.encode(w); push_history.encode(w); }
            ToContent::ContextNavigate { id, ticket, request, replace, blank, javascript_origin } => {
                w.tag(1);
                id.encode(w);
                ticket.encode(w);
                request.encode(w);
                replace.encode(w);
                blank.encode(w);
                javascript_origin.encode(w);
            }
            ToContent::ContextMessage { id, ticket, message } => { w.tag(2); id.encode(w); ticket.encode(w); message.encode(w); }
            ToContent::LoadHtml { html, url, push_history } => { w.tag(3); html.encode(w); url.encode(w); push_history.encode(w); }
            ToContent::TraverseSameDocument(url) => { w.tag(4); url.encode(w); }
            ToContent::Stop => w.tag(5),
            ToContent::ForgetStorage => w.tag(49),
            ToContent::RestoreForm { url, controls } => { w.tag(58); url.encode(w); controls.encode(w); }
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            ToContent::FormRefused(form) => { w.tag(50); (form.source, form.by.clone(), form.url.clone()).encode(w); }
            ToContent::ExitFullscreen => w.tag(39),
            ToContent::CloseRequest => w.tag(63),
            ToContent::TrimMemory => w.tag(6),
            ToContent::Settle => w.tag(7),
            ToContent::MemReport(label) => { w.tag(8); label.encode(w); }
            ToContent::Resize(size) => { w.tag(9); size.encode(w); }
            ToContent::SetActive(active) => { w.tag(10); active.encode(w); }
            ToContent::Scroll { x, y } => { w.tag(11); x.encode(w); y.encode(w); }
            ToContent::PointerMove { x, y, mods } => { w.tag(12); x.encode(w); y.encode(w); mods.encode(w); }
            ToContent::PointerLeave { mods } => { w.tag(13); mods.encode(w); }
            ToContent::PointerDown { x, y, button, mods, click_count } => {
                w.tag(14);
                x.encode(w);
                y.encode(w);
                button.encode(w);
                mods.encode(w);
                click_count.encode(w);
            }
            ToContent::PointerUp { x, y, button, mods, inside } => {
                w.tag(15);
                x.encode(w);
                y.encode(w);
                button.encode(w);
                mods.encode(w);
                inside.encode(w);
            }
            ToContent::Wheel { x, y, dx, dy, mods, scrolled, precise } => {
                w.tag(16);
                x.encode(w);
                y.encode(w);
                dx.encode(w);
                dy.encode(w);
                mods.encode(w);
                scrolled.encode(w);
                precise.encode(w);
            }
            ToContent::TouchScroll { x, y, dx, dy } => { w.tag(17); x.encode(w); y.encode(w); dx.encode(w); dy.encode(w); }
            ToContent::Key(key) => { w.tag(18); key.encode(w); }
            ToContent::Text(text) => { w.tag(19); text.encode(w); }
            ToContent::Find(text) => { w.tag(20); text.encode(w); }
            ToContent::FindStep(step) => { w.tag(21); step.encode(w); }
            ToContent::FindClose => w.tag(22),
            ToContent::SelectOption { node, index } => { w.tag(23); node.encode(w); index.encode(w); }
            ToContent::CopySelection => w.tag(24),
            ToContent::Ime { field, session, n, edit } => { w.tag(60); field.encode(w); session.encode(w); n.encode(w); edit.encode(w); }
            ToContent::EditField(edit) => {
                w.tag(59);
                match edit {
                    FieldEdit::Cut => w.tag(0),
                    FieldEdit::Copy => w.tag(1),
                    FieldEdit::Paste(text) => { w.tag(2); text.encode(w); }
                    FieldEdit::SelectAll => w.tag(3),
                }
            }
            ToContent::Eval(text) => { w.tag(25); text.encode(w); }
            ToContent::JavascriptUrl(url) => { w.tag(26); url.encode(w); }
            ToContent::ShowText { push_history } => { w.tag(27); push_history.encode(w); }
            ToContent::ShortcutLinks => w.tag(28),
            ToContent::RemoveOverlays { ask, load, anyway } => { w.tag(61); ask.encode(w); load.encode(w); anyway.encode(w); }
            ToContent::ShowOverlays { load } => { w.tag(62); load.encode(w); }
            ToContent::ShowReader { source, push_history, client } => { w.tag(29); source.encode(w); push_history.encode(w); client.encode(w); }
            ToContent::Settings(settings) => { w.tag(30); settings.encode(w); }
            ToContent::Theme(dark) => { w.tag(57); dark.encode(w); }
            ToContent::PrintPdf => w.tag(31),
            ToContent::InspectTree => w.tag(32),
            ToContent::CopyElements => w.tag(33),
            ToContent::InspectNode(node) => { w.tag(34); node.encode(w); }
            ToContent::InspectAt { x, y } => { w.tag(35); x.encode(w); y.encode(w); }
            ToContent::SaveUrl(url) => { w.tag(36); url.encode(w); }
            ToContent::Shutdown => w.tag(37),
            ToContent::Crash => w.tag(38),
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            ToContent::RemoteLoaded { id, navigation, document } => {
                w.tag(40); id.encode(w); navigation.encode(w); document.encode(w);
            }
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            ToContent::RemoteMessage { message, origin } => { w.tag(41); message.encode(w); origin.encode(w); }
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            ToContent::FrameGrant(features) => { w.tag(47); features.encode(w); }
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            ToContent::RemoteFullscreen { id, navigation, on } => { w.tag(48); id.encode(w); navigation.encode(w); on.encode(w); }
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            ToContent::Throttle(on) => { w.tag(42); on.encode(w); }
            ToContent::Touch { seq, phase, id, x, y, mods, cancelable } => {
                w.tag(43);
                seq.encode(w);
                w.tag(match phase {
                    TouchPhase::Start => 0,
                    TouchPhase::Move => 1,
                    TouchPhase::End => 2,
                    TouchPhase::Cancel => 3,
                });
                id.encode(w);
                x.encode(w);
                y.encode(w);
                mods.encode(w);
                cancelable.encode(w);
            }
            ToContent::TouchPointerCancel { id, mods } => { w.tag(44); id.encode(w); mods.encode(w); }
            ToContent::Compositor(on) => { w.tag(45); on.encode(w); }
            ToContent::ScrollHeld(on) => { w.tag(51); on.encode(w); }
            ToContent::ScrollFling { dx, dy } => { w.tag(64); dx.encode(w); dy.encode(w); }
            ToContent::VisualViewport { scale, x, y, pinching } => { w.tag(52); scale.encode(w); x.encode(w); y.encode(w); pinching.encode(w); }
            ToContent::Sharpen { scale, seen } => { w.tag(54); scale.encode(w); seen.encode(w); }
            ToContent::BlockAt { x, y } => { w.tag(53); x.encode(w); y.encode(w); }
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            ToContent::RemoteSiblings { origin, peers } => { w.tag(46); origin.encode(w); peers.encode(w); }
            // (Test-only message: never sent between processes.)
            #[cfg(test)]
            ToContent::RepaintEveryScroll => w.tag(255),
            #[cfg(test)]
            ToContent::TestTouchCompat => w.tag(253),
            #[cfg(test)]
            ToContent::TestVideoFrame { .. } => w.tag(254),
            #[cfg(test)]
            ToContent::TestIdle { .. } => w.tag(252),
        }
    }
}

impl Decode for ToContent {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Ok(match r.tag()? {
            0 => ToContent::Navigate { request: Request::decode(r)?, push_history: bool::decode(r)? },
            1 => ToContent::ContextNavigate {
                id: u64::decode(r)?,
                ticket: u64::decode(r)?,
                request: Request::decode(r)?,
                replace: bool::decode(r)?,
                blank: Option::<BlankOrigin>::decode(r)?,
                javascript_origin: Option::<String>::decode(r)?,
            },
            2 => ToContent::ContextMessage { id: u64::decode(r)?, ticket: u64::decode(r)?, message: WindowMessage::decode(r)? },
            3 => ToContent::LoadHtml { html: String::decode(r)?, url: Url::decode(r)?, push_history: bool::decode(r)? },
            4 => ToContent::TraverseSameDocument(Url::decode(r)?),
            5 => ToContent::Stop,
            49 => ToContent::ForgetStorage,
            58 => ToContent::RestoreForm { url: Url::decode(r)?, controls: Vec::decode(r)? },
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            50 => {
                let (source, by, url) = Decode::decode(r)?;
                ToContent::FormRefused(RefusedForm { source, by, url })
            }
            6 => ToContent::TrimMemory,
            7 => ToContent::Settle,
            8 => ToContent::MemReport(known(&MEM_LABELS, &String::decode(r)?)),
            9 => ToContent::Resize(ViewSize::decode(r)?),
            10 => ToContent::SetActive(bool::decode(r)?),
            11 => ToContent::Scroll { x: f32::decode(r)?, y: f32::decode(r)? },
            12 => ToContent::PointerMove { x: f32::decode(r)?, y: f32::decode(r)?, mods: Modifiers::decode(r)? },
            13 => ToContent::PointerLeave { mods: Modifiers::decode(r)? },
            14 => ToContent::PointerDown {
                x: f32::decode(r)?,
                y: f32::decode(r)?,
                button: u8::decode(r)?,
                mods: Modifiers::decode(r)?,
                click_count: u8::decode(r)?,
            },
            15 => ToContent::PointerUp {
                x: f32::decode(r)?,
                y: f32::decode(r)?,
                button: u8::decode(r)?,
                mods: Modifiers::decode(r)?,
                inside: bool::decode(r)?,
            },
            16 => ToContent::Wheel {
                x: f32::decode(r)?,
                y: f32::decode(r)?,
                dx: f32::decode(r)?,
                dy: f32::decode(r)?,
                mods: Modifiers::decode(r)?,
                scrolled: bool::decode(r)?,
                precise: bool::decode(r)?,
            },
            17 => ToContent::TouchScroll { x: f32::decode(r)?, y: f32::decode(r)?, dx: f32::decode(r)?, dy: f32::decode(r)? },
            18 => ToContent::Key(KeyInput::decode(r)?),
            19 => ToContent::Text(String::decode(r)?),
            20 => ToContent::Find(String::decode(r)?),
            21 => ToContent::FindStep(isize::decode(r)?),
            22 => ToContent::FindClose,
            23 => ToContent::SelectOption { node: usize::decode(r)?, index: usize::decode(r)? },
            24 => ToContent::CopySelection,
            60 => ToContent::Ime { field: u64::decode(r)?, session: u64::decode(r)?, n: u32::decode(r)?, edit: ImeEdit::decode(r)? },
            59 => ToContent::EditField(match r.tag()? {
                0 => FieldEdit::Cut,
                1 => FieldEdit::Copy,
                2 => FieldEdit::Paste(String::decode(r)?),
                3 => FieldEdit::SelectAll,
                t => return Err(WireError::Tag("FieldEdit", t)),
            }),
            25 => ToContent::Eval(String::decode(r)?),
            26 => ToContent::JavascriptUrl(Url::decode(r)?),
            27 => ToContent::ShowText { push_history: bool::decode(r)? },
            28 => ToContent::ShortcutLinks,
            61 => ToContent::RemoveOverlays { ask: u32::decode(r)?, load: u32::decode(r)?, anyway: bool::decode(r)? },
            62 => ToContent::ShowOverlays { load: u32::decode(r)? },
            29 => ToContent::ShowReader { source: Url::decode(r)?, push_history: bool::decode(r)?, client: Decode::decode(r)? },
            30 => ToContent::Settings(ContentSettings::decode(r)?),
            57 => ToContent::Theme(bool::decode(r)?),
            31 => ToContent::PrintPdf,
            32 => ToContent::InspectTree,
            33 => ToContent::CopyElements,
            34 => ToContent::InspectNode(Option::<usize>::decode(r)?),
            35 => ToContent::InspectAt { x: f32::decode(r)?, y: f32::decode(r)? },
            36 => ToContent::SaveUrl(Url::decode(r)?),
            37 => ToContent::Shutdown,
            38 => ToContent::Crash,
            39 => ToContent::ExitFullscreen,
            63 => ToContent::CloseRequest,
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            40 => ToContent::RemoteLoaded { id: u64::decode(r)?, navigation: u64::decode(r)?, document: u64::decode(r)? },
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            41 => ToContent::RemoteMessage {
                message: rabbithole_engine::RemoteMessage::decode(r)?,
                origin: super::embedding::read_message_origin(r)?,
            },
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            42 => ToContent::Throttle(bool::decode(r)?),
            43 => ToContent::Touch {
                seq: u32::decode(r)?,
                phase: match r.tag()? {
                    0 => TouchPhase::Start,
                    1 => TouchPhase::Move,
                    2 => TouchPhase::End,
                    3 => TouchPhase::Cancel,
                    t => return Err(WireError::Tag("TouchPhase", t)),
                },
                id: u32::decode(r)?,
                x: f32::decode(r)?,
                y: f32::decode(r)?,
                mods: Modifiers::decode(r)?,
                cancelable: bool::decode(r)?,
            },
            44 => ToContent::TouchPointerCancel { id: u32::decode(r)?, mods: Modifiers::decode(r)? },
            45 => ToContent::Compositor(bool::decode(r)?),
            51 => ToContent::ScrollHeld(bool::decode(r)?),
            64 => ToContent::ScrollFling { dx: f32::decode(r)?, dy: f32::decode(r)? },
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            46 => ToContent::RemoteSiblings {
                origin: super::embedding::read_origin(r)?,
                peers: super::embedding::read_siblings(r)?,
            },
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            47 => {
                let features = u64::decode(r)?;
                if features & !rabbithole_engine::ALL_FEATURES != 0 { return Err(WireError::Invalid("frame features")); }
                ToContent::FrameGrant(features)
            }
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            48 => ToContent::RemoteFullscreen { id: u64::decode(r)?, navigation: u64::decode(r)?, on: bool::decode(r)? },
            52 => ToContent::VisualViewport { scale: f32::decode(r)?, x: f32::decode(r)?, y: f32::decode(r)?, pinching: bool::decode(r)? },
            54 => ToContent::Sharpen { scale: f32::decode(r)?, seen: Rect::decode(r)? },
            53 => ToContent::BlockAt { x: f32::decode(r)?, y: f32::decode(r)? },
            t => return Err(WireError::Tag("ToContent", t)),
        })
    }
}

impl Encode for FromContent {
    /// Frames carry their pixels (see [`encode_frame`] for the shared
    /// memory variant). `Download` encodes as a reserved tag that does not
    /// decode: check [`crosses_process`] first.
    fn encode(&self, w: &mut Writer) {
        match self {
            FromContent::Frame(frame) => { w.tag(0); encode_frame(frame, w, true); }
            FromContent::VideoReady => w.tag(1),
            FromContent::Committed { load, url, title, push_history, source, opaque } => { w.tag(2); load.encode(w); url.encode(w); title.encode(w); push_history.encode(w); source.client.encode(w); source.referrer.encode(w); opaque.encode(w); }
            FromContent::Loading { load, phase } => { w.tag(3); load.encode(w); phase.map(str::to_string).encode(w); }
            FromContent::Title(title) => { w.tag(4); title.encode(w); }
            FromContent::UrlChanged { url, push_history } => { w.tag(5); url.encode(w); push_history.encode(w); }
            FromContent::HistoryGo(n) => { w.tag(6); n.encode(w); }
            FromContent::HistoryTraversed { delta, url } => { w.tag(7); delta.encode(w); url.encode(w); }
            FromContent::Favicon(icon) => { w.tag(8); encode_icon(icon, w); }
            FromContent::Hover { cursor, link } => { w.tag(9); cursor.encode(w); link.encode(w); }
            FromContent::State(state) => { w.tag(10); state.encode(w); }
            FromContent::Console(lines) => { w.tag(11); lines.encode(w); }
            FromContent::EvalResult(text) => { w.tag(12); text.encode(w); }
            FromContent::Navigate { request, push_history } => { w.tag(13); request.encode(w); push_history.encode(w); }
            FromContent::ContextHandoff { .. } => unreachable!("browser-only context handoff"),
            FromContent::Hanging => unreachable!("the browser says this itself"),
            FromContent::RasterReleased | FromContent::RasterQuiet => unreachable!("the renderer's own transport hears this"),
            FromContent::PopupBlocked(_) => unreachable!("browser-only notice"),
            FromContent::SignIn(_) | FromContent::NetworkAccess(_) => unreachable!("browser-only question"),
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            FromContent::Arrived(_) => unreachable!("browser-only answer"),
            FromContent::OpenTab(request) => { w.tag(14); request.encode(w); }
            FromContent::NavigateTop(request) => { w.tag(50); request.encode(w); }
            FromContent::FrameName(name) => { w.tag(53); name.encode(w); }
            FromContent::Pdf { bytes, pages } => { w.tag(52); w.byte_vec(bytes); pages.encode(w); }
            FromContent::Redirected { load, url, referrer_policy } => { w.tag(41); load.encode(w); url.encode(w); referrer_policy.encode(w); }
            FromContent::NoDocument { load } => { w.tag(42); load.encode(w); }
            FromContent::LoadSeen(n) => { w.tag(47); n.encode(w); }
            FromContent::OpenContext(id) => { w.tag(15); id.encode(w); }
            FromContent::FocusContext(id) => { w.tag(16); id.encode(w); }
            FromContent::CloseContext(id) => { w.tag(17); id.encode(w); }
            FromContent::Dialog(text) => { w.tag(18); text.encode(w); }
            FromContent::ScrollTo { x, y } => { w.tag(19); x.encode(w); y.encode(w); }
            FromContent::ScrollBy { dx, dy, precise } => { w.tag(20); dx.encode(w); dy.encode(w); precise.encode(w); }
            FromContent::History(n) => { w.tag(21); n.encode(w); }
            FromContent::ContextMenu { link, image, has_selection, field } => { w.tag(22); link.encode(w); image.encode(w); has_selection.encode(w); field.encode(w); }
            FromContent::SelectDropdown { node, options, rect } => { w.tag(23); node.encode(w); options.encode(w); rect.encode(w); }
            FromContent::TextField(field) => { w.tag(49); field.as_deref().cloned().encode(w); }
            FromContent::Clipboard(text) => { w.tag(24); text.encode(w); }
            FromContent::Status(text) => { w.tag(25); text.encode(w); }
            FromContent::FindResult { count, current } => { w.tag(26); count.encode(w); current.encode(w); }
            FromContent::Download(_) => w.tag(27),
            FromContent::Network(event) => { w.tag(28); event.encode(w); }
            FromContent::DomTree(rows) => { w.tag(29); rows.encode(w); }
            FromContent::ElementsHtml(html) => { w.tag(30); html.encode(w); }
            FromContent::NodeDetails(details) => { w.tag(31); details.encode(w); }
            FromContent::Consent(event) => { w.tag(32); event.encode(w); }
            FromContent::Crashed(text) => { w.tag(33); text.encode(w); }
            FromContent::PressRejected => w.tag(37),
            FromContent::TouchAck { seq, prevented, touch_action, listening } => { w.tag(38); seq.encode(w); prevented.encode(w); touch_action.encode(w); listening.encode(w); }
            FromContent::LayerProps { seq, props } => {
                w.tag(39);
                seq.encode(w);
                w.len(props.len());
                for (layer, p) in props {
                    layer.encode(w);
                    for v in p.transform { v.encode(w); }
                    p.opacity.encode(w);
                }
            }
            FromContent::ShortcutLinks(links) => { w.tag(34); links.encode(w); }
            FromContent::OverlaysDone { ask, done, rules } => { w.tag(51); rules.encode(w); ask.encode(w); done.hidden.encode(w); done.freed.encode(w); done.consent.encode(w); done.once.encode(w); done.left.encode(w); }
            FromContent::ReloadEntry(url) => { w.tag(40); url.encode(w); }
            FromContent::Reveal(rect) => { w.tag(43); rect.encode(w); }
            FromContent::BlockAt(rect) => { w.tag(44); rect.encode(w); }
            FromContent::VisualTo { x, y } => { w.tag(45); x.encode(w); y.encode(w); }
            FromContent::FormState(controls) => { w.tag(48); controls.encode(w); }
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            FromContent::RemoteFrames(frames) => { w.tag(35); frames.encode(w); }
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            FromContent::RemoteMessage(message) => { w.tag(36); message.encode(w); }
        }
    }
}

impl Encode for SavedControl {
    fn encode(&self, w: &mut Writer) {
        (self.form.clone(), self.name.clone(), self.kind.clone()).encode(w);
        (self.value.clone(), self.index, self.count).encode(w);
        match &self.state {
            SavedState::Text(text) => { w.tag(0); text.encode(w); }
            SavedState::Checked(on) => { w.tag(1); on.encode(w); }
            SavedState::Selected(picked) => { w.tag(2); picked.encode(w); }
        }
    }
}

impl Decode for SavedControl {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        let (form, name, kind) = <(String, String, String)>::decode(r)?;
        let (value, index, count) = <(String, u32, u32)>::decode(r)?;
        let state = match r.tag()? {
            0 => SavedState::Text(String::decode(r)?),
            1 => SavedState::Checked(bool::decode(r)?),
            2 => SavedState::Selected(Vec::decode(r)?),
            _ => return Err(WireError::Invalid("form state tag")),
        };
        Ok(SavedControl { form, name, kind, value, index, count, state })
    }
}

impl Decode for FromContent {
    fn decode(r: &mut Reader) -> Result<Self, WireError> {
        Self::decode_message(r, true)
    }
}

impl FromContent {
    /// A descriptor-free renderer carries every canvas through image credits.
    pub(super) fn decode_message(r: &mut Reader, allow_inline_frame: bool) -> Result<Self, WireError> {
        Ok(match r.tag()? {
            0 if !allow_inline_frame => return Err(WireError::Invalid("frame requires an image credit")),
            0 => FromContent::Frame(decode_frame(r, None)?),
            1 => FromContent::VideoReady,
            2 => FromContent::Committed { load: u32::decode(r)?, url: Url::decode(r)?, title: String::decode(r)?, push_history: bool::decode(r)?, source: crate::profile::EntrySource { client: Initiator::decode(r)?, referrer: Option::<Url>::decode(r)? }, opaque: bool::decode(r)? },
            3 => FromContent::Loading { load: u32::decode(r)?, phase: Option::<String>::decode(r)?.map(|s| known(&PHASES, &s)) },
            4 => FromContent::Title(String::decode(r)?),
            5 => FromContent::UrlChanged { url: Url::decode(r)?, push_history: bool::decode(r)? },
            6 => FromContent::HistoryGo(i32::decode(r)?),
            7 => FromContent::HistoryTraversed { delta: i32::decode(r)?, url: Url::decode(r)? },
            8 => FromContent::Favicon(decode_icon(r)?),
            9 => FromContent::Hover { cursor: known(&CURSORS, &String::decode(r)?), link: Option::<Url>::decode(r)? },
            10 => FromContent::State(PageState::decode(r)?),
            11 => FromContent::Console(Vec::decode(r)?),
            12 => FromContent::EvalResult(String::decode(r)?),
            13 => FromContent::Navigate { request: Request::decode(r)?, push_history: bool::decode(r)? },
            14 => FromContent::OpenTab(Request::decode(r)?),
            15 => FromContent::OpenContext(u64::decode(r)?),
            16 => FromContent::FocusContext(u64::decode(r)?),
            17 => FromContent::CloseContext(u64::decode(r)?),
            18 => FromContent::Dialog(String::decode(r)?),
            19 => FromContent::ScrollTo { x: f32::decode(r)?, y: f32::decode(r)? },
            20 => FromContent::ScrollBy { dx: f32::decode(r)?, dy: f32::decode(r)?, precise: bool::decode(r)? },
            21 => FromContent::History(isize::decode(r)?),
            22 => FromContent::ContextMenu { link: Option::<Url>::decode(r)?, image: Option::<Url>::decode(r)?, has_selection: bool::decode(r)?, field: Decode::decode(r)? },
            23 => FromContent::SelectDropdown { node: usize::decode(r)?, options: Vec::decode(r)?, rect: Rect::decode(r)? },
            49 => FromContent::TextField(Option::<FieldText>::decode(r)?.map(Box::new)),
            24 => FromContent::Clipboard(String::decode(r)?),
            25 => FromContent::Status(String::decode(r)?),
            26 => FromContent::FindResult { count: usize::decode(r)?, current: usize::decode(r)? },
            27 => return Err(WireError::Invalid("download event")),
            28 => FromContent::Network(NetEvent::decode(r)?),
            29 => FromContent::DomTree(Vec::decode(r)?),
            30 => FromContent::ElementsHtml(Option::<String>::decode(r)?),
            31 => FromContent::NodeDetails(NodeDetails::decode(r)?),
            32 => FromContent::Consent(ConsentEvent::decode(r)?),
            33 => FromContent::Crashed(String::decode(r)?),
            37 => FromContent::PressRejected,
            38 => FromContent::TouchAck { seq: u32::decode(r)?, prevented: bool::decode(r)?, touch_action: u8::decode(r)?, listening: bool::decode(r)? },
            39 => {
                let seq = u64::decode(r)?;
                let n = r.len(2 + 7 * 4)?;
                if n > MAX_LAYERS { return Err(WireError::Invalid("layer props count")); }
                let mut props = Vec::with_capacity(n);
                for _ in 0..n {
                    let layer = u16::decode(r)?;
                    let mut transform = [0.0f32; 6];
                    for v in &mut transform { *v = f32::decode(r)?; }
                    let p = LayerProps { transform, opacity: f32::decode(r)? };
                    if !p.valid() { return Err(WireError::Invalid("layer props")); }
                    props.push((layer, p));
                }
                FromContent::LayerProps { seq, props }
            }
            34 => FromContent::ShortcutLinks(PageLinks::decode(r)?),
            51 => FromContent::OverlaysDone {
                rules: Vec::decode(r)?,
                ask: u32::decode(r)?,
                done: OverlaysDone { hidden: bool::decode(r)?, freed: bool::decode(r)?, consent: bool::decode(r)?, once: bool::decode(r)?, left: Option::<Left>::decode(r)? },
            },
            40 => FromContent::ReloadEntry(Url::decode(r)?),
            41 => FromContent::Redirected { load: u32::decode(r)?, url: Url::decode(r)?, referrer_policy: ReferrerPolicy::decode(r)? },
            42 => FromContent::NoDocument { load: u32::decode(r)? },
            47 => FromContent::LoadSeen(u32::decode(r)?),
            48 => FromContent::FormState(Vec::decode(r)?),
            50 => FromContent::NavigateTop(Request::decode(r)?),
            53 => FromContent::FrameName(super::embedding::read_name(r)?),
            52 => FromContent::Pdf { bytes: r.byte_vec()?, pages: Option::decode(r)? },
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            35 => FromContent::RemoteFrames(super::embedding::Snapshot::decode(r)?),
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            36 => FromContent::RemoteMessage(rabbithole_engine::RemoteMessage::decode(r)?),
            43 => FromContent::Reveal(Rect::decode(r)?),
            44 => FromContent::BlockAt(Option::<Rect>::decode(r)?),
            45 => FromContent::VisualTo { x: f32::decode(r)?, y: f32::decode(r)? },
            t => return Err(WireError::Tag("FromContent", t)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::wire::{from_bytes, to_bytes};
    use crate::gui::loader::DownloadEvent;

    fn url(s: &str) -> Url { Url::parse(s).unwrap() }

    fn request() -> Request {
        let mut r = Request::post(url("https://example.test/a?b=1#c"), Body { content_type: "text/plain".into(), data: vec![0, 1, 255] })
            .with_dest(Destination::IFrame)
            .with_header("x-a", "b")
            .with_header_bytes("x-bin", vec![0xff, 0x80, 0x00])
            .with_referer(url("https://example.test/"))
            .with_mode(RequestMode::Cors, CredentialsMode::Omit)
            .with_redirect(RedirectMode::Manual)
            .with_referrer_policy(ReferrerPolicy::UnsafeUrl)
            .with_cache_mode(CacheMode::ForceCache)
            .with_priority(Priority::Lowest);
        r.set_client(Initiator::of(&url("https://origin.test/")));
        r.navigation_redirect = Some(NavigationRedirectContext::from_parts("same-site", true));
        r.follow_redirects = false;
        r
    }

    fn view() -> ViewSize { ViewSize::new(1200, 800, 2.0).with_screen(1440, 900).with_viewport_meta(2.0) }
    fn mods() -> Modifiers { Modifiers { ctrl: true, shift: false, alt: true, meta: false } }

    fn settings() -> ContentSettings {
        let mut s = ContentSettings::new(true, false, true);
        s.adblock_allowed.insert("example.test".into());
        s.autoplay_allowed.insert("example.test".into());
        s.overlays.insert("example.test".into(), "example.test##.wall\n".into());
        s.download_dir = "/tmp/dl".into();
        s.ask_download = true;
        s.dark = true;
        s.consent = ConsentPolicy { mode: ConsentMode::Reject, sites: [("a.test".to_string(), SiteRule::Never), ("b.test".to_string(), SiteRule::Accept)].into_iter().collect() };
        s
    }

    /// Index of each `ToContent` variant; fails to compile when one is added.
    fn to_index(m: &ToContent) -> usize {
        use ToContent as T;
        match m {
            T::Navigate { .. } => 0, T::ContextNavigate { .. } => 1, T::ContextMessage { .. } => 2, T::LoadHtml { .. } => 3,
            T::TraverseSameDocument(_) => 4, T::Stop => 5, T::TrimMemory => 6, T::Settle => 7, T::MemReport(_) => 8,
            T::Resize(_) => 9, T::SetActive(_) => 10, T::Scroll { .. } => 11, T::PointerMove { .. } => 12,
            T::PointerLeave { .. } => 13, T::PointerDown { .. } => 14, T::PointerUp { .. } => 15, T::Wheel { .. } => 16,
            T::TouchScroll { .. } => 17, T::Key(_) => 18, T::Text(_) => 19, T::Find(_) => 20, T::FindStep(_) => 21,
            T::FindClose => 22, T::SelectOption { .. } => 23, T::CopySelection => 24, T::EditField(_) => 59, T::Ime { .. } => 60, T::ScrollFling { .. } => 64, T::Eval(_) => 25,
            T::JavascriptUrl(_) => 26, T::ShowText { .. } => 27, T::ShortcutLinks => 28, T::RemoveOverlays { .. } => 61, T::ShowOverlays { .. } => 62, T::ShowReader { .. } => 29,
            T::Theme(_) => 57, T::Settings(_) => 30, T::PrintPdf => 31, T::InspectTree => 32, T::CopyElements => 33, T::InspectNode(_) => 34,
            T::InspectAt { .. } => 35, T::ForgetStorage => 49, T::RestoreForm { .. } => 58, T::SaveUrl(_) => 36, T::Shutdown => 37, T::Crash => 38, T::ExitFullscreen => 39, T::CloseRequest => 63,
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))] T::RemoteLoaded { .. } => 40,
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))] T::RemoteMessage { .. } => 41,
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))] T::Throttle(_) => 42,
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))] T::RemoteSiblings { .. } => 46,
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))] T::FrameGrant(_) => 47,
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))] T::RemoteFullscreen { .. } => 48,
            T::Touch { .. } => 43, T::TouchPointerCancel { .. } => 44, T::VisualViewport { .. } => 52, T::BlockAt { .. } => 53, T::Sharpen { .. } => 54,
            T::Compositor(_) => if cfg!(any(target_os = "linux", target_os = "macos", target_os = "android", windows)) { 45 } else { 42 },
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))] T::FormRefused(_) => 50,
            T::ScrollHeld(_) => if cfg!(any(target_os = "linux", target_os = "macos", target_os = "android", windows)) { 51 } else { 44 },
            #[cfg(test)] T::RepaintEveryScroll => 255,
            #[cfg(test)] T::TestTouchCompat => 253,
            #[cfg(test)] T::TestVideoFrame { .. } => 254,
            #[cfg(test)] T::TestIdle { .. } => 252,
        }
    }
    const TO_COUNT: usize = if cfg!(any(target_os = "linux", target_os = "macos", target_os = "android", windows)) { 52 } else { 45 };

    /// Index of each `FromContent` variant; fails to compile when one is added.
    fn from_index(m: &FromContent) -> usize {
        use FromContent as F;
        match m {
            F::Frame(_) => 0, F::VideoReady => 1, F::Committed { .. } => 2, F::Loading { .. } => 3, F::Title(_) => 4,
            F::UrlChanged { .. } => 5, F::HistoryGo(_) => 6, F::HistoryTraversed { .. } => 7, F::Favicon(_) => 8,
            F::Hover { .. } => 9, F::State(_) => 10, F::Console(_) => 11, F::EvalResult(_) => 12, F::Navigate { .. } => 13,
            F::OpenTab(_) => 14, F::OpenContext(_) => 15, F::FocusContext(_) => 16, F::CloseContext(_) => 17,
            F::Dialog(_) => 18, F::ScrollTo { .. } => 19, F::ScrollBy { .. } => 20, F::History(_) => 21,
            F::ContextMenu { .. } => 22, F::SelectDropdown { .. } => 23, F::Clipboard(_) => 24, F::Status(_) => 25,
            F::FindResult { .. } => 26, F::Download(_) => 27, F::Network(_) => 28, F::DomTree(_) => 29,
            F::ElementsHtml(_) => 30, F::NodeDetails(_) => 31, F::Consent(_) => 32, F::Crashed(_) => 33,
            F::ShortcutLinks(_) => 34, F::OverlaysDone { .. } => 51, F::ReloadEntry(_) => 40, F::Redirected { .. } => 41, F::NoDocument { .. } => 42,
            F::LoadSeen(_) => LOAD_SEEN,
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))] F::RemoteFrames(_) => 35,
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))] F::RemoteMessage(_) => 36,
            F::PressRejected => 37, F::TouchAck { .. } => 38,
            F::LayerProps { .. } => 39, F::Reveal(_) => 43, F::BlockAt(_) => 44, F::VisualTo { .. } => 45,
            F::FormState(_) => 48, F::TextField(_) => 49, F::NavigateTop(_) => 50, F::FrameName(_) => 53, F::Pdf { .. } => 52,
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))] F::Arrived(_) => unreachable!("not a protocol variant"),
            F::ContextHandoff { .. } | F::Hanging | F::RasterReleased | F::RasterQuiet | F::PopupBlocked(_) | F::SignIn(_) | F::NetworkAccess(_) => unreachable!("not a protocol variant"),
        }
    }
    const FROM_COUNT: usize = if cfg!(any(target_os = "linux", target_os = "macos", target_os = "android", windows)) { 43 } else { 41 };
    /// (Its tag; those before it from `FROM_COUNT` on are not taken yet.)
    const LOAD_SEEN: usize = 47;

    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    fn remote_message() -> rabbithole_engine::RemoteMessage {
        rabbithole_engine::RemoteMessage { sibling: 0, id: 8, navigation: 12, data: "payload".into(), target_origin: "https://child.test".into(), hop: 1, desc: 7, proof: 11, frame: 13 }
    }

    fn to_samples() -> Vec<ToContent> {
        use ToContent as T;
        vec![
            T::Navigate { request: request(), push_history: true },
            T::ContextNavigate {
                id: 7, ticket: 9, request: request(), replace: true,
                blank: Some(BlankOrigin { origin: "https://example.test".into(), key: "k".into(), file_origin: false, base_url: url("https://example.test/base"), policy: Default::default(), creator: None }),
                javascript_origin: Some("https://example.test".into()),
            },
            T::ContextMessage { id: 1, ticket: 2, message: WindowMessage { source: 3, data: "{\"a\":1}".into(), origin: "https://example.test".into(), target_origin_key: Some("key".into()) } },
            T::LoadHtml { html: "<p>héllo</p>".into(), url: url("about:blank"), push_history: false },
            T::TraverseSameDocument(url("https://example.test/#x")),
            T::Stop, T::TrimMemory, T::Settle,
            T::MemReport("low memory"),
            T::Resize(view()),
            T::SetActive(true),
            T::Scroll { x: 1.5, y: -2.25 },
            T::PointerMove { x: 1.0, y: 2.0, mods: mods() },
            T::PointerLeave { mods: mods() },
            T::PointerDown { x: 1.0, y: 2.0, button: 2, mods: mods(), click_count: 3 },
            T::PointerUp { x: 1.0, y: 2.0, button: 1, mods: mods(), inside: true },
            T::Wheel { x: 1.0, y: 2.0, dx: 3.0, dy: -4.0, mods: mods(), scrolled: true, precise: false },
            T::TouchScroll { x: 1.0, y: 2.0, dx: 3.0, dy: 4.0 },
            T::Key(KeyInput { key: "a".into(), code: "KeyA".into(), text: Some("a".into()), mods: mods(), repeat: true, pressed: true, clipboard: Some("clip".into()) }),
            T::Text("ñandú".into()),
            T::Find("needle".into()),
            T::FindStep(-1),
            T::FindClose,
            T::SelectOption { node: 12, index: 3 },
            T::CopySelection,
            T::Eval("1+1".into()),
            T::JavascriptUrl(url("javascript:void(0)")),
            T::ShowText { push_history: false }, T::ShortcutLinks,
            T::ShowReader { source: url("https://example.test/article"), push_history: true, client: rabbithole_engine::net::Initiator::Browser },
            T::Settings(settings()),
            T::PrintPdf,
            T::InspectTree, T::CopyElements,
            T::InspectNode(Some(5)),
            T::InspectAt { x: 10.0, y: 20.0 },
            T::SaveUrl(url("https://example.test/file.bin")),
            T::Shutdown, T::Crash, T::ExitFullscreen,
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            T::RemoteLoaded { id: 8, navigation: 12, document: 2 },
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            T::RemoteMessage { message: remote_message(), origin: "https://parent.test".into() },
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            T::Throttle(true),
            T::Touch { seq: 7, phase: TouchPhase::Start, id: 2, x: 1.5, y: 2.5, mods: mods(), cancelable: true },
            T::TouchPointerCancel { id: 2, mods: mods() },
            T::Compositor(true),
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            T::RemoteSiblings {
                origin: "https://child.test".into(),
                peers: vec![
                    rabbithole_engine::RemoteSibling { token: 0, name: "target".into() },
                    rabbithole_engine::RemoteSibling { token: 23, name: "other".into() },
                ],
            },
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            T::FrameGrant(rabbithole_engine::ALL_FEATURES),
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            T::RemoteFullscreen { id: 8, navigation: 12, on: true },
            T::ForgetStorage,
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            T::FormRefused(RefusedForm { source: 3, by: vec![0, 2], url: url("https://a.test/send") }),
            T::ScrollHeld(true),
            T::VisualViewport { scale: 2.5, x: 10.0, y: 20.5, pinching: true },
            T::BlockAt { x: 12.0, y: 30.5 },
            T::Sharpen { scale: 2.0, seen: Rect::new(1.0, 2.5, 30.0, 40.0) },
            T::Theme(true),
            T::RestoreForm { url: url("https://a.test/form"), controls: saved_controls() },
            T::EditField(FieldEdit::Paste("ñ".into())),
            T::Ime { field: 3, session: 4, n: 5, edit: ImeEdit::Recompose { start: -4, end: 0 } },
            T::RemoveOverlays { ask: 7, load: 3, anyway: true },
            T::ShowOverlays { load: 3 },
            T::CloseRequest,
            T::ScrollFling { dx: 3.0, dy: -4.0 },
        ]
    }

    fn saved_controls() -> Vec<SavedControl> {
        let control = |state| SavedControl { form: "/send\n\n".into(), name: "n".into(), kind: "text".into(), value: "v".into(), index: 1, count: 2, state };
        vec![control(SavedState::Text("typed".into())), control(SavedState::Checked(true)), control(SavedState::Selected(vec![(2, "c".into())]))]
    }

    fn icon() -> Arc<Image> {
        Arc::new(Image {
            width: 2, height: 1, rgba: Arc::new(vec![1, 2, 3, 4, 5, 6, 7, 8]), video_frame: false, natural_width: 16, natural_height: 8,
            frame_raster: false, anim: None, broken: false, no_ratio: false, vector: None, unoriented: None, source: None, access: None,
        })
    }

    fn layer(motion: LayerMotion) -> PageLayer {
        let band = RasterForeground::from_parts(3, vec![0xff00_0001, 2, 3, 4, 5, 0x8000_0006]).unwrap();
        PageLayer::from_bands(motion, vec![(Rect::new(0.0, 4.0, 3.0, 2.0), band)]).unwrap()
    }

    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    fn matte(id: u64) -> rabbithole_engine::RemoteMatte {
        rabbithole_engine::RemoteMatte {
            id, offset: (-3, 4), width: 3, height: 2,
            pixels: vec![0xff00_0001, 0x8000_0002, 3, 4, 5, 0x0100_0006].into(),
            tint: (id == 9).then(|| vec![1, 2, 3, 4, 5, 6].into()),
            occluders: vec![(-1, 0, 2, 1), (1, 1, 1, 1)],
            xform: (id == 9).then_some([0.5, -0.25, 0.25, 0.5, -3.5, 7.0]),
            through: [rabbithole_engine::MatteThrough::No, rabbithole_engine::MatteThrough::Clear, rabbithole_engine::MatteThrough::Blind][(id % 3) as usize],
        }
    }

    fn frame() -> Frame {
        let patch = StickyPatch {
            item: 3, scope: 2,
            margin_rect: Rect::new(1.0, 2.0, 3.0, 4.0), border_rect: Rect::new(5.0, 6.0, 7.0, 8.0), cb: Rect::new(0.0, 0.0, 100.0, 900.0),
            inset: Edges { top: Length::Px(4.0), right: Length::Auto, bottom: Length::Percent(5.0), left: Length::Calc(1.0, 2.0) },
            bounds: Rect::new(9.0, 9.0, 9.0, 9.0), port: Some(Rect::new(0.0, 0.0, 50.0, 60.0)),
        };
        Frame {
            seq: 42,
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            remote_revision: 17,
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            mattes: Arc::new(vec![matte(5), matte(9)]),
            backdrop: Backdrop::Clear { dark: true },
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            unders: Arc::new(vec![under(5, 0), under(9, 2)]),
            video: Vec::new(),
            layers: vec![
                Arc::new(layer(LayerMotion::Fixed)),
                Arc::new(layer(LayerMotion::Sticky { patch, viewport: (800.0, 600.0), at: (0.0, 12.0) })),
                Arc::new(PageLayer::from_bands(LayerMotion::Scroll, Vec::new()).unwrap()),
            ],
            raster_timing: None,
            canvas: Arc::new(Pixels { width: 3, height: 2, data: vec![1, 2, 3, 0xffffff, 5, 0x123456].into() }),
            tiles: None,
            origin: (0.0, -100.5), scale: 2.0, scroll: (1.0, 2.0), content: (800.0, 5000.0), min_scroll_x: -640.0,
            background: Color::rgba(1, 2, 3, 4),
            #[cfg(target_os = "android")]
            hold_scroll: false,
            #[cfg(target_os = "android")]
            remote_revision: 0,
            scroll_containers: Arc::new(vec![(Rect::new(1.0, 2.0, 3.0, 4.0), true, false, true), (Rect::new(0.0, 0.0, 9.0, 9.0), false, true, false)]),
            blocked_buttons: Arc::new(vec![(Rect::new(10.0, 20.0, 48.0, 48.0), false), (Rect::new(5.0, 6.0, 30.0, 30.0), true)]),
            touch_areas: Arc::new(rabbithole_engine::TouchAreas {
                everywhere: false, action: 2, action_unknown: true,
                areas: vec![
                    rabbithole_engine::TouchArea { rect: Rect::new(1.0, 2.0, 3.0, 4.0), fixed: false, listener: true, action: 3, unknown: true },
                    rabbithole_engine::TouchArea { rect: Rect::new(0.0, 5.0, 9.0, 9.0), fixed: true, listener: false, action: 0, unknown: false },
                ],
                starts: vec![(Rect::new(4.0, 3.0, 2.0, 1.0), true)], start_everywhere: true,
            }),
        }
    }

    fn from_samples() -> Vec<FromContent> {
        use FromContent as F;
        vec![
            F::Frame(frame()),
            F::VideoReady,
            F::Committed { load: 21, url: url("https://example.test/"), title: "T".into(), push_history: true, source: Default::default(), opaque: true },
            F::Loading { load: 21, phase: Some("Loading images") },
            F::Title("título".into()),
            F::UrlChanged { url: url("https://example.test/#a"), push_history: false },
            F::HistoryGo(-2),
            F::HistoryTraversed { delta: 1, url: url("https://example.test/b") },
            F::Favicon(Some(icon())),
            F::Hover { cursor: "pointer", link: Some(url("https://example.test/l")) },
            F::State(PageState {
                editing: true, key_listeners: false, focused: true,
                #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
                focus_control: Some((7, Rect::new(1.0, 3.0, 64.0, 16.0))),
                wheel_listeners: true, wheel_blocking: false, touch_blocking: true, touch_listeners: true, scroll_lock_x: true, scroll_lock_y: false, overscroll_kept: true,
                has_selection: true, inner_scroll_target: true, blocked: 99, fullscreen: true, media: true,
                orientation: crate::gui::content::OrientationLock::Landscape,
                keyboard_lock: true,
                typed: true,
                audible: true,
                zoom_max: 3.0,
                zoom_min: 1.5,
                zoom_initial: 2.0,
                zoom_layout: 1.25,
                wide_viewport: true,
                manual_scroll: true,
                overlays_removed: true,
                double_tap: true,
                closable: true,
            }),
            F::Console(vec![("log".into(), "hi".into()), ("error".into(), "bad".into())]),
            F::EvalResult("42".into()),
            F::Navigate { request: request(), push_history: true },
            F::OpenTab(Request::get(url("https://example.test/new")).from_client(Default::default())),
            F::OpenContext(4), F::FocusContext(5), F::CloseContext(6),
            F::Dialog("alert".into()),
            F::ScrollTo { x: 1.0, y: 2.0 },
            F::ScrollBy { dx: -1.0, dy: 2.5, precise: true },
            F::History(-1),
            F::ContextMenu { link: Some(url("https://example.test/l")), image: None, has_selection: true, field: Some(FieldMenu { cut: false, copy: true, paste: false, select_all: true }) },
            F::SelectDropdown { node: 8, options: vec![("a".into(), true, false), ("b".into(), false, true)], rect: Rect::new(1.0, 2.0, 3.0, 4.0) },
            F::Clipboard("c".into()),
            F::Status("s".into()),
            F::FindResult { count: 5, current: 2 },
            F::Download(DownloadEvent::Done { id: 1, error: None }),
            F::Network(NetEvent {
                method: "GET".into(), url: url("https://example.test/x"), dest: Destination::Image, status: Some(200),
                content_type: "image/png".into(), size: Some(1234), duration: std::time::Duration::new(1, 500), error: Some("e".into()),
            }),
            F::DomTree(vec![DomRow { node: 1, depth: 0, label: "<html>".into(), is_text: false }, DomRow { node: 2, depth: 1, label: "\"t\"".into(), is_text: true }]),
            F::ElementsHtml(Some("<html></html>".into())),
            F::NodeDetails(NodeDetails { node: Some(3), styles: vec![("color".into(), "red".into())], attrs: vec![("id".into(), "a".into())] }),
            F::Consent(ConsentEvent {
                host: "example.test".into(), url: "https://example.test/".into(), outcome: ConsentOutcome::NoButton, choice: Choice::Reject,
                button: "ok".into(), vendor: Some("v".into()), in_frame: true, steps: vec!["a".into(), "b".into()],
            }),
            F::Crashed("panic at x".into()),
            F::ShortcutLinks(PageLinks {
                page: url("https://example.test/"), title: "t".into(), manifest: Some(url("https://example.test/m.json")),
                icons: vec![IconCandidate { url: url("https://example.test/i.png"), size: Some(192) }, IconCandidate { url: url("https://example.test/j.png"), size: None }],
            }),
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            F::RemoteFrames(super::super::embedding::Snapshot { revision: 17, sender: Default::default(), frames: Vec::new() }),
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            F::RemoteMessage(remote_message()),
            F::PressRejected,
            F::TouchAck { seq: 7, prevented: true, touch_action: 2, listening: true },
            F::LayerProps { seq: 9, props: vec![(1, LayerProps { transform: [1.0, 0.5, -0.5, 1.0, 3.0, 4.0], opacity: 0.25 }), (3, LayerProps::IDENTITY)] },
            F::ReloadEntry(url("https://a.test/entry")),
            F::Redirected { load: 22, url: url("https://other.test/back?code=1#top"), referrer_policy: ReferrerPolicy::Origin },
            F::NoDocument { load: 23 },
            F::Reveal(Rect::new(10.0, 2000.5, 30.0, 12.0)),
            F::BlockAt(Some(Rect::new(1.0, 2.0, 3.0, 4.0))),
            F::VisualTo { x: 12.5, y: 300.0 },
            F::LoadSeen(3),
            F::FormState(saved_controls()),
            F::TextField(Some(Box::new(FieldText { field: 1, session: 2, n: 3, input: TextInput { kind: TextKind::Search, enter: EnterKey::Send, capitals: Capitals::Words, before: "ñ".into(), whole: (true, false), composing: true, ..Default::default() } }))),
            F::NavigateTop(request()),
            F::OverlaysDone { ask: 7, done: OverlaysDone { hidden: true, freed: false, consent: true, once: true, left: Some(Left::Typed) }, rules: vec![".wall".into()] },
            F::Pdf { bytes: vec![1, 2, 3], pages: Some(4) },
            F::FrameName("ñame".into()),
        ]
    }

    fn frames_equal(a: &Frame, b: &Frame) {
        #[cfg(target_os = "android")]
        assert_eq!(a.hold_scroll, b.hold_scroll);
        assert_eq!(a.seq, b.seq);
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        assert_eq!(a.remote_revision, b.remote_revision);
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        assert_eq!(*a.mattes, *b.mattes);
        assert_eq!(a.backdrop, b.backdrop);
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        assert_eq!(*a.unders, *b.unders);
        assert_eq!((a.origin, a.scale, a.scroll, a.content, a.min_scroll_x, a.background), (b.origin, b.scale, b.scroll, b.content, b.min_scroll_x, b.background));
        assert_eq!((a.canvas.width, a.canvas.height, &a.canvas.data[..]), (b.canvas.width, b.canvas.height, &b.canvas.data[..]));
        assert_eq!(*a.scroll_containers, *b.scroll_containers);
        assert_eq!(*a.touch_areas, *b.touch_areas);
        assert_eq!(*a.blocked_buttons, *b.blocked_buttons);
        assert_eq!(a.layers.len(), b.layers.len());
        for (x, y) in a.layers.iter().zip(&b.layers) {
            assert_eq!(x.motion, y.motion);
            assert_eq!(x.solid_bands(), y.solid_bands());
            assert_eq!(x.band_list().len(), y.band_list().len());
            for ((rx, fx), (ry, fy)) in x.band_list().iter().zip(y.band_list()) {
                assert_eq!(rx, ry);
                assert_eq!(fx.parts(), fy.parts());
            }
        }
        assert!(b.video.is_empty() && b.raster_timing.is_none());
    }

    fn assert_same(a: &FromContent, b: &FromContent) {
        match (a, b) {
            (FromContent::Frame(x), FromContent::Frame(y)) => frames_equal(x, y),
            _ => assert_eq!(format!("{a:?}"), format!("{b:?}")),
        }
    }

    #[test]
    fn a_frame_with_large_layers_is_written_into_a_buffer_of_its_size() {
        let band = |y: f32| (Rect::new(0.0, y, 512.0, 512.0), RasterForeground::from_parts(512, vec![0xff00_0001; 512 * 512]).unwrap());
        let mut f = frame();
        f.layers = vec![Arc::new(PageLayer::from_bands(LayerMotion::Scroll, (0..9).map(|i| band(i as f32 * 512.0)).collect()).unwrap())];
        let mut w = Writer::new();
        encode_frame(&f, &mut w, false);
        assert!(w.buf.len() > 9 << 20);
        assert!(w.buf.capacity() <= w.buf.len() + FRAME_SLACK, "{} bytes in a buffer of {}", w.buf.len(), w.buf.capacity());
    }

    #[test]
    fn frame_min_scroll_x_from_content_is_a_safe_clamp_bound() {
        for (sent, read) in [(f32::NAN, 0.0), (500.0, 0.0), (f32::NEG_INFINITY, 0.0), (f32::INFINITY, 0.0), (-640.0, -640.0)] {
            let mut f = frame();
            f.min_scroll_x = sent;
            let FromContent::Frame(back) = from_bytes(&to_bytes(&FromContent::Frame(f))).unwrap() else { panic!("not a frame") };
            assert_eq!(back.min_scroll_x, read, "{sent}");
        }
    }

    /// A frame message carrying `mattes` (no pixels), as the transport would send it.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    fn matte_frame(mattes: Vec<rabbithole_engine::RemoteMatte>) -> Result<Frame, WireError> {
        let mut f = frame();
        f.mattes = Arc::new(mattes);
        let mut w = Writer::new();
        encode_frame(&f, &mut w, true);
        decode_frame(&mut Reader::new(&w.buf), None)
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    fn frame_mattes_round_trip_and_are_validated() {
        let ok = matte_frame(vec![matte(5), matte(9)]).unwrap();
        assert_eq!(*ok.mattes, vec![matte(5), matte(9)]);
        assert!(matte_frame(Vec::new()).unwrap().mattes.is_empty());
        let reject = |m: rabbithole_engine::RemoteMatte| assert!(matte_frame(vec![m]).is_err());
        let mut m = matte(5);
        m.pixels = vec![0; 5].into();
        reject(m);
        let mut m = matte(5);
        m.tint = Some(vec![0; 7].into());
        reject(m);
        let mut m = matte(5);
        m.occluders = vec![(0, 0, 1, 1); 257];
        reject(m);
        let mut m = matte(5);
        m.occluders = vec![(0, 0, 1, 1); 256];
        assert!(matte_frame(vec![m]).is_ok());
        // A transform must be finite and bounded.
        for bad in [f32::NAN, f32::INFINITY, 1.0e8, -1.0e8] {
            let mut m = matte(9);
            m.xform = Some([1.0, 0.0, 0.0, 1.0, bad, 0.0]);
            reject(m);
        }
        let mut m = matte(9);
        m.xform = Some([1.0e6, -1.0e6, 0.0, 1.0, -9.0e6, 0.0]);
        assert!(matte_frame(vec![m]).is_ok());
        // Too many mattes, and a matte above 16 Mi pixels (cheap lie: a size alone, no pixels).
        assert!(matte_frame(vec![matte(1); 65]).is_err());
        assert!(matte_frame(vec![matte(1); 64]).is_ok());
        let mut m = matte(5);
        (m.width, m.height) = (4097, 4097);
        reject(m);
        // Truncated input never panics.
        let mut f = frame();
        f.mattes = Arc::new(vec![matte(5)]);
        let mut w = Writer::new();
        encode_frame(&f, &mut w, true);
        for cut in 0..w.buf.len() { let _ = decode_frame(&mut Reader::new(&w.buf[..cut]), None); }
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    fn matte_bytes_are_bounded_in_total() {
        // Alternating words do not compress: 1536 x 1536 pixels are 18 MiB of runs each, so
        // four of them are above the 64 MiB total while one is fine. A dimmer of 4096 x 4096 is one run.
        let noisy = |id| rabbithole_engine::RemoteMatte {
            id, offset: (0, 0), width: 1536, height: 1536, pixels: (0..1536u32 * 1536).map(|i| i & 1).collect::<Vec<u32>>().into(), tint: None, occluders: Vec::new(), xform: None, through: Default::default(),
        };
        assert!(matte_frame(vec![noisy(1)]).is_ok());
        assert!(matte_frame(vec![noisy(1), noisy(2), noisy(3), noisy(4)]).is_err());
        let dimmer = rabbithole_engine::RemoteMatte {
            id: 1, offset: (0, 0), width: 4096, height: 4096, pixels: vec![0u32; 4096 * 4096].into(), tint: None, occluders: Vec::new(), xform: None, through: Default::default(),
        };
        assert_eq!(dimmer.pixels.runs().len(), 1);
        assert_eq!(matte_frame(vec![dimmer.clone(), dimmer]).unwrap().mattes[0].pixels.len(), 4096 * 4096);
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    fn malformed_matte_runs_are_rejected() {
        let decode = |flat: &[u32], area: u64| {
            let mut w = Writer::new();
            w.u32_vec(flat);
            decode_runs(&mut Reader::new(&w.buf), area, &mut (1 << 20), "matte pixels").map(|p| p.runs().to_vec())
        };
        assert_eq!(decode(&[4, 7, 6, 8], 6).unwrap(), vec![(4, 7), (6, 8)]);
        assert!(decode(&[], 0).unwrap().is_empty());
        assert!(decode(&[], 6).is_err(), "no runs for six pixels");
        assert!(decode(&[4, 7, 6], 6).is_err(), "odd word count");
        assert!(decode(&[0, 7, 6, 8], 6).is_err(), "an empty first run");
        assert!(decode(&[4, 7, 4, 8, 6, 9], 6).is_err(), "an empty run");
        assert!(decode(&[4, 7, 3, 8, 6, 9], 6).is_err(), "ends go back");
        assert!(decode(&[4, 7, 5, 8], 6).is_err(), "too few pixels");
        assert!(decode(&[4, 7, 9, 8], 6).is_err(), "too many pixels");
        assert!(decode(&[7, 7], 6).is_err(), "one run past the end");
    }

    /// Fits the 3 x 2 canvas of [`frame`].
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    fn under(id: u64, layer: u16) -> rabbithole_engine::RemoteUnder {
        let piece = |stamp, x| rabbithole_engine::UnderPiece { stamp, offset: (x, -1), width: 2, height: 2, pixels: Default::default() };
        rabbithole_engine::RemoteUnder { id, layer, pieces: vec![piece(7, 1), piece(8, 3)] }
    }

    /// A frame message carrying `unders` (three layers, a 3 x 2 canvas).
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    fn under_frame(unders: Vec<rabbithole_engine::RemoteUnder>) -> Result<Frame, WireError> {
        let mut f = frame();
        f.unders = Arc::new(unders);
        let mut w = Writer::new();
        encode_frame(&f, &mut w, true);
        decode_frame(&mut Reader::new(&w.buf), None)
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    fn frame_backdrop_and_unders_round_trip_and_are_validated() {
        for backdrop in [Backdrop::Opaque, Backdrop::Clear { dark: false }, Backdrop::Clear { dark: true }] {
            let mut f = frame();
            f.backdrop = backdrop;
            let mut w = Writer::new();
            encode_frame(&f, &mut w, true);
            assert_eq!(decode_frame(&mut Reader::new(&w.buf), None).unwrap().backdrop, backdrop);
        }
        let mut w = Writer::new();
        w.u8(3);
        assert!(decode_frame_backdrop(&mut Reader::new(&w.buf)).is_err());
        let ok = under_frame(vec![under(5, 0), under(9, 3)]).unwrap();
        assert_eq!(*ok.unders, vec![under(5, 0), under(9, 3)]);
        assert!(under_frame(Vec::new()).unwrap().unders.is_empty());
        use rabbithole_engine::{RemoteUnder, UnderPiece, MAX_UNDER_FRAMES, MAX_UNDER_PIECES, UNDER_PIECE};
        let of = |u: &RemoteUnder| u.pieces[0].clone();
        let reject = |u: RemoteUnder| assert!(under_frame(vec![u.clone()]).is_err(), "{u:?}");
        for offset in [(-(UNDER_PIECE as i32) - 1, 0), (0, MAX_DIMENSION as i32 + 1), (i32::MIN, 0), (0, i32::MAX)] {
            reject(RemoteUnder { pieces: vec![UnderPiece { offset, ..of(&under(5, 0)) }], ..under(5, 0) });
        }
        for (width, height) in [(0, 1), (1, 0), (UNDER_PIECE + 1, 1), (1, UNDER_PIECE + 1), (u32::MAX, u32::MAX)] {
            reject(RemoteUnder { pieces: vec![UnderPiece { width, height, ..of(&under(5, 0)) }], ..under(5, 0) });
        }
        // A layer the frame does not have.
        reject(under(5, 4));
        // Duplicate ids, and more frames or pieces than the page's side sends.
        assert!(under_frame(vec![under(5, 0), under(5, 1)]).is_err());
        let few = |i| RemoteUnder { id: i, layer: 0, pieces: Vec::new() };
        assert!(under_frame((0..MAX_UNDER_FRAMES as u64).map(few).collect()).is_ok());
        assert!(under_frame((0..=MAX_UNDER_FRAMES as u64).map(few).collect()).is_err());
        let many = |n| vec![RemoteUnder { pieces: vec![of(&under(5, 0)); n], ..under(5, 0) }];
        assert!(under_frame(many(MAX_UNDER_PIECES)).is_ok());
        assert!(under_frame(many(MAX_UNDER_PIECES + 1)).is_err());
        // The pixels: their number, and no colour above its alpha.
        let pixels = |p: Vec<u32>| {
            let mut w = Writer::new();
            encode_under_pixels(&p.into(), &mut w);
            for cut in 0..w.buf.len().min(64) { assert!(decode_under_pixels(&mut Reader::new(&w.buf[..cut])).is_err()); }
            decode_under_pixels(&mut Reader::new(&w.buf))
        };
        assert_eq!(pixels(vec![0xff00_0001, 0x8040_2010, 0]).unwrap(), vec![0xff00_0001, 0x8040_2010, 0].into());
        let side = UNDER_PIECE as usize;
        assert!(pixels((0..side * side).map(|i| 0xff00_0000 | i as u32).collect()).is_ok(), "no two pixels alike");
        assert!(pixels(vec![0; side * side + 1]).is_err());
        assert!(pixels(Vec::new()).is_err());
        for p in [0x1020_0000, 0x1000_2000, 0x1000_0020] { assert!(pixels(vec![p; 4]).is_err()); }
        // Truncated input never panics.
        let mut f = frame();
        f.unders = Arc::new(vec![under(5, 0)]);
        let mut w = Writer::new();
        encode_frame(&f, &mut w, true);
        for cut in 0..w.buf.len() { assert!(decode_frame(&mut Reader::new(&w.buf[..cut]), None).is_err()); }
    }

    #[test]
    fn samples_cover_every_variant_once() {
        let to: Vec<usize> = to_samples().iter().map(to_index).collect();
        assert_eq!(to, (0..TO_COUNT).chain([52, 53, 54, 57, 58, 59, 60, 61, 62, 63, 64]).collect::<Vec<_>>());
        let from: Vec<usize> = from_samples().iter().map(from_index).collect();
        assert_eq!(from, (0..FROM_COUNT).chain([43, 44, 45, LOAD_SEEN, 48, 49, 50, 51, 52, 53]).collect::<Vec<_>>());
    }

    #[test]
    fn every_touch_phase_round_trips() {
        for (seq, phase) in [(8, TouchPhase::Move), (9, TouchPhase::End), (10, TouchPhase::Cancel)] {
            let m = ToContent::Touch { seq, phase, id: 2, x: 3.0, y: -4.0, mods: mods(), cancelable: seq == 8 };
            let back: ToContent = from_bytes(&to_bytes(&m)).unwrap();
            assert_eq!(format!("{m:?}"), format!("{back:?}"));
        }
    }

    #[test]
    fn to_content_round_trips() {
        for m in to_samples() {
            let back: ToContent = from_bytes(&to_bytes(&m)).unwrap_or_else(|e| panic!("{m:?}: {e}"));
            assert_eq!(format!("{m:?}"), format!("{back:?}"));
        }
    }

    #[test]
    fn from_content_round_trips() {
        for m in from_samples() {
            if !crosses_process(&m) {
                assert!(matches!(from_bytes::<FromContent>(&to_bytes(&m)), Err(WireError::Invalid("download event"))));
                continue;
            }
            let back: FromContent = from_bytes(&to_bytes(&m)).unwrap_or_else(|e| panic!("{m:?}: {e}"));
            assert_same(&m, &back);
        }
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
    fn remote_message_requires_a_canonical_sender_origin() {
        let event = ToContent::RemoteMessage { message: remote_message(), origin: "null".into() };
        assert!(matches!(from_bytes::<ToContent>(&to_bytes(&event)), Ok(ToContent::RemoteMessage { origin, .. }) if origin == "null"));
        let peers = ToContent::RemoteSiblings { origin: "null".into(), peers: Vec::new() };
        assert!(from_bytes::<ToContent>(&to_bytes(&peers)).is_err());
        for origin in ["https://parent.test/path", "null#1", " null", "file:///page"] {
            let message = ToContent::RemoteMessage { message: remote_message(), origin: origin.into() };
            assert!(matches!(from_bytes::<ToContent>(&to_bytes(&message)), Err(WireError::Invalid("remote frame origin"))));
        }
    }

    /// The rule holds where an address is read, for every message that has one.
    #[test]
    fn only_canonical_addresses_cross() {
        let changed = |change: &dyn Fn(&mut Url)| { let mut url = url("https://www.a.test/p?q#f"); change(&mut url); url };
        assert_eq!(from_bytes::<Url>(&to_bytes(&changed(&|_| ()))).unwrap(), changed(&|_| ()));
        for bad in [
            changed(&|u| u.host = "b.test/x.a.test".into()), changed(&|u| u.path = "/x y".into()), changed(&|u| u.path = "/x\r\ny".into()),
            changed(&|u| u.query = Some("a\nb".into())), changed(&|u| u.port = Some(443)), changed(&|u| u.opaque_path = true), Url::default(),
        ] {
            let refused = Err(WireError::Invalid("address"));
            assert_eq!(from_bytes::<Url>(&to_bytes(&bad)), refused, "{bad:?}");
            assert_eq!(from_bytes::<Option<Url>>(&to_bytes(&Some(bad.clone()))), refused.clone().map(Some), "{bad:?}");
            assert!(from_bytes::<Request>(&to_bytes(&Request::get(bad.clone()))).is_err(), "{bad:?}");
            assert!(from_bytes::<FromContent>(&to_bytes(&FromContent::UrlChanged { url: bad.clone(), push_history: false })).is_err(), "{bad:?}");
            assert!(from_bytes::<Initiator>(&to_bytes(&Initiator::Opaque(Some(bad.clone())))).is_err(), "{bad:?}");
        }
        for good in ["about:blank", "about:home", "data:text/html,a b?c d#e", "blob:https://a.test/1", "blob:null/1", "file:///d/a%20b", "rabbithole://settings/set?a=b",
            "javascript:f('a b')", "mailto:a@b.test", "intent://x/y#Intent;scheme=app;end", "wss://a.test:8443/s"] {
            assert_eq!(from_bytes::<Url>(&to_bytes(&url(good))).unwrap(), url(good));
        }
        // What pages write, as the parser takes it: names of any script, hosts
        // that are numbers, and what it encodes or leaves as it is.
        for text in ["https://b\u{fc}cher.test/\u{fc}?\u{fc}#\u{fc}", "https://\u{4f8b}\u{3048}.test/", "https://stra\u{df}e.test/", "HTTP://A.TEST:80/a/../b", "http://[2001:DB8:0::1]:8080/", "http://[::ffff:1.2.3.4]/",
            "http://0x7f.1/", "http://2130706433/", "http://a.test./", "http://a_b.test/", "https://a.test/%zz%2F%41?%zz|[]{}^`\"<>'", "https://a.test/|[]^`{}\"<>'", "https://a.test//x//", "https://a.test/;,:@&=+$!*()~",
            "ws://[::1]:9000/s?a=b%20c&d=\u{e9}", "wss://\u{4f8b}.test:8443/s?t=a+b", "file:///d/\u{e9} #?.html", "file:///C|/d", "file://host/share/x", "data:text/html;charset=utf-8,<p>\u{e9} a  #x y", "data:text/plain;base64,YQ==",
            "blob:https://a.test/0b30557a-9fc4-490e-b358-7da2c7ec1136#x", "about:reader?url=https%3A%2F%2Fa.test%2F", "about:blank?x#y", "javascript:'\u{e9}\n'", "tel:+34 600", "someapp:/x/./y", "someapp:////x", "someapp://H\u{e9}/ x", "view-source:https://a.test/"] {
            let made = Url::parse_absolute(text).unwrap_or_else(|| panic!("{text:?}"));
            assert_eq!(from_bytes::<Url>(&to_bytes(&made)).unwrap(), made, "{text:?}");
            let plain = made.without_fragment();
            assert_eq!(from_bytes::<Url>(&to_bytes(&plain)).unwrap(), plain, "{text:?}");
        }
        // The length has limits of its own, where an address is used.
        let long = url(&format!("https://a.test/?{}", "x".repeat(2 * super::super::policy::MAX_URL)));
        assert_eq!(from_bytes::<Url>(&to_bytes(&long)).unwrap(), long);
        let at_limit = url(&format!("https://a.test/?{}", "x".repeat(super::super::policy::MAX_URL - "https://a.test/?".len())));
        assert!(super::super::embedding::clean_url(&at_limit) && !super::super::embedding::clean_url(&long));
    }

    #[test]
    fn download_does_not_cross() {
        assert!(!crosses_process(&FromContent::Download(DownloadEvent::Done { id: 1, error: None })));
        assert!(crosses_process(&FromContent::VideoReady));
    }

    #[test]
    fn initiators_cross_tagged_and_unknown_tags_are_refused() {
        let origin = Initiator::of(&url("https://origin.test/"));
        for value in [Initiator::Browser, origin, Initiator::default(), Initiator::Opaque(Some(url("file:///a.html")))] {
            assert_eq!(from_bytes::<Initiator>(&to_bytes(&value)).unwrap(), value);
        }
        let unset = Request::get(url("https://a.test/"));
        assert_eq!(from_bytes::<Request>(&to_bytes(&unset)).unwrap().client(), unset.client());
        assert_eq!(from_bytes::<Initiator>(&[3]).unwrap_err(), WireError::Invalid("initiator tag"));
        assert_eq!(from_bytes::<Initiator>(&to_bytes(&Initiator::Page(url("data:text/html,x")))).unwrap_err(), WireError::Invalid("initiator origin"));
    }

    #[test]
    fn target_address_space_crosses_as_a_constraint_only() {
        let mut req = Request::get(url("https://a.test/"));
        for value in [None, Some(AddressSpace::Public), Some(AddressSpace::Local), Some(AddressSpace::Loopback)] {
            req.target_address_space = value;
            let back: Request = from_bytes(&to_bytes(&req)).unwrap();
            assert_eq!(back.target_address_space, value);
            assert!(back.document_response.is_none());
        }
        assert!(from_bytes::<AddressSpace>(&[99]).is_err());
    }

    #[test]
    fn request_script_encoding_crosses_only_as_a_canonical_script_hint() {
        let script = Request::get(url("https://example.test/a")).with_dest(Destination::Script);
        for name in rabbithole_engine::net::encoding::NAMES {
            let request = script.clone().with_script_encoding(Some(name));
            let back: Request = from_bytes(&to_bytes(&request)).unwrap();
            assert_eq!(back.script_encoding, Some(name));
            assert!(back.headers.is_empty());
        }
        let request = script.with_script_encoding(Some(" utf-16 "));
        let bytes = to_bytes(&request);
        assert_eq!(from_bytes::<Request>(&bytes).unwrap().script_encoding, Some("UTF-16LE"));
        assert!(from_bytes::<Request>(&bytes[..bytes.len() - 1]).is_err());
        for label in ["", "utf-16", "unrecognized", "UTF-8\r\nX: label", "123456789012345678901234567890123"] {
            let mut bad = request.clone();
            bad.script_encoding = Some(label);
            assert_eq!(from_bytes::<Request>(&to_bytes(&bad)).unwrap_err(), WireError::Invalid("script encoding"));
        }
        let mut bad = request;
        bad.dest = Destination::Image;
        assert_eq!(from_bytes::<Request>(&to_bytes(&bad)).unwrap_err(), WireError::Invalid("script encoding"));
    }

    #[test]
    fn request_drops_the_redirect_check() {
        let mut r = request();
        r.redirect_check = Some(rabbithole_engine::net::RedirectCheck(Arc::new(|_| true)));
        let back: Request = from_bytes(&to_bytes(&r)).unwrap();
        assert!(back.redirect_check.is_none());
        assert_eq!(format!("{:?}", back), format!("{:?}", { let mut r = r.clone(); r.redirect_check = None; r }));
        assert_eq!(back.headers[1].1.as_bytes(), &[0xff, 0x80, 0x00]);
    }

    #[test]
    fn a_submitted_form_takes_its_rules_along() {
        let own = url("https://a.test/form");
        let policies: Vec<_> = [("form-action 'self' https://b.test/ok", false), ("img-src *", false), ("form-action 'none'", true)].iter()
            .flat_map(|(text, report_only)| rabbithole_engine::net::csp::parse_header(text, &own, *report_only)).collect();
        let mut r = request();
        r.form_action = FormAction::new(&policies, 7, &url("https://a.test/send?q=1"));
        let back: Request = from_bytes(&to_bytes(&r)).unwrap();
        assert_eq!(back.form_action, r.form_action);
        let form = back.form_action.unwrap();
        assert_eq!(form.refuses(&url("https://b.test/other/path")), None, "a redirect is not matched by path");
        let refused = form.refuses(&url("https://c.test/secret")).unwrap();
        assert_eq!(refused, RefusedForm { source: 7, by: vec![0], url: url("https://a.test/send?q=1") });
        assert_eq!(RefusedForm::parse(&format!("fetch failed: {refused}")), Some(refused));
        assert_eq!(FormAction::new(&policies[1..2], 7, &own), None);
    }

    #[test]
    fn static_strings_map_to_tables() {
        for phase in PHASES {
            let back: FromContent = from_bytes(&to_bytes(&FromContent::Loading { load: 37, phase: Some(phase) })).unwrap();
            assert!(matches!(back, FromContent::Loading { load: 37, phase: Some(p) } if p == phase));
        }
        for cursor in CURSORS {
            let back: FromContent = from_bytes(&to_bytes(&FromContent::Hover { cursor, link: None })).unwrap();
            assert!(matches!(back, FromContent::Hover { cursor: c, .. } if c == cursor));
        }
        for label in MEM_LABELS {
            let back: ToContent = from_bytes(&to_bytes(&ToContent::MemReport(label))).unwrap();
            assert!(matches!(back, ToContent::MemReport(l) if l == label));
        }
        // Unknown values fall back to a safe default.
        let mut w = Writer::new();
        w.tag(9);
        "crosshair".encode(&mut w);
        None::<Url>.encode(&mut w);
        assert!(matches!(from_bytes::<FromContent>(&w.buf), Ok(FromContent::Hover { cursor: "default", link: None })));
        let mut w = Writer::new();
        w.tag(3);
        11_u32.encode(&mut w);
        Some("???").map(String::from).encode(&mut w);
        assert!(matches!(from_bytes::<FromContent>(&w.buf), Ok(FromContent::Loading { load: 11, phase: Some("Loading") })));
        let mut w = Writer::new();
        w.tag(8);
        "???".encode(&mut w);
        assert!(matches!(from_bytes::<ToContent>(&w.buf), Ok(ToContent::MemReport("ipc"))));
        let ctx: NavigationRedirectContext = from_bytes(&{ let mut w = Writer::new(); "weird".encode(&mut w); true.encode(&mut w); w.buf }).unwrap();
        assert_eq!(ctx.site(), "cross-site");
    }

    #[test]
    fn favicon_edge_cases() {
        // No raster: none. Inconsistent buffer: none. Animated: the current frame.
        let broken = Arc::new(Image { broken: true, ..(*icon()).clone() });
        let short = Arc::new(Image { rgba: Arc::new(vec![0; 3]), ..(*icon()).clone() });
        for none in [None, Some(broken), Some(short)] {
            let back: FromContent = from_bytes(&to_bytes(&FromContent::Favicon(none))).unwrap();
            assert!(matches!(back, FromContent::Favicon(None)));
        }
        let FromContent::Favicon(Some(back)) = from_bytes::<FromContent>(&to_bytes(&FromContent::Favicon(Some(icon())))).unwrap() else { panic!() };
        assert_eq!((back.width, back.height, back.natural_width, back.natural_height), (2, 1, 16, 8));
        assert_eq!(back.rgba, icon().rgba);
        // Wrong pixel count and huge sizes are rejected.
        let mut w = Writer::new();
        w.tag(8);
        w.u8(1);
        for v in [2u32, 2, 2, 2] { w.u32(v); }
        w.byte_vec(&[0; 8]);
        assert!(from_bytes::<FromContent>(&w.buf).is_err());
        let mut w = Writer::new();
        w.tag(8);
        w.u8(1);
        for v in [u32::MAX, u32::MAX, 1, 1] { w.u32(v); }
        w.byte_vec(&[]);
        assert!(from_bytes::<FromContent>(&w.buf).is_err());
    }

    #[test]
    #[cfg(target_os = "android")]
    fn flattened_frames_cannot_carry_moving_layers() {
        let mut f = frame();
        f.hold_scroll = true;
        let mut w = Writer::new();
        encode_frame(&f, &mut w, false);
        assert!(decode_frame(&mut Reader::new(&w.buf), Some(f.canvas.clone())).is_err());
        f.layers.clear();
        let mut w = Writer::new();
        encode_frame(&f, &mut w, false);
        let back = decode_frame(&mut Reader::new(&w.buf), Some(f.canvas.clone())).unwrap();
        frames_equal(&f, &back);
    }

    #[test]
    fn frame_without_pixels_uses_the_given_canvas() {
        let f = frame();
        let mut w = Writer::new();
        encode_frame(&f, &mut w, false);
        let full = {
            let mut w = Writer::new();
            encode_frame(&f, &mut w, true);
            w.buf.len()
        };
        assert_eq!(full - w.buf.len(), 8 + f.canvas.data.len() * 4);
        assert!(decode_frame(&mut Reader::new(&w.buf), None).is_err());
        let wrong = Arc::new(Pixels { width: 3, height: 3, data: vec![0; 9].into() });
        assert!(decode_frame(&mut Reader::new(&w.buf), Some(wrong)).is_err());
        let mut r = Reader::new(&w.buf);
        let back = decode_frame(&mut r, Some(f.canvas.clone())).unwrap();
        assert!(r.is_empty());
        frames_equal(&f, &back);
        // With pixels in the stream, the canvas argument is not needed.
        let mut w = Writer::new();
        encode_frame(&f, &mut w, true);
        frames_equal(&f, &decode_frame(&mut Reader::new(&w.buf), None).unwrap());
    }

    #[test]
    fn sticky_math_insets_keep_their_viewport_positions_across_ipc() {
        use rabbithole_engine::style::{intern_math, MathNode};
        // clamp(0px, 5%, 50px) resolves to 35px vertically and 50px horizontally.
        let inset = Length::Math(intern_math(MathNode::Clamp(Box::new([
            MathNode::Leaf(0.0, 0.0), MathNode::Leaf(0.0, 5.0), MathNode::Leaf(50.0, 0.0),
        ]))));
        let rect = Rect::new(0.0, 0.0, 100.0, 50.0);
        let patch = StickyPatch {
            item: 0, scope: 0, margin_rect: rect, border_rect: rect, bounds: rect,
            cb: Rect::new(0.0, 0.0, 4000.0, 4000.0), port: None,
            inset: Edges { top: inset, right: inset, bottom: inset, left: inset },
        };
        let source = layer(LayerMotion::Sticky { patch, viewport: (1200.0, 700.0), at: (0.0, 0.0) });
        let received = from_bytes::<PageLayer>(&to_bytes(&source)).unwrap();
        let LayerMotion::Sticky { patch, .. } = received.motion else { panic!("missing sticky layer") };
        assert_eq!((patch.inset.top, patch.inset.bottom), (Length::Px(35.0), Length::Px(35.0)));
        assert_eq!((patch.inset.left, patch.inset.right), (Length::Px(50.0), Length::Px(50.0)));
        let area = Rect::new(0.0, 78.0, 1200.0, 700.0);
        for scroll in [(0.0f32, 0.0f32), (12.0, 240.0), (0.0, 192.0)] {
            let at = |layer: &PageLayer| layer.position(area, (-scroll.0, area.y - scroll.1), (0.0, area.y), scroll, 1.0);
            assert_eq!(at(&received), at(&source));
            assert_eq!(at(&received), (0.0, 78.0));
        }
    }

    #[test]
    fn frame_size_is_checked() {
        let mut f = frame();
        f.canvas = Arc::new(Pixels { width: 3, height: 2, data: vec![0; 6].into() });
        let mut w = Writer::new();
        encode_frame(&f, &mut w, true);
        let mut bytes = w.buf;
        // The canvas width follows the layers; find it by re-encoding with a lie.
        let pos = bytes.len() - (6 * 4 + 8 + 1 + 8);
        bytes[pos..pos + 4].copy_from_slice(&4u32.to_le_bytes());
        assert!(decode_frame(&mut Reader::new(&bytes), None).is_err());
        bytes[pos..pos + 4].copy_from_slice(&(MAX_DIMENSION + 1).to_le_bytes());
        assert!(decode_frame(&mut Reader::new(&bytes), None).is_err());
    }

    #[test]
    fn every_strict_prefix_fails() {
        let mut samples: Vec<(Vec<u8>, bool)> = to_samples().iter().map(|m| (to_bytes(m), true)).collect();
        samples.extend(from_samples().iter().filter(|m| crosses_process(m)).map(|m| (to_bytes(m), false)));
        for (bytes, to) in samples {
            for n in 0..bytes.len() {
                let res = if to { from_bytes::<ToContent>(&bytes[..n]).map(|_| ()) } else { from_bytes::<FromContent>(&bytes[..n]).map(|_| ()) };
                assert!(res.is_err(), "prefix {n} of {} bytes decoded", bytes.len());
            }
        }
    }

    struct Xorshift(u64);
    impl Xorshift {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: usize) -> usize { (self.next() % n as u64) as usize }
    }

    #[test]
    fn random_mutations_never_panic() {
        let mut samples: Vec<Vec<u8>> = to_samples().iter().map(to_bytes).collect();
        samples.extend(from_samples().iter().filter(|m| crosses_process(m)).map(to_bytes));
        let mut rng = Xorshift(0x9e37_79b9_7f4a_7c15);
        let (mut ok, mut err) = (0, 0);
        for _ in 0..20_000 {
            let mut bytes = samples[rng.below(samples.len())].clone();
            for _ in 0..1 + rng.below(4) {
                match rng.below(3) {
                    0 if !bytes.is_empty() => { let i = rng.below(bytes.len()); bytes[i] ^= 1 << rng.below(8); }
                    1 => { let i = rng.below(bytes.len() + 1); bytes.insert(i, rng.next() as u8); }
                    _ if !bytes.is_empty() => { let i = rng.below(bytes.len()); bytes.remove(i); }
                    _ => {}
                }
            }
            for res in [from_bytes::<ToContent>(&bytes).map(|_| ()), from_bytes::<FromContent>(&bytes).map(|_| ())] {
                if res.is_ok() { ok += 1 } else { err += 1 }
            }
        }
        assert!(err > 0);
        eprintln!("mutations: {ok} decoded, {err} rejected");
    }

    /// The renderer is not trusted with the touch areas of a frame.
    #[test]
    fn hostile_touch_areas_are_rejected() {
        use rabbithole_engine::{TouchArea, TouchAreas, MAX_TOUCH_AREAS};
        let decode = |action: u8, areas: Vec<TouchArea>| {
            let mut f = frame();
            f.touch_areas = Arc::new(TouchAreas { action, areas, ..TouchAreas::nowhere() });
            let mut w = Writer::new();
            encode_frame(&f, &mut w, true);
            decode_frame(&mut Reader::new(&w.buf), None).map(|f| f.touch_areas)
        };
        let one = TouchArea { rect: Rect::new(0.0, 0.0, 5.0, 5.0), fixed: false, listener: true, action: 3, unknown: false };
        assert_eq!(decode(3, vec![one; MAX_TOUCH_AREAS]).unwrap().areas.len(), MAX_TOUCH_AREAS);
        assert!(decode(3, vec![one; MAX_TOUCH_AREAS + 1]).is_err());
        assert!(decode(16, Vec::new()).is_err());
        let starts = |starts: Vec<(Rect, bool)>| {
            let mut f = frame();
            f.touch_areas = Arc::new(TouchAreas { starts, ..TouchAreas::nowhere() });
            let mut w = Writer::new();
            encode_frame(&f, &mut w, true);
            decode_frame(&mut Reader::new(&w.buf), None).map(|f| f.touch_areas)
        };
        let box_ = (Rect::new(0.0, 0.0, 5.0, 5.0), false);
        assert_eq!(starts(vec![box_; MAX_TOUCH_AREAS]).unwrap().starts.len(), MAX_TOUCH_AREAS);
        assert!(starts(vec![box_; MAX_TOUCH_AREAS + 1]).is_err());
        assert!(starts(vec![(Rect { x: f32::NAN, y: 0.0, w: 1.0, h: 1.0 }, false)]).is_err());
        assert!(decode(3, vec![TouchArea { action: 16, ..one }]).is_err());
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            for rect in [Rect { x: bad, y: 0.0, w: 1.0, h: 1.0 }, Rect { x: 0.0, y: bad, w: 1.0, h: 1.0 }, Rect { x: 0.0, y: 0.0, w: bad, h: 1.0 }, Rect { x: 0.0, y: 0.0, w: 1.0, h: bad }] {
                assert!(decode(3, vec![TouchArea { rect, ..one }]).is_err(), "{rect:?}");
            }
        }
    }

    #[test]
    fn hostile_lengths_are_rejected() {
        let hostile = |tag: u32, prefix: &[u8], len: u64, trailing: usize| {
            let mut w = Writer::new();
            w.tag(tag);
            w.bytes(prefix);
            w.u64(len);
            w.bytes(&vec![0; trailing]);
            w.buf
        };
        for len in [u64::MAX, u64::MAX / 4, 1 << 40, 1 << 27, 1000] {
            // ToContent::Text, Eval, LoadHtml (html), Settings are strings/sets deep inside.
            assert!(matches!(from_bytes::<ToContent>(&hostile(19, &[], len, 10)), Err(WireError::Length(_))));
            assert!(from_bytes::<ToContent>(&hostile(25, &[], len, 10)).is_err());
            assert!(from_bytes::<FromContent>(&hostile(11, &[], len, 10)).is_err());
            assert!(from_bytes::<FromContent>(&hostile(29, &[], len, 10)).is_err());
            assert!(from_bytes::<FromContent>(&hostile(23, &0u64.to_le_bytes(), len, 10)).is_err());
            // Favicon pixel vector.
            let mut icon = vec![1u8];
            for v in [1u32, 1, 1, 1] { icon.extend_from_slice(&v.to_le_bytes()); }
            assert!(from_bytes::<FromContent>(&hostile(8, &icon, len, 10)).is_err());
        }
        // A frame whose pixel vector claims more than is there.
        let f = frame();
        let mut w = Writer::new();
        encode_frame(&f, &mut w, true);
        let n = w.buf.len();
        let at = n - 6 * 4 - 8;
        w.buf[at..at + 8].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(matches!(decode_frame(&mut Reader::new(&w.buf), None), Err(WireError::Length(_))));
        // A frame claiming a huge layer count.
        let mut w = Writer::new();
        w.tag(0);
        w.u64(1);
        (0.0f32, 0.0f32).encode(&mut w);
        1f32.encode(&mut w);
        (0.0f32, 0.0f32).encode(&mut w);
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        w.u64(0);
        (2.0f32, 2.0f32).encode(&mut w);
        Color::WHITE.encode(&mut w);
        w.u64(0);
        w.u64(u64::MAX);
        assert!(matches!(from_bytes::<FromContent>(&w.buf), Err(WireError::Length(_))));
    }

    #[test]
    fn unknown_tags_are_rejected() {
        for tag in [900, 1000, u32::MAX] {
            assert!(matches!(from_bytes::<ToContent>(&tag.to_le_bytes()), Err(WireError::Tag("ToContent", _))));
        }
        for tag in [900, 1000, u32::MAX] {
            assert!(matches!(from_bytes::<FromContent>(&tag.to_le_bytes()), Err(WireError::Tag("FromContent", _))));
        }
    }

    fn sample_video() -> VideoInfo {
        let foreground = RasterForeground::from_parts(2, vec![0xff00_0001, 2, 3, 0x8000_0006]).unwrap();
        VideoInfo {
            stream: 3,
            size: (64, 48),
            plane: VideoPlane::from_parts(
                Rect::new(8.0, 16.0, 128.0, 96.0), Rect::new(0.0, 0.0, 64.0, 48.0), Rect::new(8.0, 16.0, 128.0, 96.0), false,
                Some(Arc::new(foreground)), vec![(0, 0, 0x00ff_ffff), (5, 1, 0x0000_ff00)], vec![(1, 2, 0x0012_3456, 100), (3, 0, 0x00ab_cdef, 0)],
                Rect::new(8.0, 16.0, 128.0, 96.0), 12.5,
                vec![VideoBackdrop { rect: Rect::new(0.0, 60.0, 128.0, 36.0), radii: [(4.0, 4.0), (0.0, 0.0), (0.0, 0.0), (4.0, 4.0)], filters: vec![FilterOp::Blur(8.0), FilterOp::Saturate(1.5)] }],
                Some(VideoGroupFilter { filters: vec![FilterOp::Brightness(0.5), FilterOp::Grayscale(1.0)],
                    inner: Some(Arc::new(RasterForeground::from_parts(2, vec![0xff00_0001, 2]).unwrap())) }),
            ),
        }
    }

    #[test]
    fn video_info_round_trips_and_rejects_hostile_values() {
        let info = sample_video();
        let bytes = to_bytes(&info);
        let back: VideoInfo = from_bytes(&bytes).unwrap();
        assert_eq!((back.stream, back.size), (3, (64, 48)));
        assert_eq!((back.plane.dest, back.plane.src, back.plane.clip, back.plane.pixelated), (info.plane.dest, info.plane.src, info.plane.clip, false));
        assert_eq!(back.plane.edges(), info.plane.edges());
        assert_eq!(back.plane.clipped(), info.plane.clipped());
        assert_eq!(back.plane.backdrops(), info.plane.backdrops());
        let (a, b) = (back.plane.group_filter().expect("group"), info.plane.group_filter().unwrap());
        assert_eq!(a.filters, b.filters);
        assert_eq!(a.inner.as_ref().map(|f| f.parts().1.to_vec()), b.inner.as_ref().map(|f| f.parts().1.to_vec()));
        assert_eq!(back.plane.backdrops().len(), 1);
        assert_eq!((back.plane.device_clip(), back.plane.raster_offset_y()), (info.plane.device_clip(), 12.5));
        assert_eq!(back.plane.foreground.as_ref().unwrap().parts(), info.plane.foreground.as_ref().unwrap().parts());
        for n in 0..bytes.len() {
            assert!(from_bytes::<VideoInfo>(&bytes[..n]).is_err(), "truncated at {n}");
        }
        // Sizes: zero, above the dimension cap, above the byte cap.
        for size in [(0u32, 48u32), (64, 0), (8193, 8), (8192, 8192)] {
            let mut bad = bytes.clone();
            bad[4..8].copy_from_slice(&size.0.to_le_bytes());
            bad[8..12].copy_from_slice(&size.1.to_le_bytes());
            assert!(from_bytes::<VideoInfo>(&bad).is_err(), "{size:?}");
        }
        // A NaN or huge rectangle.
        for value in [f32::NAN, f32::INFINITY, 1e12] {
            let mut bad = bytes.clone();
            bad[12..16].copy_from_slice(&value.to_le_bytes());
            assert!(from_bytes::<VideoInfo>(&bad).is_err(), "{value}");
        }
        // A filter's number out of its range.
        for f in [FilterOp::Blur(-5.0), FilterOp::Blur(10001.0), FilterOp::Brightness(-0.5), FilterOp::HueRotate(1e5)] {
            let mut w = Writer::new();
            Rect::new(0.0, 0.0, 9.0, 9.0).encode(&mut w);
            for _ in 0..8 { 0.0f32.encode(&mut w); }
            w.len(1);
            encode_plain_filter(&f, &mut w);
            assert!(decode_backdrop(&mut Reader::new(&w.buf)).is_err(), "{f:?}");
        }
        // An edge count far beyond the message.
        let mut w = Writer::new();
        w.u32(1);
        w.u32(8);
        w.u32(8);
        for r in [Rect::new(0.0, 0.0, 8.0, 8.0); 3] { r.encode(&mut w); }
        w.u8(0);
        w.u8(0);
        w.u64(u64::MAX);
        assert!(from_bytes::<VideoInfo>(&w.buf).is_err());
    }

    #[test]
    fn a_hostile_foreground_cannot_make_the_compositor_read_outside_it() {
        use rabbithole_engine::gfx::Canvas;
        // A 2x2 foreground over a plane whose device clip is much larger, and
        // clipped pixels outside the canvas.
        let mut info = sample_video();
        info.plane = VideoPlane::from_parts(
            Rect::new(0.0, 0.0, 64.0, 48.0), Rect::new(0.0, 0.0, 64.0, 48.0), Rect::new(0.0, 0.0, 64.0, 48.0), false,
            info.plane.foreground.clone(), Vec::new(), vec![(u32::MAX, u32::MAX, 0, 1), (63, 47, 0, 254), (1 << 30, 0, 0, 0)],
            Rect::new(0.0, 0.0, 64.0, 48.0), 0.0,
            vec![VideoBackdrop { rect: Rect::new(-1e6, -1e6, 2e6, 2e6), radii: [(1e6, 1e6); 4], filters: vec![FilterOp::Blur(1e4)] }],
            Some(VideoGroupFilter { filters: vec![FilterOp::Brightness(1e4), FilterOp::HueRotate(1e4)], inner: None }),
        );
        let mut dst = Canvas::new(64, 48);
        let rgba = vec![200u8; 64 * 48 * 4];
        assert!(info.plane.composite(&mut dst, &rgba, (64, 48), Rect::new(0.0, 0.0, 64.0, 48.0), (0.0, 0.0), 1.0));
    }

    #[test]
    fn animated_layers_carry_their_properties_and_hostile_ones_are_refused() {
        use crate::gui::content::tiles::{LayerInfo, LayerProps, LayerTree, TileLayerKind};
        let base = LayerInfo { id: 0, kind: TileLayerKind::Base, origin_dev: (0, 256), size_dev: (300, 300), offset_dev: (0, 0), opaque: true, sticky: None, props: None, backdrop: None };
        let anim = |id: u16, props: Option<LayerProps>| LayerInfo { id, kind: TileLayerKind::Animated, origin_dev: (0, 256), size_dev: (300, 300), offset_dev: (0, 0), opaque: false, sticky: None, props, backdrop: None };
        let p = LayerProps { transform: [0.5, 0.25, -0.25, 0.5, 31.5, -8.0], opacity: 0.4 };
        let tree = LayerTree { layers: vec![base.clone(), anim(1, Some(p)), anim(2, Some(LayerProps::IDENTITY))], scale: 2.0, background: Color::WHITE };
        let mut w = Writer::new();
        encode_tiles(&tree, &[], &mut w);
        let (t2, _) = decode_tiles(&mut Reader::new(&w.buf)).unwrap();
        assert_eq!(t2, tree);
        let refuse = |layers: Vec<LayerInfo>, what: &str| {
            let mut w = Writer::new();
            encode_tiles(&LayerTree { layers, scale: 2.0, background: Color::WHITE }, &[], &mut w);
            assert!(decode_tiles(&mut Reader::new(&w.buf)).is_err(), "{what}");
        };
        refuse(vec![base.clone(), anim(1, None)], "an animated layer without properties");
        let mut plain = anim(1, Some(p));
        plain.kind = TileLayerKind::Scroller;
        refuse(vec![base.clone(), plain], "properties on a layer that is not animated");
        refuse(vec![base.clone(), anim(1, Some(LayerProps { transform: [f32::NAN, 0.0, 0.0, 1.0, 0.0, 0.0], opacity: 1.0 }))], "not a number");
        refuse(vec![base.clone(), anim(1, Some(LayerProps { transform: [1.0, 0.0, 0.0, 1.0, 1e12, 0.0], opacity: 1.0 }))], "out of range");
        refuse(vec![base.clone(), anim(1, Some(LayerProps { transform: LayerProps::IDENTITY.transform, opacity: 1.5 }))], "opacity out of range");
        // A property message with a hostile number is refused too.
        let msg = |props: Vec<(u16, LayerProps)>| { let mut w = Writer::new(); FromContent::LayerProps { seq: 1, props }.encode(&mut w); w.buf };
        assert!(FromContent::decode(&mut Reader::new(&msg(vec![(1, p)]))).is_ok());
        assert!(FromContent::decode(&mut Reader::new(&msg(vec![(1, LayerProps { transform: [1.0, 0.0, 0.0, 1.0, f32::INFINITY, 0.0], opacity: 1.0 })]))).is_err());
        assert!(FromContent::decode(&mut Reader::new(&msg(vec![(1, LayerProps { transform: LayerProps::IDENTITY.transform, opacity: -0.1 })]))).is_err());
    }

    #[test]
    fn boxes_the_compositor_filters_round_trip_and_hostile_ones_are_refused() {
        use crate::gui::content::tiles::{LayerInfo, LayerTree, TileLayerKind};
        let base = LayerInfo { id: 0, kind: TileLayerKind::Base, origin_dev: (0, 256), size_dev: (300, 300), offset_dev: (0, 0), opaque: true, sticky: None, props: None, backdrop: None };
        let good = LiveBackdrop { x: 10, y: 200, w: 100, h: 50, filters: vec![FilterOp::Blur(2.0), FilterOp::Saturate(1.5)], cover: vec![(100, 0), (4800, 255), (100, 7)] };
        let layer = |b: LiveBackdrop| LayerInfo { id: 1, kind: TileLayerKind::Fixed, origin_dev: (0, 0), size_dev: (300, 300), offset_dev: (0, 0), opaque: false, sticky: None, props: None, backdrop: Some(Arc::new(b)) };
        let read = |l: LayerInfo| {
            let tree = LayerTree { layers: vec![base.clone(), l], scale: 2.0, background: Color::WHITE };
            let mut w = Writer::new();
            encode_tiles(&tree, &[], &mut w);
            (decode_tiles(&mut Reader::new(&w.buf)).map(|t| t.0), tree)
        };
        let (got, tree) = read(layer(good.clone()));
        assert_eq!(got.unwrap(), tree);
        let refused: [(&str, LiveBackdrop); 14] = [
            ("wider than the layer", LiveBackdrop { x: 250, ..good.clone() }),
            ("a corner that overflows", LiveBackdrop { y: u32::MAX, ..good.clone() }),
            ("no width", LiveBackdrop { w: 0, cover: Vec::new(), ..good.clone() }),
            ("too little coverage", LiveBackdrop { cover: vec![(4999, 255)], ..good.clone() }),
            ("too much coverage", LiveBackdrop { cover: vec![(u32::MAX, 255), (5000, 255)], ..good.clone() }),
            ("an empty run", LiveBackdrop { cover: vec![(5000, 255), (0, 1)], ..good.clone() }),
            ("a number that is not one", LiveBackdrop { filters: vec![FilterOp::Blur(f32::NAN)], ..good.clone() }),
            ("a filter of another kind", LiveBackdrop { filters: vec![FilterOp::DropShadow { x: 0.0, y: 0.0, blur: 1.0, color: Color::BLACK, current: false }], ..good.clone() }),
            ("too many filters", LiveBackdrop { filters: vec![FilterOp::Invert(1.0); MAX_LIVE_FILTERS + 1], ..good.clone() }),
            ("a blur below nothing", LiveBackdrop { filters: vec![FilterOp::Blur(-1.0)], ..good.clone() }),
            ("a color filter below nothing", LiveBackdrop { filters: vec![FilterOp::Contrast(-1.0)], ..good.clone() }),
            ("a number out of range", LiveBackdrop { filters: vec![FilterOp::Blur(10001.0)], ..good.clone() }),
            ("two blurs", LiveBackdrop { filters: vec![FilterOp::Blur(2.0), FilterOp::Blur(2.0)], ..good.clone() }),
            ("a blur and an opacity", LiveBackdrop { filters: vec![FilterOp::Blur(2.0), FilterOp::Opacity(0.99)], ..good.clone() }),
        ];
        for (what, b) in refused { assert!(read(layer(b)).0.is_err(), "{what}"); }
        assert!(read(LayerInfo { kind: TileLayerKind::Scroller, ..layer(good.clone()) }).0.is_err(), "on a layer that moves");
        for scale in [0.0, 1e-5, 65.0, 1e35, f32::INFINITY, f32::NAN] {
            let tree = LayerTree { layers: vec![base.clone(), layer(good.clone())], scale, background: Color::WHITE };
            let mut w = Writer::new();
            encode_tiles(&tree, &[], &mut w);
            assert!(decode_tiles(&mut Reader::new(&w.buf)).is_err(), "scale {scale}");
        }
        // Painted at the edge of a window, or wholly out of it, nothing goes wrong.
        let mut dst = rabbithole_engine::gfx::Canvas::new(64, 48);
        for at in [(0, 0), (-60, -210), (40, -180), (1000, 1000), (-1000, -1000)] {
            let all = Rect::new(0.0, 0.0, 64.0, 48.0);
            good.paint(&mut dst, at, all, all, 2.0);
            good.paint(&mut dst, at, all, Rect::new(-5.0, 20.5, 9000.0, 3.0), 2.0);
        }
    }

    fn enc_tiles(tree: &crate::gui::content::tiles::LayerTree, tiles: &[WireTile]) -> Vec<u8> {
        let mut w = Writer::new();
        encode_tiles(tree, tiles, &mut w);
        w.buf
    }

    #[test]
    fn tile_sections_round_trip_and_hostile_ones_are_refused() {
        use crate::gui::content::tiles::{LayerInfo, LayerTree, TileKey, TileLayerKind};
        let tree = LayerTree {
            layers: vec![LayerInfo { id: 0, kind: TileLayerKind::Base, origin_dev: (-5, 300), size_dev: (700, 600), offset_dev: (0, 0), opaque: true, sticky: None, props: None, backdrop: None }],
            scale: 2.625,
            background: Color::rgb(1, 2, 3),
        };
        let (c0, c1, r0, r1) = tree.layers[0].grid();
        let mut tiles = Vec::new();
        for r in r0..=r1 {
            for c in c0..=c1 {
                let n = tiles.len() as u32;
                tiles.push(WireTile { key: TileKey { layer: 0, col: c, row: r }, gen: 7 + n as u64, data: match n % 3 { 0 => WireTileData::Unchanged, 1 => WireTileData::Solid(n), _ => WireTileData::Slot { buffer: 4, slot: n } }, patch: (n % 3 == 2).then_some(WirePatch { base: 3 + n as u64, rect: (1, 2, 30 + n as u16, 40) }) });
            }
        }
        let mut w = Writer::new();
        encode_tiles(&tree, &tiles, &mut w);
        let (t2, tiles2) = decode_tiles(&mut Reader::new(&w.buf)).unwrap();
        assert_eq!((t2, tiles2), (tree.clone(), tiles.clone()));
        // Every truncation fails without panicking.
        for cut in 0..w.buf.len() {
            assert!(decode_tiles(&mut Reader::new(&w.buf[..cut])).is_err(), "cut at {cut}");
        }
        // A hostile patch is no patch info (the tile is still taken): a rectangle
        // outside the tile or empty, a base that is not older, a patch on a colour.
        let first_slot = tiles.iter().position(|t| t.patch.is_some()).unwrap();
        for (what, patch) in [
            ("wide", WirePatch { base: 1, rect: (0, 0, 257, 10) }),
            ("high", WirePatch { base: 1, rect: (0, 0, 10, u16::MAX) }),
            ("empty", WirePatch { base: 1, rect: (5, 5, 5, 9) }),
            ("backwards", WirePatch { base: 1, rect: (9, 0, 3, 9) }),
            ("newer base", WirePatch { base: u64::MAX, rect: (0, 0, 10, 10) }),
            ("same base", WirePatch { base: tiles[first_slot].gen, rect: (0, 0, 10, 10) }),
        ] {
            let mut t = tiles.clone();
            t[first_slot].patch = Some(patch);
            let (_, got) = decode_tiles(&mut Reader::new(&enc_tiles(&tree, &t))).unwrap_or_else(|e| panic!("{what}: {e:?}"));
            assert_eq!(got[first_slot].patch, None, "{what}");
            assert_eq!(got[first_slot].data, t[first_slot].data, "{what}");
        }
        let mut t = tiles.clone();
        t[0].patch = Some(WirePatch { base: 1, rect: (0, 0, 10, 10) });
        assert_eq!(decode_tiles(&mut Reader::new(&enc_tiles(&tree, &t))).unwrap().1[0].patch, None, "a patch on a tile without pixels");
        let enc = |tree: &LayerTree, tiles: &[WireTile]| { let mut w = Writer::new(); encode_tiles(tree, tiles, &mut w); w.buf };
        let bad = |tree: &LayerTree, tiles: &[WireTile], what: &str| assert!(decode_tiles(&mut Reader::new(&enc(tree, tiles))).is_err(), "{what}");
        // Out of range keys, order, duplicates.
        let mut t = tiles.clone();
        t[0].key.col += 1000;
        bad(&tree, &t, "key outside the window");
        let mut t = tiles.clone();
        t[1].key = t[0].key;
        bad(&tree, &t, "duplicate key");
        let mut t = tiles.clone();
        t.swap(0, 1);
        bad(&tree, &t, "unsorted");
        let mut t = tiles.clone();
        t[0].key.layer = 9;
        bad(&tree, &t, "layer out of range");
        // Trees.
        let mut tr = tree.clone();
        tr.layers[0].size_dev = (0, 5);
        bad(&tr, &[], "empty window");
        let mut tr = tree.clone();
        tr.layers[0].size_dev = (1 << 20, 5);
        bad(&tr, &[], "huge window");
        let mut tr = tree.clone();
        tr.layers[0].id = 3;
        bad(&tr, &[], "layer id");
        let mut tr = tree.clone();
        tr.scale = f32::NAN;
        bad(&tr, &[], "NaN scale");
        let mut tr = tree.clone();
        tr.layers.clear();
        bad(&tr, &[], "no layers");
        let mut tr = tree.clone();
        tr.layers = vec![tr.layers[0].clone(); 65];
        bad(&tr, &[], "too many layers");
        // A count that promises more than the message holds, and more than allowed.
        let mut raw = enc(&tree, &tiles);
        let count_at = enc(&tree, &[]).len() - 8;
        raw[count_at..count_at + 8].copy_from_slice(&(1u64 << 40).to_le_bytes());
        assert!(decode_tiles(&mut Reader::new(&raw)).is_err(), "huge count");
        raw[count_at..count_at + 8].copy_from_slice(&((tiles.len() + 1) as u64).to_le_bytes());
        assert!(decode_tiles(&mut Reader::new(&raw)).is_err(), "count above what is there");
        // Unknown tags.
        let mut raw = enc(&tree, &tiles);
        let last = tiles.last().unwrap();
        let patch_len = if last.patch.is_some() { 1 + 8 + 8 } else { 1 };
        let tag_at = raw.len() - patch_len - 1 - match last.data { WireTileData::Unchanged => 0, WireTileData::Solid(_) => 4, WireTileData::Slot { .. } => 8 };
        raw[tag_at] = 9;
        assert!(decode_tiles(&mut Reader::new(&raw)).is_err(), "unknown tile tag");
        let mut raw = enc(&tree, &tiles);
        let at = raw.len() - patch_len;
        raw[at] = 7;
        assert!(decode_tiles(&mut Reader::new(&raw)).is_err(), "unknown patch tag");
        // Random bytes never panic.
        let mut seed = 12345u64;
        for _ in 0..2000 {
            let n = (seed >> 3) as usize % 200;
            let junk: Vec<u8> = (0..n).map(|_| { seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407); (seed >> 33) as u8 }).collect();
            let _ = decode_tiles(&mut Reader::new(&junk));
        }
    }
}
